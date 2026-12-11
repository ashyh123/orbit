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
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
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
            spawn_session_host(orbit_socket, session_id)?;
            wait_for_session_socket(&sock_path, Duration::from_secs(5))?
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

fn spawn_session_host(orbit_socket: &Path, session_id: &str) -> Result<(), Error> {
    if let Some(folder) = orbit_socket.parent().filter(|p| !p.as_os_str().is_empty()) {
        check_private_folder(folder).map_err(|err| {
            Error::new(
                code::FAILED,
                format!("Session folder {} is not private: {err}", folder.display()),
            )
        })?;
    }
    let sock_path = session_socket_path(orbit_socket, session_id);
    let log_path = log_path_for(&sock_path);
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
        .stdout(Stdio::null())
        .stderr(stderr);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map_err(|err| {
        Error::new(
            code::FAILED,
            format!("Couldn't spawn session host for '{session_id}': {err}"),
        )
    })?;
    Ok(())
}

fn open_session_log(log_path: &Path) -> io::Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(log_path)
}

fn wait_for_session_socket(sock_path: &Path, timeout: Duration) -> Result<Stream, Error> {
    let deadline = Instant::now() + timeout;
    loop {
        match connect(sock_path) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(Error::new(
                        code::FAILED,
                        format!(
                            "Session host socket {} did not become ready within {} s: {err}",
                            sock_path.display(),
                            timeout.as_secs(),
                        ),
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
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

struct ActiveGuard<'a> {
    active: &'a AtomicUsize,
    last_activity: &'a Mutex<Instant>,
}

impl<'a> ActiveGuard<'a> {
    fn enter(active: &'a AtomicUsize, last_activity: &'a Mutex<Instant>) -> Self {
        active.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut ts) = last_activity.lock() {
            *ts = Instant::now();
        }
        Self {
            active,
            last_activity,
        }
    }
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut ts) = self.last_activity.lock() {
            *ts = Instant::now();
        }
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Serves a persistent session daemon for `session_id` until closed, idle for
/// `idle_timeout`, or Orbit disconnects.
pub fn serve_session(
    orbit_socket: &Path,
    session_id: &str,
    idle_timeout: Duration,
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
        Error::new(
            code::FAILED,
            format!(
                "Couldn't bind session socket {}: {err}",
                sock_path.display()
            ),
        )
    })?;

    // Declared AFTER `listener` so Rust drops `_cleanup` FIRST (removing
    // `.meta` while `listener` still holds the `flock`) and drops `listener`
    // SECOND (removing `.sock` under its `(dev, ino)` guard and releasing the
    // `flock`).
    let _cleanup = CleanupGuard {
        meta_path: meta_path.clone(),
    };

    write_meta_file(&meta_path, session_id, &sock_path, orbit_socket)?;

    let (stop, stopped) = socket::stop_pair()
        .map_err(|err| Error::new(code::FAILED, format!("Couldn't create stop pipe: {err}")))?;

    let sessions = SessionManager::new();
    let client_slot: Arc<Mutex<Option<Arc<Client>>>> = Arc::new(Mutex::new(None));
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let active_requests = Arc::new(AtomicUsize::new(0));
    let shutdown = Arc::new(AtomicBool::new(false));

    let watchdog = {
        let stop_handle = stop;
        let client_slot = client_slot.clone();
        let last_activity = last_activity.clone();
        let active_requests = active_requests.clone();
        let shutdown = shutdown.clone();
        let poll_interval = idle_timeout
            .checked_div(4)
            .unwrap_or(Duration::from_millis(50))
            .clamp(Duration::from_millis(10), Duration::from_millis(250));
        let safe_wd_name: String = session_id.chars().filter(|&c| c != '\0').take(32).collect();
        std::thread::Builder::new()
            .name(format!("orbit-session-wd-{safe_wd_name}"))
            .spawn(move || loop {
                if shutdown.load(Ordering::Relaxed) {
                    stop_handle.stop();
                    break;
                }
                if let Ok(guard) = client_slot.lock() {
                    if let Some(client) = guard.as_ref() {
                        if !client.is_open() {
                            stop_handle.stop();
                            break;
                        }
                    }
                }
                if active_requests.load(Ordering::Relaxed) == 0 {
                    let idle = last_activity
                        .lock()
                        .map(|ts| ts.elapsed() >= idle_timeout)
                        .unwrap_or(false);
                    if idle {
                        stop_handle.stop();
                        break;
                    }
                }
                std::thread::sleep(poll_interval);
            })
            .ok()
    };

    loop {
        let stream = match listener.accept_until(&stopped) {
            Ok(Some(stream)) => stream,
            Ok(None) => break,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(_) => break,
        };

        let _active = ActiveGuard::enter(&active_requests, &last_activity);
        let should_exit =
            handle_connection(stream, orbit_socket, session_id, &sessions, &client_slot);
        if should_exit {
            shutdown.store(true, Ordering::Relaxed);
            break;
        }
    }

    shutdown.store(true, Ordering::Relaxed);
    sessions.close_all();
    if let Ok(mut guard) = client_slot.lock() {
        if let Some(client) = guard.take() {
            client.close();
        }
    }
    if let Some(handle) = watchdog {
        handle.join().ok();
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
    stream: Stream,
    orbit_socket: &Path,
    session_id: &str,
    sessions: &SessionManager,
    client_slot: &Mutex<Option<Arc<Client>>>,
) -> bool {
    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return false,
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match (&mut reader).take(MAX_LINE as u64 + 1).read_line(&mut line) {
        Ok(0) | Err(_) => return false,
        Ok(_) if line.len() > MAX_LINE => {
            let _ = write_reply(
                &mut writer,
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
                &mut writer,
                &json!({ "ok": false, "code": code::BAD_REQUEST, "message": "Invalid JSON request." }),
            );
            return false;
        }
    };

    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "close" => {
            let _ = write_reply(&mut writer, &json!({ "ok": true }));
            true
        }
        "run" => {
            let Some(script_code) = req.get("code").and_then(Value::as_str) else {
                let _ = write_reply(
                    &mut writer,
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
                        &mut writer,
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
                    let _ = write_reply(&mut writer, &payload);
                }
                Err(err) => {
                    let _ = write_reply(
                        &mut writer,
                        &json!({ "ok": false, "code": err.code, "message": err.message }),
                    );
                }
            }
            false
        }
        other => {
            let _ = write_reply(
                &mut writer,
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
            stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
            let _ = exchange_ndjson(stream, &json!({ "op": "close" }));
            // Wait briefly for the daemon's Drop guard to finish removing files.
            let deadline = Instant::now() + Duration::from_secs(2);
            while (sock_path.exists() || meta_path.exists()) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(15));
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
        let _orbit = mock_orbit(Listener::bind(&orbit_sock).unwrap());

        let session_id = "test-session";
        let serve_sock = orbit_sock.clone();
        let server_thread = std::thread::spawn(move || {
            serve_session(&serve_sock, session_id, Duration::from_secs(30)).unwrap();
        });

        let sess_sock = session_socket_path(&orbit_sock, session_id);
        let sess_meta = meta_path_for(&sess_sock);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sess_meta.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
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

        // Close session and verify cleanup.
        close_session(&orbit_sock, session_id).unwrap();
        server_thread.join().unwrap();
        assert!(!sess_sock.exists(), "session socket should be removed");
        assert!(!sess_meta.exists(), "session meta should be removed");
        assert!(list_sessions(&orbit_sock).is_empty());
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
