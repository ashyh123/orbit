//! What goes over Orbit's agent socket.
//!
//! One JSON object per line, each way. The client sends requests,
//! `{"id": 1, "method": "open", "params": {"url": "…"}}`, and Orbit answers
//! each one, in whatever order they finish: `{"id": 1, "result": …}` or
//! `{"id": 1, "error": {"code": "refused", "message": "…"}}`.
//!
//! The first request on a connection is `hello`, saying who the client is and
//! which protocol it speaks. Everything after that is a tool of
//! [`crate::tools`], by name, with the tool's arguments as its params. One
//! connection is one agent: it gets its own window, and its window goes when
//! the connection does.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// The protocol both ends speak. A change that an older end would misread
/// takes a new number, and `hello` refuses a number it does not know.
pub const PROTOCOL: u64 = 1;

/// The socket, in Orbit's profile folder.
pub const SOCKET_NAME: &str = "agent.sock";

/// The local JSONL audit log file, stored beside `agent.sock`.
pub const AUDIT_LOG_NAME: &str = "agent-audit.jsonl";

/// The dedicated local-user CLI socket (`orbit import`), kept separate from
/// `agent.sock` so CLI imports work without enabling Experimental Agents and
/// are never exposed to external MCP agents.
pub const CLI_SOCKET_NAME: &str = "cli.sock";

/// What is added to the socket's name for the file beside it that is held
/// while a copy of Orbit serves the socket, so only one does.
pub const LOCK_SUFFIX: &str = ".lock";

/// Both the browser and CLI must use the same profile and sockets. A local
/// preview is opt-in at build time only and cannot affect signed releases.
pub const PROFILE_FOLDER: &str = if cfg!(target_os = "macos")
    && option_env!("ORBIT_LOCAL_PREVIEW").is_some()
    && option_env!("ORBIT_SIGNED_RELEASE").is_none()
{
    "Sedna Preview"
} else {
    "Sedna"
};

/// Puts the socket somewhere else, for tests and development. Both ends read
/// it; a signed release of Orbit ignores it, as it does every `ORBIT_DEV_`
/// variable.
pub const SOCKET_OVERRIDE: &str = "ORBIT_DEV_AGENT_SOCKET";

/// Override for `cli.sock` in tests and development.
pub const CLI_SOCKET_OVERRIDE: &str = "ORBIT_DEV_CLI_SOCKET";

/// The longest line either end takes. A full-page screenshot is the biggest
/// thing that travels, as base64.
pub const MAX_LINE: usize = 48 * 1024 * 1024;

/// The longest socket path the kernel takes: `sun_path` is 104 bytes on
/// macOS and 108 on Linux, including the closing NUL.
#[cfg(target_os = "macos")]
pub const MAX_SOCKET_PATH: usize = 103;
#[cfg(not(target_os = "macos"))]
pub const MAX_SOCKET_PATH: usize = 107;

/// The default agent socket for [`default_profile_dir`], ignoring
/// [`SOCKET_OVERRIDE`].
pub fn default_socket_path() -> Option<PathBuf> {
    Some(socket_for_profile(&default_profile_dir()?))
}

fn socket_path_from(
    override_path: Option<std::ffi::OsString>,
    profile_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(path) = override_path.filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    Some(socket_for_profile(&profile_dir?))
}

/// Where the socket is for the person running this: the override if set, or
/// the one for the default profile folder.
pub fn socket_path() -> Option<PathBuf> {
    socket_path_from(std::env::var_os(SOCKET_OVERRIDE), default_profile_dir())
}

/// The audit log path inside `dir`.
pub fn audit_log_for_profile(dir: &Path) -> PathBuf {
    dir.join(AUDIT_LOG_NAME)
}

/// Where the local audit log lives: beside [`socket_path`].
pub fn audit_log_path() -> Option<PathBuf> {
    socket_path()?.parent().map(audit_log_for_profile)
}

