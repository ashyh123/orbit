//! Persistent CLI session host daemon and client for `orbit run --session <id>`.
//!
//! Each named session runs a lightweight local Unix-socket daemon (`orbit __session-host <id>`)
//! that keeps a QuickJS-NG `SessionManager` and a single persistent Orbit `Client` alive across
//! CLI invocations, exiting cleanly on `close`, idle timeout, or Orbit disconnect.

use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    client::Client,
    protocol::{code, fnv1a64, short_folder, Error, MAX_LINE, MAX_SOCKET_PATH, SOCKET_OVERRIDE},
    socket::{self, check_private_folder, connect, Listener, Stream},
};

use super::{ScriptOutput, ScriptRequest, SessionManager, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS};

/// Metadata for an active CLI session host daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub pid: u32,
    pub socket: PathBuf,
    pub log: PathBuf,
}

/// Computes the deterministic Unix socket path for `session_id` beside `orbit_socket`.
///
/// Uses `orbit_socket.parent()` + `orbit-js-<fnv1a_16hex>.sock` when it fits within
/// `MAX_SOCKET_PATH`, and falls back to the user's private short cache folder
/// (keyed by both `orbit_socket` and `session_id`) otherwise so it is always
/// `<= MAX_SOCKET_PATH`.
pub fn session_socket_path(orbit_socket: &Path, session_id: &str) -> PathBuf {
    let dir = orbit_socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("/tmp"));
    let hash = fnv1a64(session_id.as_bytes());
    let own = dir.join(format!("orbit-js-{hash:016x}.sock"));
    if own.as_os_str().len() <= MAX_SOCKET_PATH {
        return own;
    }
    if let Some(short) = short_folder() {
        let mut combined = orbit_socket.as_os_str().as_encoded_bytes().to_vec();
        combined.push(0);
        combined.extend_from_slice(session_id.as_bytes());
        let scoped_hash = fnv1a64(&combined);
        let fallback = short.join(format!("orbit-js-{scoped_hash:016x}.sock"));
        if fallback.as_os_str().len() <= MAX_SOCKET_PATH {
            return fallback;
        }
    }
    own
}

/// Returns the stderr log file path corresponding to a session socket path.
pub fn log_path_for(sock_path: &Path) -> PathBuf {
    sock_path.with_extension("log")
}

fn meta_path_for(sock_path: &Path) -> PathBuf {
    sock_path.with_extension("meta")
}

/// Runs `req` in the persistent session `session_id`, spawning the background
/// `orbit __session-host <session_id>` daemon if it is not already running.
pub fn run_in_session(
    orbit_socket: &Path,
    session_id: &str,
    req: ScriptRequest,
) -> Result<ScriptOutput, Error> {
    if session_id.contains('\0') {
        return Err(Error::new(
            code::BAD_REQUEST,
            "Session id cannot contain NUL bytes.",
        ));
    }
    let sock_path = session_socket_path(orbit_socket, session_id);
    let stream = match connect(&sock_path) {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            spawn_session_host(orbit_socket, session_id, &sock_path)?
        }
        Err(err) => {
            return Err(Error::new(
                code::FAILED,
                format!(
                    "Couldn't connect to session '{session_id}' at {}: {err}",
                    sock_path.display()
                ),
            ));
        }
    };

    let payload = json!({
        "op": "run",
        "code": req.code,
        "reset": req.reset,
        "timeout_ms": req.timeout_ms,
    });
    let reply = exchange_ndjson(stream, &payload)?;

    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
        let value = reply.get("value").cloned().unwrap_or(Value::Null);
        let logs = reply
            .get("logs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let duration_ms = reply
            .get("duration_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let image = reply.get("image").filter(|v| !v.is_null()).cloned();
        Ok(ScriptOutput {
            value,
            image,
            logs,
            duration_ms,
            left_tabs_open: false,
        })
    } else {
        let err_code = reply
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or(code::FAILED);
        let err_msg = reply
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Session script failed.");
        Err(Error::new(err_code, err_msg))
    }
}

