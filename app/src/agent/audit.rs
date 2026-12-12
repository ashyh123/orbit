//! Local append-only JSONL audit log for agent tool calls.

use std::{
    collections::VecDeque,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use gpui::App;
use orbit_agent::protocol::{self, Error};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{lock_mutex, Agents};

/// Rotate the active audit log when its size reaches 10 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_PARAMS_BYTES: usize = 2048;
const REDACTED: &str = "[redacted]";
const RECENT_ACTIVITY_CAP: usize = 200;
const TARGET_SUMMARY_MAX_CHARS: usize = 64;
const TAIL_WARM_MAX_BYTES: u64 = 32 * 1024;
const TAIL_WARM_MAX_LINES: usize = 30;

const SENSITIVE_KEY_PARTS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "cookie",
    "authorization",
    "api_key",
    "apikey",
    "credential",
    "prompt_text",
    "auth",
];

static AUDIT_WRITE_LOCK: Mutex<()> = Mutex::new(());
static AUDIT_WRITER: Mutex<Option<CachedAuditFile>> = Mutex::new(None);
static RECENT_ACTIVITY: Mutex<VecDeque<ActivityEntry>> = Mutex::new(VecDeque::new());
static ACTIVITY_SEQ: AtomicU64 = AtomicU64::new(0);
static WARMED_FROM_DISK: AtomicBool = AtomicBool::new(false);

/// One recent agent tool call stored in the in-memory activity ring buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityEntry {
    pub seq: u64,
    pub ts_ms: u64,
    pub conn: u64,
    pub agent: String,
    pub tool: String,
    pub space: Option<String>,
    pub target: Option<String>,
    pub ok: bool,
    pub error_code: Option<String>,
    pub ms: u64,
    pub(crate) peer_pid: Option<u32>,
    pub(crate) peer_exe_path: Option<String>,
}

struct CachedAuditFile {
    path: PathBuf,
    file: fs::File,
    bytes: u64,
}

/// Audit metadata captured on the GPUI main thread for off-thread redaction and disk I/O.
pub(crate) struct PreparedAudit {
    path: PathBuf,
    connection: u64,
    agent: Option<String>,
    tool: String,
    space: Option<String>,
    ok: bool,
    error_code: Option<String>,
    ms: u64,
    params: Value,
    pub(crate) peer_pid: Option<u32>,
    pub(crate) peer_exe_path: Option<String>,
}

/// Resolves the active audit log path from the current agent socket path.
///
/// Always `None` in unit tests: there the socket path resolves to the real user
/// profile, so tests that dispatch tool calls (such as the fast router's) would
/// append to the user's audit log and push into the global recent-activity ring.
pub(crate) fn log_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    super::socket_path()?
        .parent()
        .map(protocol::audit_log_for_profile)
}

/// Captures the main-thread state needed to write an audit entry off the main thread.
pub(crate) fn prepare(
    connection: u64,
    tool: &str,
    params: &Value,
    outcome: &Result<Value, Error>,
    elapsed: Duration,
    cx: &App,
) -> Option<PreparedAudit> {
    let path = log_path()?;

    let (agent, space_id, peer_pid, peer_exe_path) = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| {
            (
                agent.name.clone(),
                agent.space_id,
                agent.peer_pid,
                agent.peer_exe_path.clone(),
            )
        })
        .unwrap_or((None, None, None, None));

    let space = space_id.map(|id| {
        crate::browser::space_names(cx)
            .into_iter()
            .find(|(sid, _)| *sid == id)
            .map(|(_, label)| label)
            .unwrap_or_else(|| format!("space:{id}"))
    });

    Some(PreparedAudit {
        path,
        connection,
        agent,
        tool: tool.to_string(),
        space,
        ok: outcome.is_ok(),
        error_code: outcome.as_ref().err().map(|err| err.code.to_string()),
        ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        params: params.clone(),
        peer_pid,
        peer_exe_path,
    })
}