/// The profile folder under `home` on macOS.
pub fn profile_in(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join(PROFILE_FOLDER)
}

/// The profile folder on Linux: `$XDG_DATA_HOME/sedna` if non-empty, else
/// `$HOME/.local/share/sedna`.
pub fn profile_dir_linux(xdg_data_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_data_home.filter(|path| !path.as_os_str().is_empty()) {
        return Some(xdg.join("sedna"));
    }
    home.filter(|path| !path.as_os_str().is_empty())
        .map(|home| home.join(".local").join("share").join("sedna"))
}

/// The profile folder on Windows: `%LOCALAPPDATA%\Sedna` if non-empty, else
/// `%USERPROFILE%\AppData\Local\Sedna`.
pub fn profile_dir_windows(
    local_app_data: Option<&Path>,
    user_profile: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(local) = local_app_data.filter(|path| !path.as_os_str().is_empty()) {
        return Some(local.join(PROFILE_FOLDER));
    }
    user_profile
        .filter(|path| !path.as_os_str().is_empty())
        .map(|home| home.join("AppData").join("Local").join(PROFILE_FOLDER))
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The default profile folder for the current operating system.
pub fn default_profile_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        non_empty_env_path("HOME").map(|home| profile_in(&home))
    }
    #[cfg(target_os = "linux")]
    {
        let xdg = non_empty_env_path("XDG_DATA_HOME");
        let home = non_empty_env_path("HOME");
        profile_dir_linux(xdg.as_deref(), home.as_deref())
    }
    #[cfg(target_os = "windows")]
    {
        let local = non_empty_env_path("LOCALAPPDATA");
        let user_profile = non_empty_env_path("USERPROFILE");
        profile_dir_windows(local.as_deref(), user_profile.as_deref())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let xdg = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        profile_dir_linux(xdg.as_deref(), home.as_deref())
    }
}

/// Where the CLI socket is for the person running this.
pub fn cli_socket_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(CLI_SOCKET_OVERRIDE).filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    Some(cli_socket_for_profile(&default_profile_dir()?))
}

/// The CLI socket for `profile`, falling back to the user's short cache dir
/// when the profile path would exceed `sun_path`.
pub fn cli_socket_for_profile(profile: &Path) -> PathBuf {
    named_socket_for(profile, CLI_SOCKET_NAME, "orbit-cli", short_folder())
}

/// The socket of the Orbit whose profile folder is `profile`. Both ends
/// work it out with this, so they meet.
///
/// It is in the profile folder, where that leaves a path the kernel takes.
/// A home with a long name does not: the profile folder alone adds 43 bytes
/// to it. The socket is then in the person's own cache folder, which is
/// short whatever they are called, under a name made from the profile's
/// path, so each profile still has a socket of its own.
pub fn socket_for_profile(profile: &Path) -> PathBuf {
    socket_for(profile, short_folder())
}

fn socket_for(profile: &Path, short_folder: Option<PathBuf>) -> PathBuf {
    named_socket_for(profile, SOCKET_NAME, "orbit-agent", short_folder)
}

fn named_socket_for(
    profile: &Path,
    socket_name: &str,
    short_prefix: &str,
    short_folder: Option<PathBuf>,
) -> PathBuf {
    let own = profile.join(socket_name);
    if own.as_os_str().len() <= MAX_SOCKET_PATH {
        return own;
    }
    match short_folder {
        Some(folder) => folder.join(format!("{short_prefix}-{:016x}.sock", name_of(profile))),
        // Nowhere shorter: binding it says what is wrong.
        None => own,
    }
}