/// Closes every descriptor this process inherited beyond stdin, stdout and
/// stderr. Call it first thing in the `__session-host` process, while it is
/// still single-threaded.
///
/// The host outlives the `sedna run` that spawned it. On macOS a parent that
/// spawns several children at once can leak one child's pipe into another,
/// because `pipe()` and `FD_CLOEXEC` are two steps there; `sedna run` then
/// passes that pipe on to the host, and the parent waiting for its other
/// child's output to end waits as long as the host lives.
#[cfg(unix)]
pub fn close_inherited_fds() {
    let Ok(entries) = fs::read_dir("/dev/fd") else {
        return;
    };
    let fds: Vec<libc::c_int> = entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    for fd in fds.into_iter().filter(|&fd| fd > 2) {
        // SAFETY: the process is single-threaded and owns nothing above
        // stderr yet. The directory's own descriptor is already closed, so
        // closing its number fails harmlessly with EBADF.
        unsafe { libc::close(fd) };
    }
}

const READY: u8 = b'R';
const CONTENDED: u8 = b'C';

fn spawn_session_host(
    orbit_socket: &Path,
    session_id: &str,
    sock_path: &Path,
) -> Result<Stream, Error> {
    if let Some(folder) = orbit_socket.parent().filter(|p| !p.as_os_str().is_empty()) {
        check_private_folder(folder).map_err(|err| {
            Error::new(
                code::FAILED,
                format!("Session folder {} is not private: {err}", folder.display()),
            )
        })?;
    }
    let log_path = log_path_for(sock_path);
    let stderr = open_session_log(&log_path).map_or_else(|_| Stdio::null(), Stdio::from);

    let exe = std::env::current_exe().map_err(|err| {
        Error::new(
            code::FAILED,
            format!("Couldn't locate sedna binary to spawn session host: {err}"),
        )
    })?;
    let mut cmd = Command::new(exe);
    cmd.arg("__session-host")
        .arg(session_id)
        .env(SOCKET_OVERRIDE, orbit_socket)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = cmd.spawn().map_err(|err| {
        Error::new(
            code::FAILED,
            format!("Couldn't spawn session host for '{session_id}': {err}"),
        )
    })?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let pipe = child.stdout.take().expect("session host stdout is piped");
    let status = read_startup_signal(pipe, deadline);
    let contended = match status {
        Ok(READY) => false,
        Ok(CONTENDED) => true,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            let err = other
                .err()
                .unwrap_or_else(|| io::Error::other("invalid readiness signal"));
            return Err(Error::new(
                code::FAILED,
                format!(
                    "Session host for '{session_id}' failed to start: {err}. See {}",
                    log_path.display()
                ),
            ));
        }
    };

    // A competing host can own the lock before it has bound its socket.
    let mut backoff = Duration::from_millis(1);
    loop {
        match connect(sock_path) {
            Ok(stream) => return Ok(stream),
            Err(err)
                if contended
                    && Instant::now() < deadline
                    && matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
            {
                std::thread::sleep(backoff.min(deadline.saturating_duration_since(Instant::now())));
                backoff = (backoff * 2).min(Duration::from_millis(50));
            }
            Err(err) => {
                return Err(Error::new(
                    code::FAILED,
                    format!(
                        "Couldn't connect to session socket {}: {err}",
                        sock_path.display()
                    ),
                ))
            }
        }
    }
}

fn read_startup_signal(mut pipe: impl Read + Send + 'static, deadline: Instant) -> io::Result<u8> {
    // ChildStdout has no portable read timeout. On timeout the caller stops
    // the child, closing the pipe and releasing the reader.
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("orbit-session-ready".into())
        .spawn(move || {
            let mut signal = [0];
            let _ = tx.send(pipe.read_exact(&mut signal).map(|()| signal[0]));
        })?;
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for session readiness",
            )
        })?
}

fn open_session_log(log_path: &Path) -> io::Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(log_path)
}

fn exchange_ndjson(mut stream: Stream, request: &Value) -> Result<Value, Error> {
    let mut line = request.to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|err| Error::new(code::FAILED, format!("Session write failed: {err}")))?;

    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    match (&mut reader)
        .take(MAX_LINE as u64 + 1)
        .read_line(&mut reply_line)
    {
        Ok(0) => {
            return Err(Error::new(
                code::FAILED,
                "Session host closed the connection before replying.",
            ))
        }
        Ok(_) if reply_line.len() > MAX_LINE => {
            return Err(Error::new(
                code::FAILED,
                "Session host reply exceeded maximum line length.",
            ))
        }
        Ok(_) => {}
        Err(err) => {
            return Err(Error::new(
                code::FAILED,
                format!("Session read failed: {err}"),
            ))
        }
    }

    serde_json::from_str(reply_line.trim_end()).map_err(|err| {
        Error::new(
            code::FAILED,
            format!("Session host returned invalid JSON: {err}"),
        )
    })
}