/// Extracts a compact, safe target summary from already-redacted tool params.
pub fn summarize_target(_tool: &str, redacted_params: &Value) -> Option<String> {
    let obj = redacted_params.as_object()?;
    if let Some(url) = obj.get("url").and_then(Value::as_str).map(str::trim) {
        if !url.is_empty() {
            let summary = if let Some((_, rest)) = url.split_once("://") {
                let without_query = rest.split(['?', '#']).next().unwrap_or(rest);
                without_query.trim_end_matches('/')
            } else {
                url.split(['?', '#']).next().unwrap_or(url)
            };
            if !summary.is_empty() {
                return Some(truncate_chars(summary, TARGET_SUMMARY_MAX_CHARS));
            }
        }
    }

    for key in ["ref", "locator", "selector", "action", "task_id"] {
        if let Some(val) = obj.get(key) {
            let raw = match val {
                Value::String(s) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            if let Some(text) = raw {
                return Some(truncate_chars(&text, TARGET_SUMMARY_MAX_CHARS));
            }
        }
    }

    None
}

/// Returns the monotonic sequence number of the latest recorded activity change.
pub fn activity_seq() -> u64 {
    ACTIVITY_SEQ.load(Ordering::Relaxed)
}

/// Clears the in-memory recent activity ring buffer and bumps the sequence counter.
pub fn clear_recent_activity() {
    WARMED_FROM_DISK.store(true, Ordering::Relaxed);
    {
        lock_mutex(&RECENT_ACTIVITY).clear();
    }
    ACTIVITY_SEQ.fetch_add(1, Ordering::Relaxed);
}

/// Returns up to `limit` most recent activity entries (newest first), optionally filtered by space label.
pub fn recent_activity(limit: usize, space_filter: Option<&str>) -> Vec<ActivityEntry> {
    maybe_warm_from_disk();
    if limit == 0 {
        return Vec::new();
    }
    let ring = lock_mutex(&RECENT_ACTIVITY);
    ring.iter()
        .rev()
        .filter(|entry| space_filter.is_none_or(|space| entry.space.as_deref() == Some(space)))
        .take(limit)
        .cloned()
        .collect()
}

/// Returns the most recent activity entry for `space`, if any.
pub fn latest_for_space(space: &str) -> Option<ActivityEntry> {
    maybe_warm_from_disk();
    let ring = lock_mutex(&RECENT_ACTIVITY);
    ring.iter()
        .rev()
        .find(|entry| entry.space.as_deref() == Some(space))
        .cloned()
}

fn push_activity_entry(ring: &mut VecDeque<ActivityEntry>, entry: ActivityEntry) {
    if ring.len() >= RECENT_ACTIVITY_CAP {
        ring.pop_front();
    }
    ring.push_back(entry);
}

fn maybe_warm_from_disk() {
    if WARMED_FROM_DISK
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    {
        if !lock_mutex(&RECENT_ACTIVITY).is_empty() {
            return;
        }
    }
    let Some(path) = log_path() else {
        return;
    };
    let entries = parse_tail_entries_from_path(&path, TAIL_WARM_MAX_BYTES, TAIL_WARM_MAX_LINES);
    if entries.is_empty() {
        return;
    }
    let mut ring = lock_mutex(&RECENT_ACTIVITY);
    if ring.is_empty() {
        for mut entry in entries {
            entry.seq = ACTIVITY_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            push_activity_entry(&mut ring, entry);
        }
    }
}

fn parse_tail_entries_from_path(
    path: &Path,
    max_bytes: u64,
    max_lines: usize,
) -> Vec<ActivityEntry> {
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 || max_bytes == 0 || max_lines == 0 {
        return Vec::new();
    }
    let start = len.saturating_sub(max_bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        if let Some(pos) = text.find('\n') {
            text.drain(..=pos);
        } else {
            return Vec::new();
        }
    }
    let mut selected: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .take(max_lines)
        .collect();
    selected.reverse();

    #[derive(Deserialize)]
    struct AuditLine {
        tool: String,
        ts_ms: Option<u64>,
        conn: Option<u64>,
        agent: Option<String>,
        space: Option<String>,
        ok: Option<bool>,
        error_code: Option<String>,
        ms: Option<u64>,
        params: Option<Value>,
        peer_pid: Option<u32>,
        peer_exe_path: Option<String>,
    }

    selected
        .into_iter()
        .filter_map(|line| {
            let rec: AuditLine = serde_json::from_str(line).ok()?;
            let target = rec
                .params
                .as_ref()
                .and_then(|params| summarize_target(&rec.tool, params));
            Some(ActivityEntry {
                seq: 0,
                ts_ms: rec.ts_ms.unwrap_or(0),
                conn: rec.conn.unwrap_or(0),
                agent: rec.agent.unwrap_or_default(),
                tool: rec.tool,
                space: rec.space,
                target,
                ok: rec.ok.unwrap_or(true),
                error_code: rec.error_code,
                ms: rec.ms.unwrap_or(0),
                peer_pid: rec.peer_pid,
                peer_exe_path: rec.peer_exe_path,
            })
        })
        .collect()
}

/// Redacts, records in the in-memory activity ring buffer, and appends a JSONL entry to `path`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_entry(
    path: Option<PathBuf>,
    connection: u64,
    agent: Option<String>,
    tool: String,
    space: Option<String>,
    ok: bool,
    error_code: Option<String>,
    ms: u64,
    params: &Value,
) {
    record_entry_with_peer(
        path, connection, agent, tool, space, ok, error_code, ms, params, None, None,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_entry_with_peer(
    path: Option<PathBuf>,
    connection: u64,
    agent: Option<String>,
    tool: String,
    space: Option<String>,
    ok: bool,
    error_code: Option<String>,
    ms: u64,
    params: &Value,
    peer_pid: Option<u32>,
    peer_exe_path: Option<String>,
) {
    let (ts, ts_ms) = format_utc_rfc3339(SystemTime::now());
    let redacted = redact_params(&tool, params);
    let target = summarize_target(&tool, &redacted);
    let seq = ACTIVITY_SEQ.fetch_add(1, Ordering::Relaxed) + 1;

    {
        let mut ring = lock_mutex(&RECENT_ACTIVITY);
        push_activity_entry(
            &mut ring,
            ActivityEntry {
                seq,
                ts_ms,
                conn: connection,
                agent: agent.clone().unwrap_or_default(),
                tool: tool.clone(),
                space: space.clone(),
                target,
                ok,
                error_code: error_code.clone(),
                ms,
                peer_pid,
                peer_exe_path: peer_exe_path.clone(),
            },
        );
    }

    let Some(path) = path else {
        return;
    };

    #[derive(Serialize)]
    struct AuditRecord<'a> {
        ts: &'a str,
        ts_ms: u64,
        conn: u64,
        agent: Option<String>,
        tool: String,
        space: Option<String>,
        ok: bool,
        error_code: Option<String>,
        ms: u64,
        params: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_pid: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_exe_path: Option<String>,
    }

    let Ok(line) = serde_json::to_string(&AuditRecord {
        ts: &ts,
        ts_ms,
        conn: connection,
        agent,
        tool,
        space,
        ok,
        error_code,
        ms,
        params: redacted,
        peer_pid,
        peer_exe_path,
    }) else {
        return;
    };

    append_jsonl_line(path, &line);
}

fn append_jsonl_line(path: PathBuf, line: &str) {
    let _guard = lock_mutex(&AUDIT_WRITE_LOCK);
    let mut writer = lock_mutex(&AUDIT_WRITER);

    if let Some(cached) = writer.as_mut() {
        if cached.path == path
            && cached.bytes < DEFAULT_MAX_BYTES
            && writeln!(cached.file, "{line}").is_ok()
        {
            cached.bytes = cached.bytes.saturating_add(line.len() as u64 + 1);
            return;
        }
        *writer = None;
    }

    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    if rotate_if_needed(&path, DEFAULT_MAX_BYTES).is_err() {
        return;
    }

    #[cfg(unix)]
    let existed = path.exists();
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);

    let Ok(mut file) = options.open(&path) else {
        return;
    };
    #[cfg(unix)]
    if !existed {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }

    if writeln!(file, "{line}").is_err() {
        return;
    }
    let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    *writer = Some(CachedAuditFile { path, file, bytes });
}

