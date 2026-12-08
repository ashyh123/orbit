//! One connection to Orbit, as an agent's end holds it.
//!
//! Requests can overlap: an agent may ask for a screenshot while Orbit is
//! still waiting for the person to answer a `switch_space` to a space that
//! asks first. So every request
//! carries its own id, a thread reads Orbit's answers as they come, and each
//! goes to the call waiting for it.

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::{
    protocol::{self, code, Error, Reply, Request, MAX_LINE},
    socket::{self, Stream},
};

type ReplyCallback = Box<dyn FnOnce(Result<Value, Error>) + Send>;
type Waiting = Arc<Mutex<HashMap<u64, ReplyCallback>>>;

/// See the module documentation.
pub struct Client {
    writer: Mutex<Stream>,
    waiting: Waiting,
    next_id: AtomicU64,
    open: Arc<AtomicBool>,
    /// What Orbit said to `hello`.
    pub orbit: Value,
}

/// What a call is told when Sedna goes away before answering.
pub const ORBIT_LEFT: &str = "Sedna closed the connection: it quit, or agents were turned off.";

impl Client {
    /// Connects to the socket at `path` and says hello as `name` `version`.
    pub fn connect(path: &Path, name: &str, version: &str) -> Result<Self, Error> {
        let stream = match socket::connect(path) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) && should_auto_launch(path) =>
            {
                if let Some(target) = find_orbit_launch_target() {
                    if launch_orbit_in_background(&target).is_ok() {
                        wait_for_socket(path, AUTO_LAUNCH_TIMEOUT)
                            .map_err(|err| not_reachable(path, &err))?
                    } else {
                        return Err(not_reachable(path, &error));
                    }
                } else {
                    return Err(not_reachable(path, &error));
                }
            }
            Err(error) => return Err(not_reachable(path, &error)),
        };
        let reader = stream
            .try_clone()
            .map_err(|error| Error::new(code::FAILED, error.to_string()))?;
        let waiting: Waiting = Arc::default();
        let open = Arc::new(AtomicBool::new(true));
        {
            let waiting = waiting.clone();
            let open = open.clone();
            std::thread::Builder::new()
                .name("orbit-replies".into())
                .spawn(move || read_replies(reader, &waiting, &open))
                .map_err(|error| Error::new(code::FAILED, error.to_string()))?;
        }
        let mut client = Self {
            writer: Mutex::new(stream),
            waiting,
            next_id: AtomicU64::new(1),
            open,
            orbit: Value::Null,
        };
        client.orbit = client.call(
            "hello",
            protocol::hello_params(name, version),
            Some(Duration::from_secs(10)),
        )?;
        Ok(client)
    }

    /// Sends `method` with `params` and invokes `on_reply` once Orbit answers
    /// or the connection drops, returning the allocated request id.
    pub fn start_call(
        &self,
        method: &str,
        params: Value,
        on_reply: ReplyCallback,
    ) -> Result<u64, Error> {
        if !self.is_open() {
            return Err(Error::new(code::FAILED, ORBIT_LEFT));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.lock_waiting().insert(id, on_reply);
        let request = Request {
            id,
            method: method.to_string(),
            params,
        };
        let mut line = request.to_line();
        line.push('\n');
        let sent = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("the connection broke"))
            .and_then(|mut writer| writer.write_all(line.as_bytes()));
        if let Err(error) = sent {
            self.lock_waiting().remove(&id);
            return Err(Error::new(
                code::FAILED,
                format!("Couldn't reach Orbit: {error}"),
            ));
        }
        Ok(id)
    }

    /// Drops the pending callback for `id` and sends a `cancel` request to Orbit.
    pub fn cancel_pending(&self, id: u64) {
        self.lock_waiting().remove(&id);
        self.send_cancel(id);
    }

    /// Sends `method` and waits for Orbit's answer, for up to `timeout` if
    /// one is given.
    pub fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, Error> {
        let (sender, answer) = mpsc::channel();
        let id = self.start_call(
            method,
            params,
            Box::new(move |outcome| {
                let _ = sender.send(outcome);
            }),
        )?;
        let received = match timeout {
            Some(timeout) => answer.recv_timeout(timeout).map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => Error::new(
                    code::FAILED,
                    format!(
                        "Orbit didn't answer {method} within {} s.",
                        timeout.as_secs()
                    ),
                ),
                mpsc::RecvTimeoutError::Disconnected => Error::new(code::FAILED, ORBIT_LEFT),
            }),
            None => answer
                .recv()
                .map_err(|_| Error::new(code::FAILED, ORBIT_LEFT)),
        };
        if received.is_err() {
            self.lock_waiting().remove(&id);
        }
        received?
    }

    /// Sends a fire-and-forget `cancel` request for an in-flight request id.
    pub fn send_cancel(&self, target_id: u64) {
        if !self.is_open() {
            return;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = Request {
            id,
            method: "cancel".to_string(),
            params: json!({ "id": target_id }),
        };
        let mut line = request.to_line();
        line.push('\n');
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.write_all(line.as_bytes());
        }
    }

    /// Sends `method` and waits for Orbit's answer, polling `cancel` at short
    /// intervals so an external cancellation aborts the wait and forwards a
    /// `cancel` request to Orbit.
    pub fn call_cancellable(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Value, Error> {
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::new(code::REFUSED, "Cancelled."));
        }
        let (sender, answer) = mpsc::channel();
        let id = self.start_call(
            method,
            params,
            Box::new(move |outcome| {
                let _ = sender.send(outcome);
            }),
        )?;

        const POLL_STEP: Duration = Duration::from_millis(25);
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            if cancel.load(Ordering::SeqCst) {
                self.cancel_pending(id);
                return Err(Error::new(code::REFUSED, "Cancelled."));
            }
            let wait_for = match deadline {
                Some(dl) => {
                    let remaining = dl.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        self.lock_waiting().remove(&id);
                        return Err(Error::new(
                            code::FAILED,
                            format!(
                                "Orbit didn't answer {method} within {} s.",
                                timeout.unwrap_or_default().as_secs()
                            ),
                        ));
                    }
                    remaining.min(POLL_STEP)
                }
                None => POLL_STEP,
            };
            match answer.recv_timeout(wait_for) {
                Ok(outcome) => return outcome,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.lock_waiting().remove(&id);
                    return Err(Error::new(code::FAILED, ORBIT_LEFT));
                }
            }
        }
    }

    /// Hangs up. Calls still waiting fail at once, and Orbit learns that this
    /// agent is done.
    pub fn close(&self) {
        if let Ok(writer) = self.writer.lock() {
            writer.shutdown(std::net::Shutdown::Both).ok();
        }
    }

    /// Whether Orbit is still on the other end, as far as is known.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    fn lock_waiting(&self) -> std::sync::MutexGuard<'_, HashMap<u64, ReplyCallback>> {
        self.waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Ends the reading thread too.
        self.close();
    }
}

