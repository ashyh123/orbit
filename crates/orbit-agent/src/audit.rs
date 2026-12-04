//! Local JSONL audit log reader and filter for `orbit audit`.

use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};

/// Default number of trailing entries shown by `orbit audit`.
pub const DEFAULT_TAIL: usize = 50;

/// Parsed query options for reading the local audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditQuery {
    pub tail: usize,
    pub since_ms: Option<u64>,
    pub tool: Option<String>,
    pub path: Option<PathBuf>,
    pub json: bool,
}

impl Default for AuditQuery {
    fn default() -> Self {
        Self {
            tail: DEFAULT_TAIL,
            since_ms: None,
            tool: None,
            path: None,
            json: false,
        }
    }
}

/// Filtered audit log result ready for text or JSON output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub path: PathBuf,
    pub exists: bool,
    pub entries: Vec<Value>,
}

impl AuditReport {
    /// Formats the report as a JSON payload.
    pub fn to_json(&self) -> Value {
        json!({
            "path": self.path.display().to_string(),
            "count": self.entries.len(),
            "entries": self.entries,
        })
    }

    /// Formats the report as human-readable lines.
    pub fn format_text(&self) -> String {
        if !self.exists {
            return format!("No audit log found at {}.", self.path.display());
        }
        if self.entries.is_empty() {
            return format!("No matching audit entries in {}.", self.path.display());
        }

        self.entries
            .iter()
            .map(format_entry_line)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn format_entry_line(entry: &Value) -> String {
    let ts = entry.get("ts").and_then(Value::as_str).unwrap_or("-");
    let tool = entry.get("tool").and_then(Value::as_str).unwrap_or("-");
    let ok = entry.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = if ok {
        "ok".to_string()
    } else {
        let code = entry
            .get("error_code")
            .and_then(Value::as_str)
            .unwrap_or("error");
        format!("err:{code}")
    };
    let ms = entry.get("ms").and_then(Value::as_u64).unwrap_or(0);
    let agent = entry.get("agent").and_then(Value::as_str).unwrap_or("-");
    let space = entry.get("space").and_then(Value::as_str).unwrap_or("-");
    let params = entry
        .get("params")
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()))
        .unwrap_or_else(|| "{}".to_string());

    format!("{ts}  {tool}  {status}  {ms}ms  agent={agent}  space={space}  {params}")
}

/// Returns current epoch milliseconds.
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Parses `--since` as a relative duration (`30s`, `5m`, `2h`, `1d`), UTC RFC3339, or epoch ms.
pub fn parse_since(spec: &str, now_ms: u64) -> Result<u64, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("--since cannot be empty".to_string());
    }

    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed
            .parse::<u64>()
            .map_err(|_| format!("invalid epoch ms timestamp {spec:?}"));
    }

    if let Some((num_part, unit)) = split_duration(trimmed) {
        let amount = num_part
            .parse::<u64>()
            .map_err(|_| format!("invalid duration {spec:?}"))?;
        let unit_ms: u64 = match unit {
            's' | 'S' => 1_000,
            'm' | 'M' => 60_000,
            'h' | 'H' => 3_600_000,
            'd' | 'D' => 86_400_000,
            _ => unreachable!(),
        };
        return Ok(now_ms.saturating_sub(amount.saturating_mul(unit_ms)));
    }

    parse_rfc3339_utc_ms(trimmed).ok_or_else(|| {
        format!(
            "invalid --since {spec:?}; expected duration (30s, 5m, 2h, 1d), UTC RFC3339 (2026-12-03T11:30:00Z), or epoch ms"
        )
    })
}

fn split_duration(s: &str) -> Option<(&str, char)> {
    let mut chars = s.chars();
    let unit = chars.next_back()?;
    if !matches!(unit, 's' | 'S' | 'm' | 'M' | 'h' | 'H' | 'd' | 'D') {
        return None;
    }
    let num = chars.as_str();
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((num, unit))
}