/// RAII cleanup guard ensuring `.meta` is removed before `Listener` releases
/// its `flock` and removes `.sock` when `serve_session` exits (normal return,
/// error, or panic).
struct CleanupGuard {
    meta_path: PathBuf,
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        fs::remove_file(&self.meta_path).ok();
    }
}

/// Serves a persistent session daemon for `session_id` until closed, idle for
/// `idle_timeout`, or Orbit disconnects.
pub fn serve_session(
    orbit_socket: &Path,
    session_id: &str,
    idle_timeout: Duration,
) -> Result<(), Error> {
    serve_session_with_ready(orbit_socket, session_id, idle_timeout, io::sink())
}

/// The hidden CLI host reports readiness to the spawning process on its private pipe.
pub fn serve_session_with_ready(
    orbit_socket: &Path,
    session_id: &str,
    idle_timeout: Duration,
    mut ready: impl Write,
) -> Result<(), Error> {
    if session_id.contains('\0') {
        return Err(Error::new(
            code::BAD_REQUEST,
            "Session id cannot contain NUL bytes.",
        ));
    }
    let sock_path = session_socket_path(orbit_socket, session_id);
    let meta_path = meta_path_for(&sock_path);

    let listener = Listener::bind(&sock_path).map_err(|err| {
        if err.kind() == io::ErrorKind::AddrInUse {
            let _ = ready.write_all(&[CONTENDED]).and_then(|()| ready.flush());
        }
        Error::new(
            code::FAILED,
            format!(
                "Couldn't bind session socket {}: {err}",
                sock_path.display()
            ),
        )
    })?;

    // On early returns, remove metadata before releasing the listener lock.
    let cleanup = CleanupGuard {
        meta_path: meta_path.clone(),
    };

    write_meta_file(&meta_path, session_id, &sock_path, orbit_socket)?;

    let (stop, stopped) = socket::stop_pair()
        .map_err(|err| Error::new(code::FAILED, format!("Couldn't create stop pipe: {err}")))?;

    let sessions = SessionManager::with_limits(idle_timeout, 1);
    let client_slot: Arc<Mutex<Option<Arc<Client>>>> = Arc::new(Mutex::new(None));
    // This host serves one request at a time. None means a request is running.
    let idle_since = Arc::new(Mutex::new(Some(Instant::now())));
    let (shutdown, shutdown_rx) = mpsc::channel::<()>();
    let watchdog = {
        let client_slot = client_slot.clone();
        let idle_since = idle_since.clone();
        let poll_interval =
            (idle_timeout / 4).clamp(Duration::from_millis(10), Duration::from_millis(250));
        let safe_wd_name: String = session_id.chars().take(32).collect();
        std::thread::Builder::new()
            .name(format!("orbit-session-wd-{safe_wd_name}"))
            .spawn(move || loop {
                let disconnected = client_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_some_and(|client| !client.is_open());
                let idle = idle_since
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some_and(|since| since.elapsed() >= idle_timeout);
                if disconnected || idle {
                    stop.stop();
                    break;
                }
                if !matches!(
                    shutdown_rx.recv_timeout(poll_interval),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            })
            .map_err(|err| {
                Error::new(
                    code::FAILED,
                    format!("Couldn't start session watchdog: {err}"),
                )
            })?
    };

    ready
        .write_all(&[READY])
        .and_then(|()| ready.flush())
        .map_err(|err| {
            Error::new(
                code::FAILED,
                format!("Couldn't signal session readiness: {err}"),
            )
        })?;
    drop(ready);

    let close_reply = loop {
        let mut stream = match listener.accept_until(&stopped) {
            Ok(Some(stream)) => stream,
            Ok(None) => break None,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(_) => break None,
        };

        *idle_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if handle_connection(
            &mut stream,
            orbit_socket,
            session_id,
            &sessions,
            &client_slot,
        ) {
            break Some(stream);
        }
        *idle_since.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    };

    drop(shutdown);
    sessions.close_all();
    if let Some(client) = client_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
        client.close();
    }
    let _ = watchdog.join();
    drop(cleanup);
    drop(listener);
    if let Some(mut stream) = close_reply {
        // A successful close permits the caller to reuse the name immediately.
        let _ = write_reply(&mut stream, &json!({ "ok": true }));
    }
    Ok(())
}