/// Redacts, serializes, and appends a prepared audit record using a cached file handle.
pub(crate) fn write_prepared(rec: PreparedAudit) {
    record_entry_with_peer(
        Some(rec.path),
        rec.connection,
        rec.agent,
        rec.tool,
        rec.space,
        rec.ok,
        rec.error_code,
        rec.ms,
        &rec.params,
        rec.peer_pid,
        rec.peer_exe_path,
    );
}

/// Formats `time` as UTC RFC3339 with millisecond precision and returns `(iso, epoch_ms)`.
pub fn format_utc_rfc3339(time: SystemTime) -> (String, u64) {
    let dur = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let ts_ms = secs.saturating_mul(1000).saturating_add(u64::from(millis));

    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let (year, month, day) = civil_from_days(days);
    let iso =
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z");
    (iso, ts_ms)
}

/// Converts days since 1970-01-01 to proleptic Gregorian `(year, month, day)`.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// Redacts sensitive keys and truncates oversized values in tool parameters.
pub fn redact_params(tool: &str, params: &Value) -> Value {
    let redact_cookie_values = tool == "cookies"
        && matches!(
            params.get("action").and_then(Value::as_str),
            None | Some("set" | "import_state")
        );
    let redacted = redact_value(params, None, redact_cookie_values);
    cap_serialized_params(redacted, MAX_PARAMS_BYTES)
}