/// A number that stands for a path, the same in every build: FNV-1a.
fn name_of(path: &Path) -> u64 {
    fnv1a64(path.as_os_str().as_encoded_bytes())
}

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A folder of the person's own with a short path, for a socket that does
/// not fit in the profile folder.
///
/// On macOS, the account's cache folder, `/var/folders/…/C/`: nobody else
/// can read or write it, it is 49 bytes long for everyone, and unlike the
/// temporary folder beside it, macOS does not clear out of it what has not
/// been touched for three days. Asked of the system, not of `TMPDIR`, which
/// an agent's shell may have set to something else.
#[cfg(target_os = "macos")]
pub(crate) fn short_folder() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let mut buffer = vec![0u8; 1024];
    // SAFETY: confstr writes at most `buffer.len()` bytes into the buffer.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    // The length counts the closing NUL. Longer than the buffer is no path
    // a socket could use anyway.
    if length < 2 || length > buffer.len() {
        return None;
    }
    buffer.truncate(length - 1);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
}

/// Elsewhere on Unix, the folder for a session's own sockets, where there is one.
#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
pub(crate) fn short_folder() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
}

/// On Windows, Unix domain socket short-folder fallback is not used.
#[cfg(target_os = "windows")]
pub(crate) fn short_folder() -> Option<PathBuf> {
    None
}

/// Why a request failed, as the `code` of its error. A client may act on
/// the code; the message is for the agent to read.
pub mod code {
    /// The params don't fit the method.
    pub const BAD_REQUEST: &str = "bad_request";
    /// There is no such method.
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    /// Orbit won't: the person said no, a space is off limits, another agent
    /// has the window.
    pub const REFUSED: &str = "refused";
    /// Orbit tried and it didn't happen.
    pub const FAILED: &str = "failed";
    /// The person took the window over. Ask again after they hand it back.
    pub const PAUSED: &str = "paused";
    /// The person closed the window, or turned agents off.
    pub const STOPPED: &str = "stopped";
    /// A ref from a page that has changed since. Take a new snapshot.
    pub const STALE_REF: &str = "stale_ref";
    /// This Orbit doesn't do that yet.
    pub const NOT_YET: &str = "not_yet";
}

/// A request, as one end sends it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    pub params: Value,
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub code: String,
    pub message: String,
}

impl Error {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// An answer to request `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub id: u64,
    pub outcome: Result<Value, Error>,
}

impl Request {
    /// The request as a line, without its newline.
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads a request. An id that can't be read means no answer can be
    /// matched to it, so the error carries the id when there is one.
    pub fn from_line(line: &str) -> Result<Self, (Option<u64>, Error)> {
        let value: Value = serde_json::from_str(line)
            .map_err(|_| (None, Error::new(code::BAD_REQUEST, "That isn't JSON.")))?;
        let Some(object) = value.as_object() else {
            return Err((
                None,
                Error::new(code::BAD_REQUEST, "A request must be a JSON object."),
            ));
        };
        let id = object.get("id").and_then(Value::as_u64);
        let Some(id) = id else {
            return Err((
                None,
                Error::new(code::BAD_REQUEST, "A request needs a whole-number id."),
            ));
        };
        let method = object
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                (
                    Some(id),
                    Error::new(code::BAD_REQUEST, "A request needs a method."),
                )
            })?;
        let params = match object.get("params") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(params @ Value::Object(_)) => params.clone(),
            Some(_) => {
                return Err((
                    Some(id),
                    Error::new(code::BAD_REQUEST, "A request's params must be an object."),
                ))
            }
        };
        Ok(Self {
            id,
            method: method.to_string(),
            params,
        })
    }
}

impl Reply {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            outcome: Ok(result),
        }
    }

    pub fn error(id: u64, error: Error) -> Self {
        Self {
            id,
            outcome: Err(error),
        }
    }

    /// The reply as a line, without its newline. A reply to a request whose
    /// id couldn't be read has `"id": null`.
    pub fn to_line(&self) -> String {
        Self::line(Some(self.id), &self.outcome)
    }

    /// An error for a request that had no readable id.
    pub fn line_without_id(error: &Error) -> String {
        Self::line(None, &Err(error.clone()))
    }

    fn line(id: Option<u64>, outcome: &Result<Value, Error>) -> String {
        match outcome {
            Ok(result) => json!({ "id": id, "result": result }),
            Err(error) => json!({
                "id": id,
                "error": { "code": error.code, "message": error.message },
            }),
        }
        .to_string()
    }

    /// Reads a reply. `None` for a line that isn't one, or one with no id,
    /// which no request is waiting for.
    pub fn from_line(line: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(line).ok()?;
        let id = value.get("id")?.as_u64()?;
        let outcome = match value.get("error") {
            Some(error) => Err(Error {
                code: error
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or(code::FAILED)
                    .to_string(),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Orbit gave no reason.")
                    .to_string(),
            }),
            None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
        };
        Some(Self { id, outcome })
    }
}