fn write_meta_file(
    meta_path: &Path,
    session_id: &str,
    sock_path: &Path,
    orbit_socket: &Path,
) -> Result<(), Error> {
    let meta = json!({
        "id": session_id,
        "pid": std::process::id(),
        "socket": sock_path.to_string_lossy(),
        "orbit_socket": orbit_socket.to_string_lossy(),
    });
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(true).write(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(meta_path).map_err(|err| {
        Error::new(
            code::FAILED,
            format!(
                "Couldn't write session metadata {}: {err}",
                meta_path.display()
            ),
        )
    })?;
    file.write_all(meta.to_string().as_bytes())
        .and_then(|_| file.flush())
        .map_err(|err| {
            Error::new(
                code::FAILED,
                format!(
                    "Couldn't write session metadata {}: {err}",
                    meta_path.display()
                ),
            )
        })?;
    Ok(())
}

/// Handles one client connection. Returns `true` if the session daemon should exit.
fn handle_connection(
    writer: &mut Stream,
    orbit_socket: &Path,
    session_id: &str,
    sessions: &SessionManager,
    client_slot: &Mutex<Option<Arc<Client>>>,
) -> bool {
    let mut line = String::new();
    match BufReader::new(&mut *writer)
        .take(MAX_LINE as u64 + 1)
        .read_line(&mut line)
    {
        Ok(0) | Err(_) => return false,
        Ok(_) if line.len() > MAX_LINE => {
            let _ = write_reply(
                writer,
                &json!({ "ok": false, "code": code::BAD_REQUEST, "message": "Request line too long." }),
            );
            return false;
        }
        Ok(_) => {}
    }

    let req: Value = match serde_json::from_str(line.trim_end()) {
        Ok(v) => v,
        Err(_) => {
            let _ = write_reply(
                writer,
                &json!({ "ok": false, "code": code::BAD_REQUEST, "message": "Invalid JSON request." }),
            );
            return false;
        }
    };

    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "close" => true,
        "run" => {
            let Some(script_code) = req.get("code").and_then(Value::as_str) else {
                let _ = write_reply(
                    writer,
                    &json!({ "ok": false, "code": code::BAD_REQUEST, "message": "Missing 'code' string." }),
                );
                return false;
            };
            let reset = req.get("reset").and_then(Value::as_bool).unwrap_or(false);
            let timeout_ms = req
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(100, MAX_TIMEOUT_MS);

            let client = match get_or_connect_client(orbit_socket, session_id, client_slot) {
                Ok(c) => c,
                Err(err) => {
                    let _ = write_reply(
                        writer,
                        &json!({ "ok": false, "code": err.code, "message": err.message }),
                    );
                    return false;
                }
            };

            let script_req = ScriptRequest {
                code: script_code.to_string(),
                session: Some(session_id.to_string()),
                reset,
                timeout_ms,
                cancel: None,
            };

            match sessions.run(client, script_req) {
                Ok(output) => {
                    let mut payload = json!({
                        "ok": true,
                        "value": output.value,
                        "logs": output.logs,
                        "duration_ms": output.duration_ms,
                    });
                    if let Some(image) = output.image {
                        payload["image"] = image;
                    }
                    let _ = write_reply(writer, &payload);
                }
                Err(err) => {
                    let _ = write_reply(
                        writer,
                        &json!({ "ok": false, "code": err.code, "message": err.message }),
                    );
                }
            }
            false
        }
        other => {
            let _ = write_reply(
                writer,
                &json!({
                    "ok": false,
                    "code": code::UNKNOWN_METHOD,
                    "message": format!("Unknown session op: {other}"),
                }),
            );
            false
        }
    }
}

fn get_or_connect_client(
    orbit_socket: &Path,
    session_id: &str,
    client_slot: &Mutex<Option<Arc<Client>>>,
) -> Result<Arc<Client>, Error> {
    let mut guard = client_slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.as_ref() {
        if existing.is_open() {
            return Ok(existing.clone());
        }
        *guard = None;
    }
    let client = Arc::new(Client::connect(
        orbit_socket,
        &format!("orbit session {session_id}"),
        env!("CARGO_PKG_VERSION"),
    )?);
    *guard = Some(client.clone());
    Ok(client)
}

fn write_reply(writer: &mut Stream, value: &Value) -> io::Result<()> {
    let mut line = value.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()
}