fn read_replies(stream: Stream, waiting: &Waiting, open: &AtomicBool) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE as u64 + 1).read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > MAX_LINE => break,
            Ok(_) => {}
        }
        let Some(reply) = Reply::from_line(line.trim_end()) else {
            continue;
        };
        let callback = waiting
            .lock()
            .ok()
            .and_then(|mut waiting| waiting.remove(&reply.id));
        if let Some(callback) = callback {
            callback(reply.outcome);
        }
    }
    open.store(false, Ordering::Relaxed);
    fail_all_waiting(waiting);
}

fn fail_all_waiting(waiting: &Waiting) {
    let callbacks: Vec<_> = waiting
        .lock()
        .map(|mut map| map.drain().map(|(_, cb)| cb).collect())
        .unwrap_or_default();
    for callback in callbacks {
        callback(Err(Error::new(code::FAILED, ORBIT_LEFT)));
    }
}

/// Why Orbit couldn't be reached, said so the agent can tell its person what
/// to do.
fn not_reachable(path: &Path, error: &io::Error) -> Error {
    let message = match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "Sedna isn't running, or agents are turned off. Ask the person to open Sedna and \
             turn on Settings › Experimental › Let agents use Sedna."
                .to_string()
        }
        io::ErrorKind::PermissionDenied => format!(
            "Sedna's socket at {} belongs to someone else, so it wasn't used: {error}",
            path.display()
        ),
        _ => format!("Couldn't reach Sedna at {}: {error}", path.display()),
    };
    Error::new(code::FAILED, message)
}

