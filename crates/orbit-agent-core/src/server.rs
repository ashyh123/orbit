//! The agent socket's threads: one accepts connections, and each connection
//! has one that reads its requests and one that writes its replies.
//!
//! Nothing here decides anything. Requests go to the main thread as
//! [`Inbound`] messages, and replies come back as lines on the connection's
//! [`Replies`]. A line that isn't a request is answered here, since there is
//! nothing to decide about it.

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::JoinHandle,
};

use futures::channel::mpsc::UnboundedSender;
use orbit_agent::{
    protocol::{Error, Reply, Request, MAX_LINE},
    socket::{peer_identity, stop_pair, Listener, PeerIdentity, Stop, Stopped, Stream},
};

/// Hot-path request dispatcher invoked on the socket reader thread before
/// falling back to the main-thread `inbound` channel.
pub trait FastDispatch: Send + Sync {
    fn try_cancel(&self, connection: u64, request: &Request) -> bool;
    fn try_dispatch(&self, connection: u64, request: &Request) -> bool;
    fn begin_slow_request(&self, connection: u64);
    fn end_slow_request(&self, connection: u64);
}

/// Where a connection's replies go, one line each, without the newline.
pub type Replies = mpsc::Sender<String>;

/// What the socket's threads tell the main thread.
pub enum Inbound {
    /// Someone connected. Answer them on `replies`.
    Opened {
        connection: u64,
        replies: Replies,
        peer: PeerIdentity,
    },
    Request {
        connection: u64,
        request: Request,
    },
    /// They hung up, or the line broke. Their replies go nowhere now.
    Closed {
        connection: u64,
    },
}

/// The socket while it is served. [`Serving::stop`] ends it.
pub struct Serving {
    /// Ends the accepting thread's wait for a connection.
    stop: Stop,
    accepting: Option<JoinHandle<()>>,
    /// Every open connection, to hang up on when serving stops.
    open: Arc<Mutex<HashMap<u64, Stream>>>,
}

/// Serves the socket at `path`, telling `inbound` what happens on it.
pub fn serve(path: &Path, inbound: UnboundedSender<Inbound>) -> io::Result<Serving> {
    serve_with_router(path, inbound, None)
}

/// Serves the socket at `path`, routing eligible hot-path requests through
/// `fast_router` when present before falling back to `inbound`.
pub fn serve_with_router(
    path: &Path,
    inbound: UnboundedSender<Inbound>,
    fast_router: Option<Arc<dyn FastDispatch>>,
) -> io::Result<Serving> {
    let listener = Listener::bind(path)?;
    let (stop, stopped) = stop_pair()?;
    let open: Arc<Mutex<HashMap<u64, Stream>>> = Arc::default();
    let accepting = {
        let open = open.clone();
        std::thread::Builder::new()
            .name("agent-socket".into())
            .spawn(move || accept(listener, &stopped, &open, &inbound, fast_router.as_ref()))?
    };
    Ok(Serving {
        stop,
        accepting: Some(accepting),
        open,
    })
}

impl Serving {
    /// Stops accepting, hangs up on everyone, and removes the socket.
    pub fn stop(mut self) {
        // The accepting thread is waiting for a connection. This ends the
        // wait whatever has become of the socket's file, so the join below
        // can't wait for ever.
        self.stop.stop();
        if let Some(accepting) = self.accepting.take() {
            accepting.join().ok();
        }
        let open = std::mem::take(&mut *lock(&self.open));
        for stream in open.values() {
            stream.shutdown(std::net::Shutdown::Both).ok();
        }
    }
}

fn accept(
    listener: Listener,
    stopped: &Stopped,
    open: &Arc<Mutex<HashMap<u64, Stream>>>,
    inbound: &UnboundedSender<Inbound>,
    fast_router: Option<&Arc<dyn FastDispatch>>,
) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let stream = match listener.accept_until(stopped) {
            Ok(Some(stream)) => stream,
            // Dropping the listener removes the socket.
            Ok(None) => return,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                log::warn!("agent socket: turned away a connection: {error}");
                continue;
            }
            Err(error) => {
                log::warn!("agent socket: {error}");
                continue;
            }
        };
        let connection = NEXT.fetch_add(1, Ordering::Relaxed);
        if let Err(error) =
            start_connection(connection, stream, open, inbound, fast_router.cloned())
        {
            log::warn!("agent socket: could not take a connection: {error}");
        }
    }
}