/// Closes a running session daemon, or cleans up stale `.sock`/`.meta` files if dead.
pub fn close_session(orbit_socket: &Path, session_id: &str) -> Result<(), Error> {
    let sock_path = session_socket_path(orbit_socket, session_id);
    let meta_path = meta_path_for(&sock_path);

    match connect(&sock_path) {
        Ok(stream) => {
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .map_err(|err| {
                    Error::new(code::FAILED, format!("Couldn't set close timeout: {err}"))
                })?;
            let reply = exchange_ndjson(stream, &json!({ "op": "close" }))?;
            if reply.get("ok") != Some(&Value::Bool(true)) {
                return Err(Error::new(
                    code::FAILED,
                    format!("Session '{session_id}' did not confirm close."),
                ));
            }
            Ok(())
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            fs::remove_file(&sock_path).ok();
            fs::remove_file(&meta_path).ok();
            Ok(())
        }
        Err(err) => Err(Error::new(
            code::FAILED,
            format!(
                "Couldn't connect to session '{session_id}' at {}: {err}",
                sock_path.display()
            ),
        )),
    }
}

/// Lists active session daemons for `orbit_socket`, filtering out stale PIDs.
pub fn list_sessions(orbit_socket: &Path) -> Vec<SessionInfo> {
    let mut dirs = Vec::new();
    if let Some(dir) = orbit_socket.parent().filter(|p| !p.as_os_str().is_empty()) {
        dirs.push((dir.to_path_buf(), true));
    }
    if let Some(short) = short_folder() {
        if !dirs.iter().any(|(d, _)| d == &short) {
            dirs.push((short, false));
        }
    }

    let orbit_str = orbit_socket.to_string_lossy();
    let mut sessions = Vec::new();
    for (dir, is_primary) in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with("orbit-js-") || !name_str.ends_with(".meta") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            // In shared fallback folder, only include sessions belonging to this `orbit_socket`.
            match val.get("orbit_socket").and_then(Value::as_str) {
                Some(meta_orbit) if meta_orbit != orbit_str => continue,
                None if !is_primary => continue,
                _ => {}
            }
            let Some(id) = val.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(pid) = val
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok())
            else {
                continue;
            };
            let Some(socket) = val.get("socket").and_then(Value::as_str) else {
                continue;
            };
            if pid_is_alive(pid) {
                let socket_path = PathBuf::from(socket);
                let log = log_path_for(&socket_path);
                sessions.push(SessionInfo {
                    id: id.to_string(),
                    pid,
                    socket: socket_path,
                    log,
                });
            }
        }
    }
    sessions.sort_by(|a, b| a.id.cmp(&b.id));
    sessions
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: kill(pid, 0) performs only an existence/permission check without sending a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn pid_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return false;
    }
    // SAFETY: opens process handle solely to query its exit code, then closes it.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: `handle` is a valid process handle from `OpenProcess`.
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    // SAFETY: `handle` is owned by this function.
    unsafe {
        CloseHandle(handle);
    }
    ok != 0 && code == STILL_ACTIVE
}

