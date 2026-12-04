//! Local append-only JSONL audit log for agent tool calls.

use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use gpui::App;
use orbit_agent::protocol::{self, Error};
use serde_json::{json, Map, Value};

use super::Agents;

/// Rotate the active audit log when its size reaches 10 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_PARAMS_BYTES: usize = 2048;
const REDACTED: &str = "[redacted]";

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
}

/// Resolves the active audit log path from the current agent socket path.
pub(crate) fn log_path() -> Option<PathBuf> {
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

    let (agent, space_id) = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| (agent.name.clone(), agent.space_id))
        .unwrap_or((None, None));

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
    })
}

/// Redacts, serializes, and appends a prepared audit record using a cached file handle.
pub(crate) fn write_prepared(rec: PreparedAudit) {
    let (ts, ts_ms) = format_utc_rfc3339(SystemTime::now());
    let entry = json!({
        "ts": ts,
        "ts_ms": ts_ms,
        "conn": rec.connection,
        "agent": rec.agent,
        "tool": rec.tool,
        "space": rec.space,
        "ok": rec.ok,
        "error_code": rec.error_code,
        "ms": rec.ms,
        "params": redact_params(&rec.tool, &rec.params),
    });

    let Ok(line) = serde_json::to_string(&entry) else {
        return;
    };

    let _guard = AUDIT_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut writer = AUDIT_WRITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    if let Some(cached) = writer.as_mut() {
        if cached.path == rec.path
            && cached.bytes < DEFAULT_MAX_BYTES
            && writeln!(cached.file, "{line}").is_ok()
        {
            cached.bytes = cached.bytes.saturating_add(line.len() as u64 + 1);
            return;
        }
        *writer = None;
    }

    if let Some(parent) = rec.path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    if rotate_if_needed(&rec.path, DEFAULT_MAX_BYTES).is_err() {
        return;
    }

    let existed = rec.path.exists();
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);

    let Ok(mut file) = options.open(&rec.path) else {
        return;
    };
    #[cfg(unix)]
    if !existed {
        let _ = fs::set_permissions(&rec.path, fs::Permissions::from_mode(0o600));
    }

    if writeln!(file, "{line}").is_err() {
        return;
    }
    let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    *writer = Some(CachedAuditFile {
        path: rec.path,
        file,
        bytes,
    });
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
fn civil_from_days(days: i64) -> (i64, u32, u32) {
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
#[cfg(test)]
pub fn write_entry_to_path(path: &Path, entry: &Value, max_bytes: u64) -> std::io::Result<()> {
    let _guard = AUDIT_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    rotate_if_needed(path, max_bytes)?;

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
}