/// Parses a UTC RFC3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.fff]Z`) into epoch milliseconds.
pub fn parse_rfc3339_utc_ms(s: &str) -> Option<u64> {
    let without_z = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date_part, time_part) = without_z
        .split_once('T')
        .or_else(|| without_z.split_once('t'))?;

    let mut date_fields = date_part.split('-');
    let year: i64 = date_fields.next()?.parse().ok()?;
    let month: u32 = date_fields.next()?.parse().ok()?;
    let day: u32 = date_fields.next()?.parse().ok()?;
    if date_fields.next().is_some() {
        return None;
    }
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }

    let (hms_part, frac_part) = match time_part.split_once('.') {
        Some((hms, frac)) => (hms, Some(frac)),
        None => (time_part, None),
    };

    let mut hms_fields = hms_part.split(':');
    let hour: u64 = hms_fields.next()?.parse().ok()?;
    let minute: u64 = hms_fields.next()?.parse().ok()?;
    let second: u64 = hms_fields.next()?.parse().ok()?;
    if hms_fields.next().is_some() || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let millis: u64 = if let Some(frac) = frac_part {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut digits = [0u8; 3];
        for (i, b) in frac.bytes().take(3).enumerate() {
            digits[i] = b - b'0';
        }
        u64::from(digits[0]) * 100 + u64::from(digits[1]) * 10 + u64::from(digits[2])
    } else {
        0
    };

    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    secs.checked_mul(1_000)?.checked_add(millis)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * m + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Reads and filters audit log entries from `path`.
pub fn read_entries(path: &Path, query: &AuditQuery) -> Result<AuditReport, String> {
    if !path.exists() {
        return Ok(AuditReport {
            path: path.to_path_buf(),
            exists: false,
            entries: Vec::new(),
        });
    }

    let file = File::open(path)
        .map_err(|err| format!("failed to open audit log {}: {err}", path.display()))?;
    let reader = BufReader::new(file);
    let mut entries = std::collections::VecDeque::with_capacity(query.tail);

    for line in reader.lines() {
        let line =
            line.map_err(|err| format!("failed to read audit log {}: {err}", path.display()))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(min_ms) = query.since_ms {
            let matches_since = entry
                .get("ts_ms")
                .and_then(Value::as_u64)
                .is_some_and(|ts| ts >= min_ms);
            if !matches_since {
                continue;
            }
        }

        if let Some(ref tool) = query.tool {
            let matches_tool = entry.get("tool").and_then(Value::as_str) == Some(tool.as_str());
            if !matches_tool {
                continue;
            }
        }

        if query.tail == 0 {
            continue;
        }
        if entries.len() == query.tail {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    Ok(AuditReport {
        path: path.to_path_buf(),
        exists: true,
        entries: entries.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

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
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn parse_since_supports_durations_rfc3339_and_epoch_ms() {
        let now = 1_700_000_000_000u64;
        assert_eq!(parse_since("30s", now).unwrap(), now - 30_000);
        assert_eq!(parse_since("5m", now).unwrap(), now - 300_000);
        assert_eq!(parse_since("2h", now).unwrap(), now - 7_200_000);
        assert_eq!(parse_since("1d", now).unwrap(), now - 86_400_000);
        assert_eq!(
            parse_since("1700000000123", now).unwrap(),
            1_700_000_000_123
        );
        assert_eq!(
            parse_since("2023-11-14T22:13:20.123Z", now).unwrap(),
            1_700_000_000_123
        );
        assert_eq!(
            parse_since("2024-02-29T12:34:56Z", now).unwrap(),
            1_709_210_096_000
        );
        assert!(parse_since("", now).is_err());
        assert!(parse_since("10x", now).is_err());
        assert!(parse_since("2023-02-29T00:00:00Z", now).is_err());
    }

    #[test]
    fn read_entries_filters_by_tool_since_and_tail_and_handles_missing_file() {
        let dir = TempDir::new("orbit-agent-audit");
        let log_path = dir.path.join("agent-audit.jsonl");

        let missing = read_entries(&log_path, &AuditQuery::default()).expect("missing ok");
        assert!(!missing.exists);
        assert!(missing.entries.is_empty());
        assert_eq!(missing.to_json()["count"], 0);

        let mut file = File::create(&log_path).expect("create log");
        for (ts_ms, tool, ok) in [
            (1_000u64, "open", true),
            (2_000, "navigate", true),
            (3_000, "click", false),
            (4_000, "navigate", true),
        ] {
            writeln!(
                file,
                "{}",
                json!({
                    "ts": "2026-12-03T11:30:00.000Z",
                    "ts_ms": ts_ms,
                    "conn": 1,
                    "agent": "claude",
                    "tool": tool,
                    "space": "Main",
                    "ok": ok,
                    "error_code": if ok { Value::Null } else { json!("failed") },
                    "ms": 12,
                    "params": {},
                })
            )
            .expect("write line");
        }

        let filtered = read_entries(
            &log_path,
            &AuditQuery {
                tail: 1,
                since_ms: Some(2_000),
                tool: Some("navigate".to_string()),
                path: None,
                json: false,
            },
        )
        .expect("read filtered");

        assert!(filtered.exists);
        assert_eq!(filtered.entries.len(), 1);
        assert_eq!(filtered.entries[0]["ts_ms"], 4_000);
    }
}