fn is_sensitive_key(key: &str, redact_cookie_values: bool) -> bool {
    let lower = key.to_ascii_lowercase();
    if redact_cookie_values && lower == "value" {
        return true;
    }
    SENSITIVE_KEY_PARTS.iter().any(|part| lower.contains(part))
}

fn string_limit_for_key(key: Option<&str>) -> usize {
    match key.map(str::to_ascii_lowercase).as_deref() {
        Some("text" | "paste") => 64,
        Some("expression" | "code") => 200,
        _ => 256,
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    let mut iter = text.chars();
    let prefix: String = iter.by_ref().take(limit).collect();
    if iter.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn redact_value(value: &Value, key: Option<&str>, redact_cookie_values: bool) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if redact_cookie_values
                    && k.eq_ignore_ascii_case("cookies")
                    && (v.is_array() || v.is_object())
                {
                    out.insert(k.clone(), redact_value(v, Some(k), redact_cookie_values));
                } else if is_sensitive_key(k, redact_cookie_values) {
                    out.insert(k.clone(), Value::String(REDACTED.to_string()));
                } else {
                    out.insert(k.clone(), redact_value(v, Some(k), redact_cookie_values));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_value(item, key, redact_cookie_values))
                .collect(),
        ),
        Value::String(s) => Value::String(truncate_chars(s, string_limit_for_key(key))),
        other => other.clone(),
    }
}

fn cap_serialized_params(value: Value, max_bytes: usize) -> Value {
    if serde_json::to_string(&value)
        .map(|s| s.len())
        .unwrap_or(usize::MAX)
        <= max_bytes
    {
        return value;
    }

    if let Value::Object(mut map) = value {
        map.insert("_truncated".to_string(), Value::Bool(true));
        while serde_json::to_string(&map)
            .map(|s| s.len())
            .unwrap_or(usize::MAX)
            > max_bytes
        {
            let largest_key = map
                .iter()
                .filter(|(k, _)| k.as_str() != "_truncated")
                .max_by_key(|(_, v)| serde_json::to_string(v).map(|s| s.len()).unwrap_or(0))
                .map(|(k, _)| k.clone());
            let Some(key) = largest_key else {
                break;
            };
            map.remove(&key);
        }
        Value::Object(map)
    } else {
        json!({ "_truncated": true })
    }
}

fn rotated_path(path: &Path, index: u8) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

fn rotate_if_needed(path: &Path, max_bytes: u64) -> std::io::Result<()> {
    let Ok(meta) = fs::metadata(path) else {
        return Ok(());
    };
    if meta.len() < max_bytes {
        return Ok(());
    }

    let p1 = rotated_path(path, 1);
    let p2 = rotated_path(path, 2);
    if p1.exists() {
        let _ = fs::rename(&p1, &p2);
    }
    if path.exists() {
        fs::rename(path, &p1)?;
    }
    Ok(())
}

