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

use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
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

/// Returns the persistent Space/Task binding sidecar path for a session socket.
pub fn binding_path_for(sock_path: &Path) -> PathBuf {
    sock_path.with_extension("binding.json")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SessionBinding {
    #[serde(default)]
    space_id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
}

impl SessionBinding {
    fn is_empty(&self) -> bool {
        self.space_id.is_none() && self.task_id.is_none()
    }
}

static BINDING_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn normalize_opt_str(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_binding_file(binding_path: &Path) -> SessionBinding {
    let Ok(raw) = fs::read_to_string(binding_path) else {
        return SessionBinding::default();
    };
    let mut binding: SessionBinding = serde_json::from_str(&raw).unwrap_or_default();
    binding.space_id = normalize_opt_str(binding.space_id.as_deref());
    binding.task_id = normalize_opt_str(binding.task_id.as_deref());
    binding
}

fn remove_binding_file(binding_path: &Path) {
    fs::remove_file(binding_path).ok();
}

fn write_binding_file(binding_path: &Path, binding: &SessionBinding) -> Result<(), Error> {
    if binding.is_empty() {
        remove_binding_file(binding_path);
        return Ok(());
    }
    let data = serde_json::to_string(binding).map_err(|err| {
        Error::new(
            code::FAILED,
            format!("Couldn't serialize session binding: {err}"),
        )
    })?;
    let seq = BINDING_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{seq}",
        binding_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("binding.json"),
        std::process::id()
    );
    let tmp_path = binding_path.with_file_name(tmp_name);
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true).mode(0o600);
    let write_res = (|| -> io::Result<()> {
        let mut file = opts.open(&tmp_path)?;
        file.write_all(data.as_bytes())?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp_path, binding_path)
    })();
    if let Err(err) = write_res {
        fs::remove_file(&tmp_path).ok();
        return Err(Error::new(
            code::FAILED,
            format!(
                "Couldn't write session binding {}: {err}",
                binding_path.display()
            ),
        ));
    }
    Ok(())
}

/// Runs `req` in the persistent session `session_id`, spawning the background
/// `orbit __session-host <session_id>` daemon if it is not already running.
pub fn run_in_session(
    orbit_socket: &Path,
    session_id: &str,
    req: ScriptRequest,
) -> Result<ScriptOutput, Error> {
    run_in_session_with_binding(orbit_socket, session_id, req, None, None)
}