#[cfg(not(any(unix, windows)))]
fn pid_is_alive(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Reply, Request};
    use crate::socket::tests::Folder;

    #[test]
    fn startup_distinguishes_timeout_from_a_host_that_quit() {
        let (pipe, _writer) = io::pipe().unwrap();
        assert_eq!(
            read_startup_signal(pipe, Instant::now())
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            read_startup_signal(io::empty(), Instant::now() + Duration::from_secs(5))
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    fn mock_orbit(listener: Listener) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let Ok(mut writer) = stream.try_clone() else {
                return;
            };
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let Ok(req) = Request::from_line(&line) else {
                    break;
                };
                let reply = match req.method.as_str() {
                    "hello" => Reply::ok(req.id, json!({ "protocol": 1, "orbit": "test" })),
                    "echo" => Reply::ok(req.id, req.params),
                    "disconnect" => break,
                    other => Reply::error(
                        req.id,
                        Error::new(code::UNKNOWN_METHOD, format!("no {other}")),
                    ),
                };
                if writer
                    .write_all((reply.to_line() + "\n").as_bytes())
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    #[test]
    fn socket_path_is_deterministic_and_within_limit() {
        let orbit_sock =
            PathBuf::from("/Users/someone/Library/Application Support/Sedna/agent.sock");
        let p1 = session_socket_path(&orbit_sock, "my-session");
        let p2 = session_socket_path(&orbit_sock, "my-session");
        let p3 = session_socket_path(&orbit_sock, "other-session");
        assert_eq!(p1, p2);
        assert_ne!(p1, p3);
        assert!(p1.as_os_str().len() <= MAX_SOCKET_PATH);
        assert_eq!(p1.parent(), orbit_sock.parent());
    }

    #[test]
    fn serve_run_list_and_close_session_against_mock_orbit() {
        let folder = Folder::new("sess-host");
        let orbit_sock = folder.0.join("agent.sock");
        let orbit = mock_orbit(Listener::bind(&orbit_sock).unwrap());

        let session_id = "test-session";
        let serve_sock = orbit_sock.clone();
        let (signal, ready) = io::pipe().unwrap();
        let server_thread = std::thread::spawn(move || {
            serve_session_with_ready(&serve_sock, session_id, Duration::from_secs(30), ready)
                .unwrap();
        });

        let sess_sock = session_socket_path(&orbit_sock, session_id);
        let sess_meta = meta_path_for(&sess_sock);
        assert_eq!(
            read_startup_signal(signal, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );
        #[cfg(unix)]
        assert!(sess_sock.exists(), "session socket should exist");
        assert!(sess_meta.exists(), "session meta should exist");

        // Verify list_sessions sees the active session.
        let listed = list_sessions(&orbit_sock);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, session_id);
        assert_eq!(listed[0].pid, std::process::id());
        assert_eq!(listed[0].socket, sess_sock);
        assert_eq!(listed[0].log, log_path_for(&sess_sock));

        // Call 1: define a variable and call mock Orbit `echo`.
        let out1 = run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "const x = 10; const r = await orbit.call('echo', { n: x }); r.n".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert_eq!(out1.value, json!(10));

        // Call 2: verify `x` persisted in the same session.
        let out2 = run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "x + 5".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert_eq!(out2.value, json!(15));

        close_session(&orbit_sock, session_id).unwrap();
        assert!(!sess_sock.exists(), "session socket should be removed");
        assert!(!sess_meta.exists(), "session meta should be removed");
        assert!(list_sessions(&orbit_sock).is_empty());
        server_thread.join().unwrap();
        orbit.join().unwrap();
    }

    #[test]
    fn browser_disconnect_stops_the_host_without_waiting_for_idle() {
        let folder = Folder::new("sess-eof");
        let orbit_sock = folder.0.join("agent.sock");
        let orbit = mock_orbit(Listener::bind(&orbit_sock).unwrap());
        let (signal, ready) = io::pipe().unwrap();
        let (done, finished) = mpsc::channel();
        let serve_sock = orbit_sock.clone();
        let server = std::thread::spawn(move || {
            let result =
                serve_session_with_ready(&serve_sock, "eof", Duration::from_secs(30), ready);
            done.send(result).unwrap();
        });
        assert_eq!(
            read_startup_signal(signal, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );
        let req = ScriptRequest::from_args(&json!({
            "code": "return await orbit.call('disconnect', {});",
            "timeout_ms": 2000,
        }))
        .unwrap();
        assert!(run_in_session(&orbit_sock, "eof", req).is_err());
        finished
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        server.join().unwrap();
        orbit.join().unwrap();
        assert!(list_sessions(&orbit_sock).is_empty());
        assert!(!session_socket_path(&orbit_sock, "eof").exists());
    }

    #[test]
    fn close_requires_an_acknowledgement() {
        let folder = Folder::new("no-ack");
        let orbit_sock = folder.0.join("agent.sock");
        let sock = session_socket_path(&orbit_sock, "test");
        let listener = Listener::bind(&sock).unwrap();
        let failed = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream).read_line(&mut request).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&request).unwrap()["op"],
                "close"
            );
        });
        assert_eq!(
            close_session(&orbit_sock, "test").unwrap_err().code,
            code::FAILED
        );
        failed.join().unwrap();
    }

    #[test]
    fn serve_session_exits_on_idle_timeout_and_cleans_up() {
        let folder = Folder::new("sess-idle");
        let orbit_sock = folder.0.join("agent.sock");
        let session_id = "idle-test";
        let sess_sock = session_socket_path(&orbit_sock, session_id);
        let sess_meta = meta_path_for(&sess_sock);

        serve_session(&orbit_sock, session_id, Duration::from_millis(80)).unwrap();

        assert!(!sess_sock.exists());
        assert!(!sess_meta.exists());
    }

    #[test]
    fn log_path_and_permissions_are_0600() {
        let folder = Folder::new("sess-log");
        let sock = folder.0.join("orbit-js-0123456789abcdef.sock");
        let log = log_path_for(&sock);
        assert_eq!(log, folder.0.join("orbit-js-0123456789abcdef.log"));

        let file = open_session_log(&log).unwrap();
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&log).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