const AUTO_LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
const AUTO_LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(100);

fn should_auto_launch_for(
    path: &Path,
    opt_out: bool,
    has_explicit_app: bool,
    default_path: Option<&Path>,
) -> bool {
    if cfg!(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows"
    ))) || opt_out
    {
        return false;
    }
    if path.file_name().and_then(|n| n.to_str()) == Some(protocol::CLI_SOCKET_NAME) {
        return false;
    }
    if has_explicit_app {
        return true;
    }
    default_path.is_some_and(|default| default == path)
}

fn should_auto_launch(path: &Path) -> bool {
    should_auto_launch_for(
        path,
        std::env::var_os("SEDNA_NO_AUTO_LAUNCH").is_some()
            || std::env::var_os("ORBIT_NO_AUTO_LAUNCH").is_some(),
        std::env::var_os("SEDNA_AUTO_LAUNCH_APP").is_some()
            || std::env::var_os("ORBIT_AUTO_LAUNCH_APP").is_some(),
        protocol::socket_path().as_deref(),
    )
}

#[cfg(any(target_os = "macos", test))]
fn app_bundle_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    (bundle_dir.extension().and_then(|e| e.to_str()) == Some("app"))
        .then(|| bundle_dir.to_path_buf())
}

#[cfg(target_os = "macos")]
fn find_orbit_app_bundle() -> Option<PathBuf> {
    for var in ["SEDNA_AUTO_LAUNCH_APP", "ORBIT_AUTO_LAUNCH_APP"] {
        if let Some(path) = std::env::var_os(var) {
            let candidate = PathBuf::from(path);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bundle) = app_bundle_from_exe(&exe) {
            return Some(bundle);
        }
    }
    let installed = PathBuf::from("/Applications/Sedna.app");
    installed.exists().then_some(installed)
}

#[cfg(target_os = "macos")]
fn find_orbit_launch_target() -> Option<PathBuf> {
    find_orbit_app_bundle()
}