/// The params of `hello`, the first request on a connection.
pub fn hello_params(client_name: &str, client_version: &str) -> Value {
    json!({
        "protocol": PROTOCOL,
        "client": { "name": client_name, "version": client_version },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_goes_there_and_back() {
        let request = Request {
            id: 4,
            method: "open".into(),
            params: json!({ "url": "https://example.com" }),
        };
        assert_eq!(Request::from_line(&request.to_line()), Ok(request));
    }

    #[test]
    fn a_request_without_params_has_empty_ones() {
        let request = Request::from_line(r#"{"id": 1, "method": "tabs"}"#).unwrap();
        assert_eq!(request.params, json!({}));
    }

    #[test]
    fn a_bad_request_says_which_one_when_it_can() {
        let (id, error) = Request::from_line(r#"{"id": 9, "params": {}}"#).unwrap_err();
        assert_eq!(id, Some(9));
        assert_eq!(error.code, code::BAD_REQUEST);
        let (id, _) = Request::from_line(r#"{"method": "tabs"}"#).unwrap_err();
        assert_eq!(id, None);
        let (id, _) = Request::from_line("not json").unwrap_err();
        assert_eq!(id, None);
        let (id, _) = Request::from_line(r#"{"id": 2, "method": "x", "params": [1]}"#).unwrap_err();
        assert_eq!(id, Some(2));
    }

    #[test]
    fn replies_go_there_and_back() {
        let ok = Reply::ok(3, json!({ "tab": "w1-t2" }));
        assert_eq!(Reply::from_line(&ok.to_line()), Some(ok));
        let refused = Reply::error(5, Error::new(code::REFUSED, "Personal is off limits."));
        assert_eq!(Reply::from_line(&refused.to_line()), Some(refused));
    }

    #[test]
    fn a_reply_without_an_id_is_nobodys() {
        let line = Reply::line_without_id(&Error::new(code::BAD_REQUEST, "no"));
        assert_eq!(Reply::from_line(&line), None);
        assert!(line.contains(r#""id":null"#));
    }

    #[test]
    fn the_socket_is_in_the_profile_folder() {
        let short = Some(PathBuf::from("/var/folders/ab/cdef/C"));
        assert_eq!(
            socket_for(&profile_in(Path::new("/Users/someone")), short.clone()),
            PathBuf::from("/Users/someone/Library/Application Support/Sedna/agent.sock")
        );
        assert_eq!(
            named_socket_for(
                &profile_in(Path::new("/Users/someone")),
                CLI_SOCKET_NAME,
                "orbit-cli",
                short
            ),
            PathBuf::from("/Users/someone/Library/Application Support/Sedna/cli.sock")
        );
    }

    #[test]
    fn a_profile_too_deep_for_a_socket_has_it_somewhere_short() {
        let home = PathBuf::from(format!("/Users/{}", "n".repeat(60)));
        let profile = profile_in(&home);
        assert!(profile.join(SOCKET_NAME).as_os_str().len() > MAX_SOCKET_PATH);
        let short = PathBuf::from("/var/folders/ab/cdefghijklmnopqrstuvwxyz0123456789/C");
        let socket = socket_for(&profile, Some(short.clone()));
        assert_eq!(socket.parent(), Some(short.as_path()));
        assert!(socket.as_os_str().len() <= MAX_SOCKET_PATH);
        // The same every time, so both ends meet, and another profile's is
        // another socket.
        assert_eq!(socket, socket_for(&profile, Some(short.clone())));
        let other = profile_in(&PathBuf::from(format!("/Users/{}", "m".repeat(60))));
        assert_ne!(socket, socket_for(&other, Some(short)));
    }

    #[test]
    fn with_nowhere_shorter_the_socket_stays_where_binding_can_say_so() {
        let profile = profile_in(&PathBuf::from(format!("/Users/{}", "n".repeat(60))));
        assert_eq!(socket_for(&profile, None), profile.join(SOCKET_NAME));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_account_has_a_short_folder_of_its_own() {
        let folder = short_folder().unwrap();
        assert!(folder.is_dir());
        crate::socket::check_private_folder(&folder).unwrap();
        // Room for the socket's name, and for the lock beside it.
        assert!(
            folder.as_os_str().len() + "/orbit-agent-0123456789abcdef.sock.lock".len()
                <= MAX_SOCKET_PATH
        );
    }

    #[test]
    fn profile_dir_resolvers_cover_macos_linux_and_windows() {
        assert_eq!(
            profile_in(Path::new("/Users/someone")),
            PathBuf::from("/Users/someone/Library/Application Support/Sedna")
        );

        assert_eq!(
            profile_dir_linux(
                Some(Path::new("/custom/xdg")),
                Some(Path::new("/home/someone")),
            ),
            Some(PathBuf::from("/custom/xdg/sedna"))
        );
        assert_eq!(
            profile_dir_linux(Some(Path::new("")), Some(Path::new("/home/someone"))),
            Some(PathBuf::from("/home/someone/.local/share/sedna"))
        );
        assert_eq!(
            profile_dir_linux(None, Some(Path::new("/home/someone"))),
            Some(PathBuf::from("/home/someone/.local/share/sedna"))
        );
        assert_eq!(profile_dir_linux(None, None), None);

        let local_app_data = Path::new(r"C:\Users\someone\AppData\Local");
        assert_eq!(
            profile_dir_windows(Some(local_app_data), Some(Path::new(r"C:\Users\someone"))),
            Some(local_app_data.join("Sedna"))
        );
        let user_profile = Path::new(r"C:\Users\someone");
        assert_eq!(
            profile_dir_windows(Some(Path::new("")), Some(user_profile)),
            Some(user_profile.join("AppData").join("Local").join("Sedna"))
        );
        assert_eq!(
            profile_dir_windows(None, Some(user_profile)),
            Some(user_profile.join("AppData").join("Local").join("Sedna"))
        );
        assert_eq!(profile_dir_windows(None, None), None);
    }

    #[test]
    fn non_object_and_idless_requests_serialize_error_with_null_id() {
        for raw in ["[]", "42", "null", r#"{"method":"tabs"}"#] {
            let (id, error) = Request::from_line(raw).unwrap_err();
            assert_eq!(id, None, "input={raw}");
            assert_eq!(error.code, code::BAD_REQUEST, "input={raw}");
            let line = Reply::line_without_id(&error);
            let parsed: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(parsed["id"], Value::Null);
            assert_eq!(parsed["error"]["code"], code::BAD_REQUEST);
        }
    }

    #[test]
    fn socket_path_from_honors_non_empty_override_and_falls_back_to_profile() {
        let profile = PathBuf::from("/tmp/sedna-profile");
        let expected = socket_for_profile(&profile);
        assert_eq!(
            socket_path_from(
                Some(std::ffi::OsString::from("/tmp/dev-override.sock")),
                Some(profile.clone()),
            ),
            Some(PathBuf::from("/tmp/dev-override.sock"))
        );
        assert_eq!(
            socket_path_from(Some(std::ffi::OsString::from("")), Some(profile.clone())),
            Some(expected.clone())
        );
        assert_eq!(socket_path_from(None, Some(profile)), Some(expected));
        assert_eq!(socket_path_from(None, None), None);
    }
}