/// Appends one JSONL audit entry to `path`, rotating at `max_bytes` and enforcing `0o600`.
#[cfg(all(test, unix))]
pub fn write_entry_to_path(path: &Path, entry: &Value, max_bytes: u64) -> std::io::Result<()> {
    let _guard = lock_mutex(&AUDIT_WRITE_LOCK);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    rotate_if_needed(path, max_bytes)?;

    #[cfg(unix)]
    let existed = path.exists();
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);

    let mut file = options.open(path)?;
    #[cfg(unix)]
    if !existed {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }

    let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
    writeln!(file, "{line}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Serializes tests that touch the process-global `RECENT_ACTIVITY` ring.
    ///
    /// `record_entry*` always pushes into the ring, and libtest runs tests on
    /// parallel threads. Any test that records an entry or reads or clears the
    /// ring must hold this guard, or it can see another test's entries.
    fn recent_activity_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static RECENT_ACTIVITY_TESTS: Mutex<()> = Mutex::new(());
        lock_mutex(&RECENT_ACTIVITY_TESTS)
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path =
                std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn rfc3339_formatting_matches_known_utc_instants() {
        let (epoch_iso, epoch_ms) = format_utc_rfc3339(UNIX_EPOCH);
        assert_eq!(epoch_iso, "1970-01-01T00:00:00.000Z");
        assert_eq!(epoch_ms, 0);

        let t1 = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let (iso1, ms1) = format_utc_rfc3339(t1);
        assert_eq!(iso1, "2023-11-14T22:13:20.123Z");
        assert_eq!(ms1, 1_700_000_000_123);

        // Leap day: 2024-02-29T12:34:56.789Z = 1709210096.789s
        let t2 = UNIX_EPOCH + Duration::from_millis(1_709_210_096_789);
        let (iso2, _) = format_utc_rfc3339(t2);
        assert_eq!(iso2, "2024-02-29T12:34:56.789Z");
    }

    #[test]
    fn redact_params_redacts_sensitive_keys_and_cookie_values() {
        let input = json!({
            "password": "p1",
            "user_passwd": "p2",
            "client_secret": "s1",
            "access_token": "t1",
            "cookie": "c1",
            "Authorization": "Bearer abc",
            "api_key": "k1",
            "apikey": "k2",
            "credential": "cr",
            "prompt_text": "pt",
            "auth_header": "ah",
            "url": "https://example.com"
        });
        let out = redact_params("navigate", &input);
        for key in [
            "password",
            "user_passwd",
            "client_secret",
            "access_token",
            "cookie",
            "Authorization",
            "api_key",
            "apikey",
            "credential",
            "prompt_text",
            "auth_header",
        ] {
            assert_eq!(out[key], REDACTED, "key {key} should be redacted");
        }
        assert_eq!(out["url"], "https://example.com");

        let cookie_set = json!({
            "action": "set",
            "cookies": [
                { "name": "sid", "value": "secret-session", "domain": "example.com" }
            ]
        });
        let redacted_cookies = redact_params("cookies", &cookie_set);
        assert_eq!(redacted_cookies["cookies"][0]["name"], "sid");
        assert_eq!(redacted_cookies["cookies"][0]["value"], REDACTED);
        assert_eq!(redacted_cookies["cookies"][0]["domain"], "example.com");

        let import_state = json!({
            "action": "import_state",
            "state": { "cookies": [{ "name": "a", "value": "v" }] }
        });
        let redacted_import = redact_params("cookies", &import_state);
        assert_eq!(redacted_import["state"]["cookies"][0]["value"], REDACTED);
    }

    #[test]
    fn redact_params_truncates_strings_and_caps_total_bytes() {
        let long_text = "a".repeat(80);
        let long_expr = "b".repeat(220);
        let long_other = "c".repeat(300);
        let out = redact_params(
            "evaluate",
            &json!({
                "text": long_text,
                "expression": long_expr,
                "url": long_other,
            }),
        );
        assert_eq!(out["text"].as_str().unwrap().chars().count(), 65);
        assert!(out["text"].as_str().unwrap().ends_with('…'));
        assert_eq!(out["expression"].as_str().unwrap().chars().count(), 201);
        assert!(out["expression"].as_str().unwrap().ends_with('…'));
        assert_eq!(out["url"].as_str().unwrap().chars().count(), 257);
        assert!(out["url"].as_str().unwrap().ends_with('…'));

        let mut big = Map::new();
        for i in 0..30 {
            big.insert(format!("field_{i}"), Value::String("x".repeat(200)));
        }
        let capped = redact_params("custom", &Value::Object(big));
        let serialized = serde_json::to_string(&capped).expect("serialize capped");
        assert!(
            serialized.len() <= MAX_PARAMS_BYTES,
            "serialized len {} exceeded {}",
            serialized.len(),
            MAX_PARAMS_BYTES
        );
        assert_eq!(capped["_truncated"], true);
    }

    #[cfg(unix)]
    #[test]
    fn write_entry_enforces_0600_perms_and_rotates() {
        let dir = TempDir::new("orbit-audit-test");
        let log_path = dir.path.join("agent-audit.jsonl");

        let entry1 = json!({ "tool": "open", "seq": 1, "pad": "x".repeat(60) });
        let entry2 = json!({ "tool": "navigate", "seq": 2, "pad": "y".repeat(60) });
        let entry3 = json!({ "tool": "snapshot", "seq": 3, "pad": "z".repeat(60) });

        write_entry_to_path(&log_path, &entry1, 80).expect("write 1");
        let mode = fs::metadata(&log_path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        write_entry_to_path(&log_path, &entry2, 80).expect("write 2");
        write_entry_to_path(&log_path, &entry3, 80).expect("write 3");

        let p1 = rotated_path(&log_path, 1);
        let p2 = rotated_path(&log_path, 2);
        assert!(log_path.exists(), "active log should exist");
        assert!(p1.exists(), ".1 rotated log should exist");
        assert!(p2.exists(), ".2 rotated log should exist");

        let active = fs::read_to_string(&log_path).expect("read active");
        let r1 = fs::read_to_string(&p1).expect("read .1");
        let r2 = fs::read_to_string(&p2).expect("read .2");
        assert!(active.contains("\"seq\":3"));
        assert!(r1.contains("\"seq\":2"));
        assert!(r2.contains("\"seq\":1"));
    }

    #[test]
    fn summarize_target_extracts_url_host_path_and_handles_redacted_params() {
        let redacted_nav = redact_params(
            "navigate",
            &json!({
                "url": "https://example.com/docs/intro?token=secret#top",
                "password": "hunter2"
            }),
        );
        assert_eq!(
            summarize_target("navigate", &redacted_nav).as_deref(),
            Some("example.com/docs/intro")
        );

        let redacted_click = redact_params("click", &json!({ "ref": "e14", "secret": "s" }));
        assert_eq!(
            summarize_target("click", &redacted_click).as_deref(),
            Some("e14")
        );

        let redacted_secret_only = redact_params("fill", &json!({ "password": "secret" }));
        assert_eq!(summarize_target("fill", &redacted_secret_only), None);

        let long_locator = "x".repeat(80);
        let redacted_long = redact_params("click", &json!({ "locator": long_locator }));
        let summary = summarize_target("click", &redacted_long).expect("truncated summary");
        assert_eq!(summary.chars().count(), TARGET_SUMMARY_MAX_CHARS + 1);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn ring_buffer_caps_at_200_entries() {
        let mut ring = VecDeque::new();
        for i in 1..=250u64 {
            push_activity_entry(
                &mut ring,
                ActivityEntry {
                    seq: i,
                    ts_ms: i * 10,
                    conn: 1,
                    agent: "a".to_string(),
                    tool: "click".to_string(),
                    space: Some("Work".to_string()),
                    target: Some(format!("e{i}")),
                    ok: true,
                    error_code: None,
                    ms: 2,
                    peer_pid: None,
                    peer_exe_path: None,
                },
            );
        }
        assert_eq!(ring.len(), RECENT_ACTIVITY_CAP);
        assert_eq!(ring.front().map(|e| e.seq), Some(51));
        assert_eq!(ring.back().map(|e| e.seq), Some(250));
    }

    #[test]
    fn recent_activity_filters_by_space_and_clears() {
        let _guard = recent_activity_test_guard();
        clear_recent_activity();

        let seq_before = activity_seq();
        record_entry(
            None,
            1,
            Some("bot".to_string()),
            "navigate".to_string(),
            Some("SpaceA".to_string()),
            true,
            None,
            12,
            &json!({ "url": "https://a.test/home" }),
        );
        record_entry(
            None,
            2,
            Some("bot".to_string()),
            "click".to_string(),
            Some("SpaceB".to_string()),
            false,
            Some("NOT_FOUND".to_string()),
            4,
            &json!({ "ref": "e9" }),
        );
        assert!(activity_seq() >= seq_before + 2);

        let a_only = recent_activity(10, Some("SpaceA"));
        assert_eq!(a_only.len(), 1);
        assert_eq!(a_only[0].tool, "navigate");
        assert_eq!(a_only[0].target.as_deref(), Some("a.test/home"));

        let latest_b = latest_for_space("SpaceB").expect("latest SpaceB");
        assert_eq!(latest_b.tool, "click");
        assert!(!latest_b.ok);
        assert_eq!(latest_b.error_code.as_deref(), Some("NOT_FOUND"));

        clear_recent_activity();
        assert!(recent_activity(10, None).is_empty());
    }

    #[test]
    fn lazy_tail_parse_reads_last_32k_and_up_to_30_lines() {
        let dir = TempDir::new("orbit-audit-tail-test");
        let log_path = dir.path.join("agent-audit.jsonl");

        let mut content = String::new();
        for i in 1..=50u64 {
            let line = serde_json::to_string(&json!({
                "ts": "2026-01-01T00:00:00.000Z",
                "ts_ms": 1_000 + i,
                "conn": 7,
                "agent": "runner",
                "tool": "click",
                "space": "Task",
                "ok": i % 2 == 0,
                "error_code": if i % 2 == 0 { Value::Null } else { Value::String("ERR".into()) },
                "ms": i,
                "params": { "ref": format!("e{i}"), "pad": "p".repeat(1200) }
            }))
            .unwrap();
            content.push_str(&line);
            content.push('\n');
        }
        fs::write(&log_path, content).unwrap();

        let parsed =
            parse_tail_entries_from_path(&log_path, TAIL_WARM_MAX_BYTES, TAIL_WARM_MAX_LINES);
        assert!(!parsed.is_empty());
        assert!(parsed.len() <= TAIL_WARM_MAX_LINES);
        assert_eq!(parsed.last().and_then(|e| e.target.as_deref()), Some("e50"));
        assert_eq!(parsed.last().map(|e| e.ms), Some(50));
    }

    #[test]
    fn peer_identity_fields_serialize_into_jsonl_cleanly() {
        let dir = TempDir::new("orbit-audit-peer-test");
        let log_path = dir.path.join("agent-audit.jsonl");
        let _guard = recent_activity_test_guard();

        record_entry_with_peer(
            Some(log_path.clone()),
            42,
            Some("claude".to_string()),
            "navigate".to_string(),
            Some("Work".to_string()),
            true,
            None,
            15,
            &json!({ "url": "https://example.com" }),
            Some(12345),
            Some("/usr/local/bin/orbit".to_string()),
        );
        record_entry_with_peer(
            Some(log_path.clone()),
            43,
            Some("anon".to_string()),
            "tabs".to_string(),
            None,
            true,
            None,
            3,
            &json!({}),
            None,
            None,
        );
        // Flush cached writer before reading from disk.
        *lock_mutex(&AUDIT_WRITER) = None;

        let contents = fs::read_to_string(&log_path).expect("read audit log");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2);

        let first: Value = serde_json::from_str(lines[0]).expect("parse first line");
        assert_eq!(first["peer_pid"], 12345);
        assert_eq!(first["peer_exe_path"], "/usr/local/bin/orbit");

        let second: Value = serde_json::from_str(lines[1]).expect("parse second line");
        assert!(second.get("peer_pid").is_none());
        assert!(second.get("peer_exe_path").is_none());

        let parsed = parse_tail_entries_from_path(&log_path, 64 * 1024, 10);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].peer_pid, Some(12345));
        assert_eq!(
            parsed[0].peer_exe_path.as_deref(),
            Some("/usr/local/bin/orbit")
        );
        assert_eq!(parsed[1].peer_pid, None);
        assert_eq!(parsed[1].peer_exe_path, None);
    }
}