/// Runs `req` in the persistent session `session_id` with optional explicit
/// `space` or `task_id` attachment overrides.
pub fn run_in_session_with_binding(
    orbit_socket: &Path,
    session_id: &str,
    req: ScriptRequest,
    space: Option<&str>,
    task_id: Option<&str>,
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

    let mut payload = json!({
        "op": "run",
        "code": req.code,
        "reset": req.reset,
        "timeout_ms": req.timeout_ms,
    });
    if let Some(s) = normalize_opt_str(space) {
        payload["space"] = Value::String(s);
    }
    if let Some(t) = normalize_opt_str(task_id) {
        payload["task_id"] = Value::String(t);
    }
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
    opts.create(true).append(true).mode(0o600);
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
    let binding_path = binding_path_for(&sock_path);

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
    let workspace_attached = AtomicBool::new(false);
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
            &binding_path,
            &sessions,
            &client_slot,
            &workspace_attached,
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
    opts.create(true).truncate(true).write(true).mode(0o600);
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
    binding_path: &Path,
    sessions: &SessionManager,
    client_slot: &Mutex<Option<Arc<Client>>>,
    workspace_attached: &AtomicBool,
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
        "close" => {
            remove_binding_file(binding_path);
            true
        }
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
            let explicit_space = normalize_opt_str(req.get("space").and_then(Value::as_str));
            let explicit_task_id = normalize_opt_str(req.get("task_id").and_then(Value::as_str));

            if reset {
                remove_binding_file(binding_path);
            }

            let (client, freshly_connected) = match get_or_connect_client(
                orbit_socket,
                session_id,
                binding_path,
                explicit_space.as_deref(),
                explicit_task_id.as_deref(),
                client_slot,
            ) {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = write_reply(
                        writer,
                        &json!({ "ok": false, "code": err.code, "message": err.message }),
                    );
                    return false;
                }
            };

            if !freshly_connected {
                if explicit_space.is_some() || explicit_task_id.is_some() {
                    if let Err(err) = apply_explicit_binding(
                        &client,
                        session_id,
                        binding_path,
                        explicit_space.as_deref(),
                        explicit_task_id.as_deref(),
                    ) {
                        let _ = write_reply(
                            writer,
                            &json!({ "ok": false, "code": err.code, "message": err.message }),
                        );
                        return false;
                    }
                } else if !workspace_attached.load(Ordering::Relaxed) {
                    restore_persisted_binding(&client, session_id, binding_path);
                }
            }

            let prev_binding = read_binding_file(binding_path);

            let script_req = ScriptRequest {
                code: script_code.to_string(),
                session: Some(session_id.to_string()),
                reset,
                timeout_ms,
                cancel: None,
            };

            let run_result = sessions.run(client.clone(), script_req);
            let still_attached = sync_binding_after_run(
                &client,
                binding_path,
                &prev_binding,
                explicit_space.as_deref(),
                explicit_task_id.as_deref(),
            );
            workspace_attached.store(still_attached, Ordering::Relaxed);

            match run_result {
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

const BINDING_CALL_TIMEOUT: Duration = Duration::from_secs(10);

fn is_task_not_found(err: &Error) -> bool {
    let msg = err.message.to_ascii_lowercase();
    msg.contains("no persistent task") || msg.contains("no longer open")
}

fn is_space_not_found(err: &Error) -> bool {
    let msg = err.message.to_ascii_lowercase();
    (err.code == code::REFUSED && msg.contains("no space called")) || msg.contains("not found")
}

fn is_benign_binding_error(err: &Error) -> bool {
    err.code == code::UNKNOWN_METHOD
}

fn apply_explicit_binding(
    client: &Client,
    session_id: &str,
    binding_path: &Path,
    explicit_space: Option<&str>,
    explicit_task_id: Option<&str>,
) -> Result<(), Error> {
    let mut binding = read_binding_file(binding_path);
    let mut changed = false;

    if let Some(tid) = explicit_task_id {
        match client.call(
            "task",
            json!({ "action": "claim", "task_id": tid }),
            Some(BINDING_CALL_TIMEOUT),
        ) {
            Ok(res) => {
                binding.task_id = Some(tid.to_string());
                if let Some(sid) = normalize_opt_str(res.get("space_id").and_then(Value::as_str)) {
                    binding.space_id = Some(sid);
                }
                changed = true;
            }
            Err(err) if is_task_not_found(&err) || is_benign_binding_error(&err) => {
                // The script itself may create the task via `orbit.open(url, { task_id })`.
                if binding.task_id.as_deref() != Some(tid) {
                    binding.task_id = Some(tid.to_string());
                    changed = true;
                }
            }
            Err(err) => return Err(err),
        }
    } else if let Some(space) = explicit_space {
        match client.call(
            "switch_space",
            json!({ "space": space, "reason": format!("attach session {session_id}") }),
            Some(BINDING_CALL_TIMEOUT),
        ) {
            Ok(res) => {
                let resolved = normalize_opt_str(res.get("space_id").and_then(Value::as_str))
                    .or_else(|| {
                        normalize_opt_str(res.get("current").and_then(Value::as_str))
                            .filter(|s| !s.eq_ignore_ascii_case("agents"))
                    });
                binding.space_id = resolved;
                binding.task_id = None;
                changed = true;
            }
            Err(err) if is_benign_binding_error(&err) => {}
            Err(err) => return Err(err),
        }
    }

    if changed {
        let _ = write_binding_file(binding_path, &binding);
    }
    Ok(())
}

fn restore_persisted_binding(client: &Client, session_id: &str, binding_path: &Path) {
    let mut binding = read_binding_file(binding_path);
    if binding.is_empty() {
        return;
    }
    let original = binding.clone();

    if let Some(tid) = binding.task_id.clone() {
        match client.call(
            "task",
            json!({ "action": "claim", "task_id": tid }),
            Some(BINDING_CALL_TIMEOUT),
        ) {
            Ok(res) => {
                if let Some(sid) = normalize_opt_str(res.get("space_id").and_then(Value::as_str)) {
                    binding.space_id = Some(sid);
                }
                if binding != original {
                    let _ = write_binding_file(binding_path, &binding);
                }
                return;
            }
            Err(err) if is_task_not_found(&err) => {
                binding.task_id = None;
            }
            Err(_) => {
                return;
            }
        }
    }

    if let Some(sid) = binding.space_id.clone() {
        match client.call(
            "switch_space",
            json!({ "space": sid, "reason": format!("resume session {session_id}") }),
            Some(BINDING_CALL_TIMEOUT),
        ) {
            Ok(res) => {
                binding.space_id = normalize_opt_str(res.get("space_id").and_then(Value::as_str))
                    .or_else(|| {
                        normalize_opt_str(res.get("current").and_then(Value::as_str))
                            .filter(|s| !s.eq_ignore_ascii_case("agents"))
                    })
                    .or(Some(sid));
            }
            Err(err) if is_space_not_found(&err) => {
                binding.space_id = None;
            }
            Err(_) => {}
        }
    }

    if binding != original {
        let _ = write_binding_file(binding_path, &binding);
    }
}

/// Synchronizes `.binding.json` from live `spaces` / `task list` state after a
/// script run. Returns `true` when the connection remains attached to a
/// concrete Space (`current` is not `"agents"` / empty).
fn sync_binding_after_run(
    client: &Client,
    binding_path: &Path,
    prev: &SessionBinding,
    explicit_space: Option<&str>,
    explicit_task_id: Option<&str>,
) -> bool {
    if !client.is_open() {
        return false;
    }
    let Ok(spaces_val) = client.call("spaces", json!({}), Some(BINDING_CALL_TIMEOUT)) else {
        return false;
    };

    let mut next = prev.clone();
    let current = normalize_opt_str(spaces_val.get("current").and_then(Value::as_str))
        .filter(|s| !s.eq_ignore_ascii_case("agents"));
    let still_attached = current.is_some();
    let spaces_array = spaces_val.get("spaces").and_then(Value::as_array);
    let known_space_ids: Vec<&str> = spaces_array
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let space_exists = |sid: &str| spaces_array.is_some() && known_space_ids.contains(&sid);
    let last_delivered = normalize_opt_str(
        spaces_val
            .get("last_delivered_space_id")
            .and_then(Value::as_str),
    )
    .filter(|s| !s.eq_ignore_ascii_case("agents"))
    .filter(|sid| space_exists(sid));

    let tasks_val = client
        .call(
            "task",
            json!({ "action": "list" }),
            Some(BINDING_CALL_TIMEOUT),
        )
        .ok();
    let tasks = tasks_val
        .as_ref()
        .and_then(|v| v.get("tasks"))
        .and_then(Value::as_array);

    if let Some(sid) = current.or(last_delivered) {
        next.space_id = Some(sid.clone());
        if let Some(tasks) = tasks {
            let matched = tasks.iter().find(|t| {
                t.get("space_id").and_then(Value::as_str) == Some(sid.as_str())
                    || (explicit_task_id.is_some()
                        && t.get("task_id").and_then(Value::as_str) == explicit_task_id)
            });
            if let Some(task) = matched {
                next.task_id = normalize_opt_str(task.get("task_id").and_then(Value::as_str));
            } else if explicit_task_id.is_none() || prev.space_id.as_deref() != Some(sid.as_str()) {
                next.task_id = None;
            }
        } else if explicit_space.is_some() && explicit_task_id.is_none() {
            next.task_id = None;
        }
    } else {
        // Detached or released (`current == "agents"` and no `last_delivered_space_id`):
        // preserve space_id if it still exists; clear if destroyed.
        if let Some(ref sid) = next.space_id {
            if spaces_array.is_some() && !known_space_ids.contains(&sid.as_str()) {
                next.space_id = None;
            }
        }
        if let Some(tasks) = tasks {
            if let Some(ref tid) = next.task_id {
                if let Some(found) = tasks
                    .iter()
                    .find(|t| t.get("task_id").and_then(Value::as_str) == Some(tid.as_str()))
                {
                    if let Some(sid) =
                        normalize_opt_str(found.get("space_id").and_then(Value::as_str))
                    {
                        next.space_id = Some(sid);
                    }
                } else {
                    next.task_id = None;
                }
            }
        }
    }

    if &next != prev {
        let _ = write_binding_file(binding_path, &next);
    }
    still_attached
}

fn get_or_connect_client(
    orbit_socket: &Path,
    session_id: &str,
    binding_path: &Path,
    explicit_space: Option<&str>,
    explicit_task_id: Option<&str>,
    client_slot: &Mutex<Option<Arc<Client>>>,
) -> Result<(Arc<Client>, bool), Error> {
    let mut guard = client_slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.as_ref() {
        if existing.is_open() {
            return Ok((existing.clone(), false));
        }
        *guard = None;
    }
    let client = Arc::new(Client::connect(
        orbit_socket,
        &format!("orbit session {session_id}"),
        env!("CARGO_PKG_VERSION"),
    )?);
    if explicit_space.is_some() || explicit_task_id.is_some() {
        apply_explicit_binding(
            &client,
            session_id,
            binding_path,
            explicit_space,
            explicit_task_id,
        )?;
    } else {
        restore_persisted_binding(&client, session_id, binding_path);
    }
    *guard = Some(client.clone());
    Ok((client, true))
}

fn write_reply(writer: &mut Stream, value: &Value) -> io::Result<()> {
    let mut line = value.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()
}

/// Closes a running session daemon, or cleans up stale `.sock`/`.meta`/`.binding.json` files if dead.
pub fn close_session(orbit_socket: &Path, session_id: &str) -> Result<(), Error> {
    let sock_path = session_socket_path(orbit_socket, session_id);
    let meta_path = meta_path_for(&sock_path);
    let binding_path = binding_path_for(&sock_path);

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
            remove_binding_file(&binding_path);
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
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&log).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[derive(Default)]
    struct BindingMockState {
        current_space: Option<String>,
        last_delivered_space_id: Option<String>,
        existing_spaces: Vec<String>,
        tasks: Vec<(String, String)>, // (task_id, space_id)
        calls: Vec<(String, Value)>,
    }

    fn mock_orbit_with_bindings(
        listener: Listener,
        state: Arc<Mutex<BindingMockState>>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            while let Ok(stream) = listener.accept() {
                let Ok(mut writer) = stream.try_clone() else {
                    continue;
                };
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    let Ok(req) = Request::from_line(&line) else {
                        break;
                    };
                    let reply = {
                        let mut st = state.lock().unwrap();
                        if req.method != "hello" {
                            st.calls.push((req.method.clone(), req.params.clone()));
                        }
                        match req.method.as_str() {
                            "hello" => Reply::ok(req.id, json!({ "protocol": 1, "orbit": "test" })),
                            "echo" => Reply::ok(req.id, req.params),
                            "spaces" => {
                                let listed: Vec<Value> = st
                                    .existing_spaces
                                    .iter()
                                    .map(|id| json!({ "id": id, "name": format!("Space {id}") }))
                                    .collect();
                                let current =
                                    st.current_space.clone().unwrap_or_else(|| "agents".into());
                                let mut payload = json!({ "spaces": listed, "current": current });
                                if let Some(ref delivered) = st.last_delivered_space_id {
                                    payload["last_delivered_space_id"] =
                                        Value::String(delivered.clone());
                                }
                                Reply::ok(req.id, payload)
                            }
                            "switch_space" => {
                                let wanted = req
                                    .params
                                    .get("space")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                if wanted.eq_ignore_ascii_case("agents") {
                                    st.current_space = None;
                                    Reply::ok(req.id, json!({ "current": "agents" }))
                                } else if st.existing_spaces.iter().any(|s| s == &wanted) {
                                    st.current_space = Some(wanted.clone());
                                    Reply::ok(
                                        req.id,
                                        json!({
                                            "current": wanted,
                                            "space_id": wanted,
                                            "space": format!("Space {wanted}"),
                                        }),
                                    )
                                } else {
                                    Reply::error(
                                        req.id,
                                        Error::new(
                                            code::REFUSED,
                                            format!(
                                                "There is no space called {wanted:?}. `spaces` lists them."
                                            ),
                                        ),
                                    )
                                }
                            }
                            "task" => {
                                let action = req
                                    .params
                                    .get("action")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                match action {
                                    "list" => {
                                        let tasks: Vec<Value> = st
                                            .tasks
                                            .iter()
                                            .map(|(tid, sid)| {
                                                json!({
                                                    "task_id": tid,
                                                    "space_id": sid,
                                                    "state": "active",
                                                })
                                            })
                                            .collect();
                                        Reply::ok(req.id, json!({ "tasks": tasks }))
                                    }
                                    "claim" => {
                                        let tid = req
                                            .params
                                            .get("task_id")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .to_string();
                                        if let Some((_, sid)) =
                                            st.tasks.iter().find(|(t, _)| t == &tid).cloned()
                                        {
                                            st.current_space = Some(sid.clone());
                                            Reply::ok(
                                                req.id,
                                                json!({
                                                    "task_id": tid,
                                                    "space_id": sid,
                                                    "state": "active",
                                                }),
                                            )
                                        } else {
                                            Reply::error(
                                                req.id,
                                                Error::new(
                                                    code::FAILED,
                                                    format!("No persistent task {tid:?} found."),
                                                ),
                                            )
                                        }
                                    }
                                    other => Reply::error(
                                        req.id,
                                        Error::new(code::BAD_REQUEST, format!("bad task {other}")),
                                    ),
                                }
                            }
                            "open_mock" => {
                                let sid = req
                                    .params
                                    .get("space_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("100")
                                    .to_string();
                                if !st.existing_spaces.iter().any(|s| s == &sid) {
                                    st.existing_spaces.push(sid.clone());
                                }
                                st.current_space = Some(sid.clone());
                                if let Some(tid) = req.params.get("task_id").and_then(Value::as_str)
                                {
                                    st.tasks.retain(|(t, _)| t != tid);
                                    st.tasks.push((tid.to_string(), sid.clone()));
                                }
                                Reply::ok(req.id, json!({ "space_id": sid }))
                            }
                            "release_mock" => {
                                let keep = req
                                    .params
                                    .get("keep")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if !keep {
                                    st.last_delivered_space_id = None;
                                    if let Some(sid) = st.current_space.take() {
                                        st.existing_spaces.retain(|s| s != &sid);
                                        st.tasks.retain(|(_, s)| s != &sid);
                                    }
                                } else if let Some(sid) = st.current_space.take() {
                                    st.last_delivered_space_id = Some(sid);
                                }
                                Reply::ok(req.id, json!({ "ok": true }))
                            }
                            "stop_mock" => return,
                            other => Reply::error(
                                req.id,
                                Error::new(code::UNKNOWN_METHOD, format!("no {other}")),
                            ),
                        }
                    };
                    if writer
                        .write_all((reply.to_line() + "\n").as_bytes())
                        .is_err()
                    {
                        break;
                    }
                }
            }
        })
    }

    #[test]
    fn binding_file_is_0600_atomic_and_removed_when_empty() {
        let folder = Folder::new("sess-bind-perms");
        let sock = folder.0.join("orbit-js-0123456789abcdef.sock");
        let binding_path = binding_path_for(&sock);
        assert_eq!(
            binding_path,
            folder.0.join("orbit-js-0123456789abcdef.binding.json")
        );

        let b1 = SessionBinding {
            space_id: Some("1001".into()),
            task_id: Some("task-a".into()),
        };
        write_binding_file(&binding_path, &b1).unwrap();
        assert_eq!(read_binding_file(&binding_path), b1);
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&binding_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Empty binding deletes the sidecar.
        write_binding_file(&binding_path, &SessionBinding::default()).unwrap();
        assert!(!binding_path.exists());
    }

    #[test]
    fn binding_persists_across_idle_exit_reattaches_and_clears_on_close_or_reset() {
        let folder = Folder::new("sess-bind-life");
        let orbit_sock = folder.0.join("agent.sock");
        let state = Arc::new(Mutex::new(BindingMockState::default()));
        let orbit = mock_orbit_with_bindings(Listener::bind(&orbit_sock).unwrap(), state.clone());
        let session_id = "persist-s1";
        let sess_sock = session_socket_path(&orbit_sock, session_id);
        let binding_path = binding_path_for(&sess_sock);

        // Start host #1 with short idle timeout.
        let (sig1, ready1) = io::pipe().unwrap();
        let serve_sock = orbit_sock.clone();
        let host1 = std::thread::spawn(move || {
            serve_session_with_ready(&serve_sock, session_id, Duration::from_millis(250), ready1)
                .unwrap();
        });
        assert_eq!(
            read_startup_signal(sig1, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );

        // Open a space + task in host #1 -> post-run sync writes .binding.json.
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "await orbit.call('open_mock', { space_id: '777', task_id: 'tk-1' }); 'ok'"
                    .into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert_eq!(
            read_binding_file(&binding_path),
            SessionBinding {
                space_id: Some("777".into()),
                task_id: Some("tk-1".into()),
            }
        );

        // Wait for idle timeout exit -> .binding.json MUST survive.
        host1.join().unwrap();
        assert!(!sess_sock.exists());
        assert!(binding_path.exists(), "binding must survive idle exit");

        // Simulate Orbit losing current connection space before host #2 connects.
        state.lock().unwrap().current_space = None;
        state.lock().unwrap().calls.clear();

        // Start host #2 -> reconnecting re-claims task 'tk-1' and re-locks to space '777'.
        let (sig2, ready2) = io::pipe().unwrap();
        let serve_sock2 = orbit_sock.clone();
        let host2 = std::thread::spawn(move || {
            serve_session_with_ready(&serve_sock2, session_id, Duration::from_secs(30), ready2)
                .unwrap();
        });
        assert_eq!(
            read_startup_signal(sig2, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );

        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "return await orbit.call('echo', { ok: true });".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        {
            let st = state.lock().unwrap();
            assert_eq!(st.current_space.as_deref(), Some("777"));
            assert!(st
                .calls
                .iter()
                .any(|(m, p)| { m == "task" && p["action"] == "claim" && p["task_id"] == "tk-1" }));
        }

        // `reset: true` deletes .binding.json.
        state.lock().unwrap().current_space = None;
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "1 + 1".into(),
                session: Some(session_id.into()),
                reset: true,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert!(
            !binding_path.exists(),
            "binding must be cleared on reset: true"
        );

        // Explicit space override persists again, and `close_session` deletes .binding.json.
        state.lock().unwrap().existing_spaces.push("888".into());
        run_in_session_with_binding(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "42".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
            Some("888"),
            None,
        )
        .unwrap();
        assert_eq!(
            read_binding_file(&binding_path).space_id.as_deref(),
            Some("888")
        );

        close_session(&orbit_sock, session_id).unwrap();
        host2.join().unwrap();
        assert!(
            !binding_path.exists(),
            "binding must be deleted on close_session"
        );

        // Stop mock orbit cleanly.
        if let Ok(c) = Client::connect(&orbit_sock, "cleanup", "0") {
            let _ = c.call("stop_mock", json!({}), Some(Duration::from_secs(1)));
        }
        orbit.join().unwrap();
    }

    #[test]
    fn reconnect_clears_stale_binding_and_preserves_space_on_keep_release() {
        let folder = Folder::new("sess-bind-stale");
        let orbit_sock = folder.0.join("agent.sock");
        let state = Arc::new(Mutex::new(BindingMockState {
            current_space: None,
            last_delivered_space_id: None,
            existing_spaces: vec!["555".into()],
            tasks: Vec::new(),
            calls: Vec::new(),
        }));
        let orbit = mock_orbit_with_bindings(Listener::bind(&orbit_sock).unwrap(), state.clone());
        let session_id = "stale-s1";
        let binding_path = binding_path_for(&session_socket_path(&orbit_sock, session_id));

        // Seed stale task + live space; reconnect should drop stale task and fall back to space 555.
        write_binding_file(
            &binding_path,
            &SessionBinding {
                space_id: Some("555".into()),
                task_id: Some("gone-task".into()),
            },
        )
        .unwrap();

        let (sig, ready) = io::pipe().unwrap();
        let serve_sock = orbit_sock.clone();
        let host = std::thread::spawn(move || {
            serve_session_with_ready(&serve_sock, session_id, Duration::from_secs(30), ready)
                .unwrap();
        });
        assert_eq!(
            read_startup_signal(sig, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );

        // release({ keep: true }) sets current_space = None while keeping 555 in existing_spaces.
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "await orbit.call('release_mock', { keep: true }); 'kept'".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        let after_keep = read_binding_file(&binding_path);
        assert_eq!(after_keep.task_id, None, "stale task should be cleared");
        assert_eq!(
            after_keep.space_id.as_deref(),
            Some("555"),
            "kept space should remain bound"
        );

        // Re-claim 555 then release({ keep: false }) destroying 555 -> space_id should be cleared.
        state.lock().unwrap().current_space = Some("555".into());
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "await orbit.call('release_mock', { keep: false }); 'gone'".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert!(
            !binding_path.exists(),
            "destroyed space should clear binding"
        );

        close_session(&orbit_sock, session_id).unwrap();
        host.join().unwrap();
        if let Ok(c) = Client::connect(&orbit_sock, "cleanup", "0") {
            let _ = c.call("stop_mock", json!({}), Some(Duration::from_secs(1)));
        }
        orbit.join().unwrap();
    }

    #[test]
    fn single_run_open_and_release_keep_captures_last_delivered_space_id() {
        let folder = Folder::new("sess-bind-delivered");
        let orbit_sock = folder.0.join("agent.sock");
        let state = Arc::new(Mutex::new(BindingMockState::default()));
        let orbit = mock_orbit_with_bindings(Listener::bind(&orbit_sock).unwrap(), state.clone());
        let session_id = "delivered-s1";
        let binding_path = binding_path_for(&session_socket_path(&orbit_sock, session_id));

        let (sig, ready) = io::pipe().unwrap();
        let serve_sock = orbit_sock.clone();
        let host = std::thread::spawn(move || {
            serve_session_with_ready(&serve_sock, session_id, Duration::from_secs(30), ready)
                .unwrap();
        });
        assert_eq!(
            read_startup_signal(sig, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );

        // Single script does open + release({ keep: true }) with no prior .binding.json.
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "await orbit.call('open_mock', { space_id: '999', task_id: 'tk-del' }); await orbit.call('release_mock', { keep: true }); 'ok'".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert_eq!(
            read_binding_file(&binding_path),
            SessionBinding {
                space_id: Some("999".into()),
                task_id: Some("tk-del".into()),
            }
        );

        // If `last_delivered_space_id` points to a deleted space, it must not re-bind it.
        state.lock().unwrap().existing_spaces.clear();
        state.lock().unwrap().tasks.clear();
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "'check'".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert!(!binding_path.exists());

        close_session(&orbit_sock, session_id).unwrap();
        host.join().unwrap();
        if let Ok(c) = Client::connect(&orbit_sock, "cleanup", "0") {
            let _ = c.call("stop_mock", json!({}), Some(Duration::from_secs(1)));
        }
        orbit.join().unwrap();
    }

    #[test]
    fn active_connection_reattaches_after_keep_release_without_reconnecting() {
        let folder = Folder::new("sess-bind-active-reattach");
        let orbit_sock = folder.0.join("agent.sock");
        let state = Arc::new(Mutex::new(BindingMockState::default()));
        let orbit = mock_orbit_with_bindings(Listener::bind(&orbit_sock).unwrap(), state.clone());
        let session_id = "devin-win-test";
        let binding_path = binding_path_for(&session_socket_path(&orbit_sock, session_id));

        let (sig, ready) = io::pipe().unwrap();
        let serve_sock = orbit_sock.clone();
        let host = std::thread::spawn(move || {
            serve_session_with_ready(&serve_sock, session_id, Duration::from_secs(30), ready)
                .unwrap();
        });
        assert_eq!(
            read_startup_signal(sig, Instant::now() + Duration::from_secs(5)).unwrap(),
            READY
        );

        // Run 1: opens a space and calls release({ keep: true }) -> detaches while staying connected.
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "await orbit.call('open_mock', { space_id: '1797836257794' }); await orbit.call('release_mock', { keep: true }); 'r1'".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        assert_eq!(
            read_binding_file(&binding_path).space_id.as_deref(),
            Some("1797836257794")
        );

        // Run 2: same active daemon & socket connection; must auto-reattach via switch_space before script runs.
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "const sp = await orbit.call('spaces', {}); return sp.current;".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        let switches_after_r2: Vec<String> = state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(m, _)| m == "switch_space")
            .filter_map(|(_, p)| p.get("space").and_then(Value::as_str).map(String::from))
            .collect();
        assert_eq!(switches_after_r2, vec!["1797836257794".to_string()]);

        // Run 3: still attached after Run 2, so no redundant switch_space should be issued.
        run_in_session(
            &orbit_sock,
            session_id,
            ScriptRequest {
                code: "'r3'".into(),
                session: Some(session_id.into()),
                reset: false,
                timeout_ms: 5000,
                cancel: None,
            },
        )
        .unwrap();
        let switch_count_after_r3 = state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(m, _)| m == "switch_space")
            .count();
        assert_eq!(
            switch_count_after_r3, 1,
            "should not emit redundant switch_space while already attached"
        );

        close_session(&orbit_sock, session_id).unwrap();
        host.join().unwrap();
        if let Ok(c) = Client::connect(&orbit_sock, "cleanup", "0") {
            let _ = c.call("stop_mock", json!({}), Some(Duration::from_secs(1)));
        }
        orbit.join().unwrap();
    }
}