#[cfg(target_os = "macos")]
fn launch_orbit_in_background(app: &Path) -> io::Result<()> {
    std::process::Command::new("/usr/bin/open")
        .args(["-g", "-j", "-a"])
        .arg(app)
        .args(["--args", "--background"])
        .spawn()?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn find_orbit_binary() -> Option<PathBuf> {
    for var in ["SEDNA_AUTO_LAUNCH_APP", "ORBIT_AUTO_LAUNCH_APP"] {
        if let Some(path) = std::env::var_os(var) {
            let candidate = PathBuf::from(path);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name("orbit-browser");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let local = home.join(".local/bin/orbit-browser");
        if local.is_file() {
            return Some(local);
        }
    }
    for sys in ["/usr/local/bin/orbit-browser", "/usr/bin/orbit-browser"] {
        let candidate = PathBuf::from(sys);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join("orbit-browser");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn find_orbit_launch_target() -> Option<PathBuf> {
    find_orbit_binary()
}

#[cfg(target_os = "linux")]
fn launch_orbit_in_background(bin: &Path) -> io::Result<()> {
    use std::process::Stdio;
    std::process::Command::new(bin)
        .arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn find_orbit_binary() -> Option<PathBuf> {
    for var in ["SEDNA_AUTO_LAUNCH_APP", "ORBIT_AUTO_LAUNCH_APP"] {
        if let Some(path) = std::env::var_os(var) {
            let candidate = PathBuf::from(path);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name("orbit-browser.exe");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        let installed = local_app_data
            .join("Programs")
            .join("Sedna")
            .join("orbit-browser.exe");
        if installed.is_file() {
            return Some(installed);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn find_orbit_launch_target() -> Option<PathBuf> {
    find_orbit_binary()
}

#[cfg(target_os = "windows")]
fn launch_orbit_in_background(bin: &Path) -> io::Result<()> {
    use std::{os::windows::process::CommandExt, process::Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    std::process::Command::new(bin)
        .arg("--background")
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn find_orbit_launch_target() -> Option<PathBuf> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn launch_orbit_in_background(_target: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "auto-launch is not supported on this platform",
    ))
}

fn wait_for_socket(path: &Path, timeout: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + timeout;
    loop {
        match socket::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(err);
                }
                std::thread::sleep(AUTO_LAUNCH_POLL_INTERVAL);
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::socket::{tests::Folder, Listener};
    use serde_json::json;

    /// A stand-in for Orbit: answers `hello`, echoes `echo`, holds `wait`
    /// until `release` arrives, says with `held` how many it holds, and hangs
    /// up on `bye`.
    pub(crate) fn fake_orbit(listener: Listener) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut held: Vec<u64> = Vec::new();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let request = Request::from_line(&line).unwrap();
                let reply = match request.method.as_str() {
                    "hello" => Some(Reply::ok(
                        request.id,
                        json!({ "protocol": 1, "orbit": "test" }),
                    )),
                    "echo" => Some(Reply::ok(request.id, request.params)),
                    "wait" => {
                        held.push(request.id);
                        None
                    }
                    "held" => Some(Reply::ok(request.id, json!(held.len()))),
                    "release" => {
                        for id in held.drain(..) {
                            let line = Reply::ok(id, json!("released")).to_line() + "\n";
                            writer.write_all(line.as_bytes()).unwrap();
                        }
                        Some(Reply::ok(request.id, json!("done")))
                    }
                    "bye" => break,
                    other => Some(Reply::error(
                        request.id,
                        Error::new(code::UNKNOWN_METHOD, format!("no {other}")),
                    )),
                };
                if let Some(reply) = reply {
                    writer
                        .write_all((reply.to_line() + "\n").as_bytes())
                        .unwrap();
                }
            }
        })
    }

    #[test]
    fn it_says_hello_and_gets_answers() {
        let folder = Folder::new("client");
        let path = folder.0.join("agent.sock");
        let orbit = fake_orbit(Listener::bind(&path).unwrap());
        let client = Client::connect(&path, "test", "1").unwrap();
        assert_eq!(client.orbit["orbit"], "test");
        let echoed = client.call("echo", json!({ "a": 1 }), None).unwrap();
        assert_eq!(echoed, json!({ "a": 1 }));
        let error = client.call("nope", json!({}), None).unwrap_err();
        assert_eq!(error.code, code::UNKNOWN_METHOD);
        drop(client);
        orbit.join().unwrap();
    }

    #[test]
    fn calls_overlap() {
        let folder = Folder::new("overlap");
        let path = folder.0.join("agent.sock");
        let orbit = fake_orbit(Listener::bind(&path).unwrap());
        let client = Arc::new(Client::connect(&path, "test", "1").unwrap());
        let waiting = {
            let client = client.clone();
            std::thread::spawn(move || client.call("wait", json!({}), None))
        };
        // Once the first is waiting in Orbit, another is still answered.
        while client.call("held", json!({}), None).unwrap() != json!(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            client.call("echo", json!({ "n": 2 }), None).unwrap(),
            json!({ "n": 2 })
        );
        assert_eq!(
            client.call("release", json!({}), None).unwrap(),
            json!("done")
        );
        assert_eq!(waiting.join().unwrap().unwrap(), json!("released"));
        drop(client);
        orbit.join().unwrap();
    }

    #[test]
    fn a_waiting_call_hears_when_orbit_leaves() {
        let folder = Folder::new("leaves");
        let path = folder.0.join("agent.sock");
        let orbit = fake_orbit(Listener::bind(&path).unwrap());
        let client = Arc::new(Client::connect(&path, "test", "1").unwrap());
        let waiting = {
            let client = client.clone();
            std::thread::spawn(move || client.call("wait", json!({}), None))
        };
        while client.call("held", json!({}), None).unwrap() != json!(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        client
            .call("bye", json!({}), Some(Duration::from_millis(500)))
            .ok();
        let error = waiting.join().unwrap().unwrap_err();
        assert_eq!(error.message, ORBIT_LEFT);
        assert!(!client.is_open());
        orbit.join().unwrap();
    }

    #[test]
    fn no_orbit_says_what_to_do() {
        let folder = Folder::new("none");
        let error = Client::connect(&folder.0.join("agent.sock"), "test", "1")
            .err()
            .unwrap();
        assert!(
            error.message.contains("Settings › Experimental"),
            "{}",
            error.message
        );
    }

    #[test]
    fn call_cancellable_aborts_blocked_call_and_sends_cancel() {
        let folder = Folder::new("cancel");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let (cancel_tx, cancel_rx) = mpsc::channel::<u64>();
        let (wait_tx, wait_rx) = mpsc::channel::<u64>();
        let orbit = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let request = Request::from_line(&line).unwrap();
                let reply = match request.method.as_str() {
                    "hello" => Some(Reply::ok(
                        request.id,
                        json!({ "protocol": 1, "orbit": "test" }),
                    )),
                    "wait" => {
                        let _ = wait_tx.send(request.id);
                        None
                    }
                    "cancel" => {
                        if let Some(target_id) = request.params.get("id").and_then(Value::as_u64) {
                            let _ = cancel_tx.send(target_id);
                        }
                        None
                    }
                    _ => Some(Reply::ok(request.id, json!({}))),
                };
                if let Some(reply) = reply {
                    writer
                        .write_all((reply.to_line() + "\n").as_bytes())
                        .unwrap();
                }
            }
        });

        let client = Arc::new(Client::connect(&path, "test", "1").unwrap());
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = {
            let client = client.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                client.call_cancellable("wait", json!({}), Some(Duration::from_secs(10)), &cancel)
            })
        };

        let waited_id = wait_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        cancel.store(true, Ordering::SeqCst);

        let err = handle.join().unwrap().unwrap_err();
        assert_eq!(err.code, code::REFUSED);
        assert_eq!(err.message, "Cancelled.");

        let cancelled_id = cancel_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(cancelled_id, waited_id);

        drop(client);
        orbit.join().unwrap();
    }

    #[test]
    fn auto_launch_disabled_for_custom_socket_by_default() {
        let default_sock = Path::new("/tmp/orbit-default/agent.sock");
        let custom_sock = Path::new("/tmp/orbit-custom/agent.sock");
        let cli_sock = Path::new("/tmp/orbit-default/cli.sock");
        assert!(!should_auto_launch_for(
            custom_sock,
            false,
            false,
            Some(default_sock)
        ));
        assert!(!should_auto_launch_for(
            cli_sock,
            false,
            true,
            Some(default_sock)
        ));
        if cfg!(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        )) {
            assert!(should_auto_launch_for(
                default_sock,
                false,
                false,
                Some(default_sock)
            ));
            assert!(should_auto_launch_for(
                custom_sock,
                false,
                true,
                Some(default_sock)
            ));
        }
    }

    #[test]
    fn auto_launch_respects_opt_out_flag() {
        let default_sock = Path::new("/tmp/orbit-default/agent.sock");
        assert!(!should_auto_launch_for(
            default_sock,
            true,
            true,
            Some(default_sock)
        ));
    }

    #[test]
    fn find_orbit_app_from_exe_inside_bundle() {
        let exe = Path::new("/Applications/Sedna.app/Contents/MacOS/sedna");
        assert_eq!(
            app_bundle_from_exe(exe),
            Some(PathBuf::from("/Applications/Sedna.app"))
        );
        let dev_exe = Path::new("/repo/target/debug/sedna");
        assert_eq!(app_bundle_from_exe(dev_exe), None);
    }
}