fn start_connection(
    connection: u64,
    stream: Stream,
    open: &Arc<Mutex<HashMap<u64, Stream>>>,
    inbound: &UnboundedSender<Inbound>,
    fast_router: Option<Arc<dyn FastDispatch>>,
) -> io::Result<()> {
    let peer = peer_identity(&stream).unwrap_or_default();
    let reader = stream.try_clone()?;
    let writer = stream.try_clone()?;
    let (replies, outgoing) = mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("agent-replies".into())
        .spawn(move || write_replies(writer, &outgoing))?;
    lock(open).insert(connection, stream);
    if inbound
        .unbounded_send(Inbound::Opened {
            connection,
            replies: replies.clone(),
            peer,
        })
        .is_err()
    {
        if let Some(stream) = lock(open).remove(&connection) {
            stream.shutdown(std::net::Shutdown::Both).ok();
        }
        return Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "agent inbound channel closed",
        ));
    }
    let open_for_reader = open.clone();
    let inbound_for_reader = inbound.clone();
    if let Err(err) = std::thread::Builder::new()
        .name("agent-requests".into())
        .spawn(move || {
            read_requests(
                connection,
                reader,
                &replies,
                &inbound_for_reader,
                fast_router.as_deref(),
            );
            if let Some(stream) = lock(&open_for_reader).remove(&connection) {
                stream.shutdown(std::net::Shutdown::Both).ok();
            }
            inbound_for_reader
                .unbounded_send(Inbound::Closed { connection })
                .ok();
        })
    {
        if let Some(stream) = lock(open).remove(&connection) {
            stream.shutdown(std::net::Shutdown::Both).ok();
        }
        inbound.unbounded_send(Inbound::Closed { connection }).ok();
        return Err(err);
    }
    Ok(())
}

fn read_requests(
    connection: u64,
    stream: Stream,
    replies: &Replies,
    inbound: &UnboundedSender<Inbound>,
    fast_router: Option<&dyn FastDispatch>,
) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE as u64 + 1).read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) if line.len() > MAX_LINE => {
                let error = Error::new(
                    orbit_agent::protocol::code::BAD_REQUEST,
                    "That line is too long.",
                );
                replies.send(Reply::line_without_id(&error)).ok();
                return;
            }
            Ok(_) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        match Request::from_line(line.trim_end()) {
            Ok(request) => {
                if let Some(router) = fast_router {
                    if router.try_cancel(connection, &request)
                        || router.try_dispatch(connection, &request)
                    {
                        continue;
                    }
                    router.begin_slow_request(connection);
                }
                let sent = inbound.unbounded_send(Inbound::Request {
                    connection,
                    request,
                });
                if sent.is_err() {
                    if let Some(router) = fast_router {
                        router.end_slow_request(connection);
                    }
                    return;
                }
            }
            Err((Some(id), error)) => {
                replies.send(Reply::error(id, error).to_line()).ok();
            }
            Err((None, error)) => {
                replies.send(Reply::line_without_id(&error)).ok();
            }
        }
    }
}

/// Ends when everyone holding the connection's [`Replies`] has let go, or the
/// connection breaks.
fn write_replies(mut stream: Stream, outgoing: &mpsc::Receiver<String>) {
    for mut line in outgoing {
        line.push('\n');
        if stream.write_all(line.as_bytes()).is_err() {
            return;
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::mpsc::{unbounded, UnboundedReceiver};
    use orbit_agent::{protocol::code, socket};
    use serde_json::json;
    use std::{path::PathBuf, time::Duration};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("orbit-server-{name}-{}", std::process::id()));
            std::fs::remove_dir_all(&path).ok();
            std::fs::create_dir_all(&path).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// The next message, waiting up to five seconds for it.
    fn next(received: &mut UnboundedReceiver<Inbound>) -> Inbound {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(message) = received.try_recv() {
                return message;
            }
            assert!(std::time::Instant::now() < until, "nothing arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn read_line(stream: &Stream) -> String {
        let mut line = String::new();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    }

    #[test]
    fn requests_arrive_and_replies_go_back() {
        let folder = Folder::new("round");
        let path = folder.0.join("agent.sock");
        let (inbound, mut received) = unbounded();
        let serving = serve(&path, inbound).unwrap();

        let mut client = socket::connect(&path).unwrap();
        let Inbound::Opened {
            connection,
            replies,
            ..
        } = next(&mut received)
        else {
            panic!("expected Opened");
        };
        client
            .write_all(b"{\"id\": 1, \"method\": \"tabs\"}\n")
            .unwrap();
        let Inbound::Request {
            connection: from,
            request,
        } = next(&mut received)
        else {
            panic!("expected a request");
        };
        assert_eq!(from, connection);
        assert_eq!(request.method, "tabs");
        replies
            .send(Reply::ok(request.id, json!(["w1-t1"])).to_line())
            .unwrap();
        let reply = Reply::from_line(read_line(&client).trim_end()).unwrap();
        assert_eq!(reply.outcome, Ok(json!(["w1-t1"])));

        drop(client);
        assert!(matches!(next(&mut received), Inbound::Closed { .. }));
        serving.stop();
        assert!(!path.exists());
    }

    #[test]
    fn a_bad_line_is_answered_without_bothering_anyone() {
        let folder = Folder::new("bad");
        let path = folder.0.join("agent.sock");
        let (inbound, mut received) = unbounded();
        let serving = serve(&path, inbound).unwrap();
        let mut client = socket::connect(&path).unwrap();
        let _opened = next(&mut received);
        client.write_all(b"{\"id\": 7}\n").unwrap();
        let reply = Reply::from_line(read_line(&client).trim_end()).unwrap();
        assert_eq!(reply.id, 7);
        assert_eq!(reply.outcome.unwrap_err().code, code::BAD_REQUEST);
        serving.stop();
    }

    #[test]
    fn stopping_hangs_up_on_everyone() {
        let folder = Folder::new("stop");
        let path = folder.0.join("agent.sock");
        let (inbound, mut received) = unbounded();
        let serving = serve(&path, inbound).unwrap();
        let client = socket::connect(&path).unwrap();
        let _opened = next(&mut received);
        serving.stop();
        let mut line = String::new();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let read = BufReader::new(&client).read_line(&mut line).unwrap();
        assert_eq!(read, 0, "the connection should have ended");
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn stopping_ends_even_if_the_socket_is_gone() {
        let folder = Folder::new("gone");
        let path = folder.0.join("agent.sock");
        let (inbound, _received) = unbounded();
        let serving = serve(&path, inbound).unwrap();
        std::fs::remove_file(&path).unwrap();
        let (done, stopped) = mpsc::channel();
        std::thread::spawn(move || {
            serving.stop();
            done.send(()).ok();
        });
        stopped
            .recv_timeout(Duration::from_secs(5))
            .expect("stop should not wait for a connection that can't come");
        // And the lock is let go of, so agents can be turned on again.
        serve(&path, unbounded().0).unwrap().stop();
    }

    #[test]
    fn start_connection_cleans_up_open_map_when_inbound_is_closed() {
        let folder = Folder::new("closed-inbound");
        let path = folder.0.join("agent.sock");
        let (inbound, received) = unbounded();
        drop(received);
        let serving = serve(&path, inbound).unwrap();

        match socket::connect(&path) {
            Ok(client) => {
                let mut line = String::new();
                client
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let read = BufReader::new(&client).read_line(&mut line).unwrap();
                assert_eq!(read, 0, "failed start_connection should shut down stream");
            }
            // On Windows the server can hang up before the client's owner
            // check is done: ERROR_PIPE_NOT_CONNECTED (233), the same end.
            Err(error) => assert!(
                error.raw_os_error() == Some(233)
                    || matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::NotConnected
                    ),
                "connect failed for another reason: {error}"
            ),
        }
        assert!(
            lock(&serving.open).is_empty(),
            "failed start_connection must not leak entry in open map"
        );
        serving.stop();
    }
}
