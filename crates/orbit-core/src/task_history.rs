//! Persistent history of completed, delivered, stopped, and failed agent tasks.

use std::{io, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum number of task run records retained in the store (newest first).
pub const MAX_TASK_HISTORY: usize = 50;
/// Maximum number of step entries kept per task record.
pub const MAX_TASK_STEPS: usize = 8;
/// Maximum number of URL entries kept per task record.
pub const MAX_TASK_URLS: usize = 4;

const MAX_TITLE_CHARS: usize = 48;
const MAX_AGENT_NAME_CHARS: usize = 48;
const MAX_SUMMARY_CHARS: usize = 240;
const MAX_STEP_CHARS: usize = 120;
const MAX_URL_LABEL_CHARS: usize = 64;

/// Terminal status of an agent task run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRunStatus {
    Completed,
    Delivered,
    Stopped,
    Failed,
}

/// A link associated with an agent task run (`http://` or `https://` only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRunUrl {
    pub label: String,
    pub url: String,
}

/// A recorded summary of a single agent task run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRunRecord {
    pub id: String,
    pub title: String,
    pub agent_name: String,
    pub status: TaskRunStatus,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub duration_secs: u64,
    pub summary: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub urls: Vec<TaskRunUrl>,
    #[serde(default)]
    pub space_destroyed: bool,
}

/// Bounded newest-first store of [`TaskRunRecord`] entries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHistoryStore {
    #[serde(default)]
    pub entries: Vec<TaskRunRecord>,
}

impl TaskHistoryStore {
    /// Sanitizes and prepends a task run record, keeping at most [`MAX_TASK_HISTORY`] entries.
    pub fn push(&mut self, record: TaskRunRecord) {
        self.entries.insert(0, sanitize_record(record));
        self.entries.truncate(MAX_TASK_HISTORY);
    }

    /// Removes all recorded task runs.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns up to `limit` most recent task run records (newest first).
    pub fn recent(&self, limit: usize) -> &[TaskRunRecord] {
        &self.entries[..limit.min(self.entries.len())]
    }

    /// Loads task history from `path`, returning an empty store when missing or corrupt.
    pub fn read_from(path: &Path) -> Self {
        let map = crate::store::load_object(path).into_map();
        let entries = map
            .get("entries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| serde_json::from_value::<TaskRunRecord>(v.clone()).ok())
            .take(MAX_TASK_HISTORY)
            .collect();
        Self { entries }
    }

    /// Atomically writes `store` to `path` using [`crate::store`].
    pub fn write_to(path: &Path, store: &Self) -> io::Result<()> {
        let bytes = serde_json::to_vec(store)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        crate::store::write_atomic_checked(path, &bytes, true)
    }
}

/// Derives a concise task title from an explicit title, page title, or URL host.
pub fn derive_task_title(
    explicit: Option<&str>,
    page_title: Option<&str>,
    url: Option<&str>,
) -> Option<String> {
    if let Some(title) = explicit.map(collapse_whitespace).filter(|s| !s.is_empty()) {
        return Some(truncate_chars(&title, MAX_TITLE_CHARS));
    }

    if let Some(title) = page_title
        .map(collapse_whitespace)
        .filter(|s| !is_ignored_page_title(s))
    {
        return Some(truncate_chars(&title, MAX_TITLE_CHARS));
    }

    let raw_url = url.map(str::trim).filter(|s| !s.is_empty())?;
    if is_ignored_url(raw_url) {
        return None;
    }

    let host = crate::url::display_host(raw_url);
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    Some(truncate_chars(host, MAX_TITLE_CHARS))
}

/// Formats a task duration in seconds using compact notation.
pub fn format_duration(secs: u64, zh: bool) -> String {
    if secs < 60 {
        return if zh {
            format!("{secs} 秒")
        } else {
            format!("{secs}s")
        };
    }

    if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        return if rem == 0 {
            if zh {
                format!("{mins} 分钟")
            } else {
                format!("{mins}m")
            }
        } else if zh {
            format!("{mins} 分 {rem:02} 秒")
        } else {
            format!("{mins}m {rem:02}s")
        };
    }

    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    if mins == 0 {
        if zh {
            format!("{hours} 小时")
        } else {
            format!("{hours}h")
        }
    } else if zh {
        format!("{hours} 小时 {mins:02} 分")
    } else {
        format!("{hours}h {mins:02}m")
    }
}

/// Formats how long ago `finished_at_ms` occurred relative to `now_ms`.
pub fn format_relative_age(finished_at_ms: u64, now_ms: u64, zh: bool) -> String {
    let elapsed_secs = now_ms.saturating_sub(finished_at_ms) / 1000;
    if elapsed_secs < 60 {
        return if zh {
            "刚刚".to_string()
        } else {
            "Just now".to_string()
        };
    }
    if elapsed_secs < 3600 {
        let mins = elapsed_secs / 60;
        return if zh {
            format!("{mins} 分钟前")
        } else {
            format!("{mins}m ago")
        };
    }
    if elapsed_secs < 86_400 {
        let hours = elapsed_secs / 3600;
        return if zh {
            format!("{hours} 小时前")
        } else {
            format!("{hours}h ago")
        };
    }
    let days = elapsed_secs / 86_400;
    if zh {
        format!("{days} 天前")
    } else {
        format!("{days}d ago")
    }
}

fn sanitize_record(record: TaskRunRecord) -> TaskRunRecord {
    let title = truncate_chars(&collapse_whitespace(&record.title), MAX_TITLE_CHARS);
    let agent_name = truncate_chars(
        &collapse_whitespace(&record.agent_name),
        MAX_AGENT_NAME_CHARS,
    );
    let summary = truncate_chars(record.summary.trim(), MAX_SUMMARY_CHARS);
    let steps = record
        .steps
        .into_iter()
        .map(|s| collapse_whitespace(&s))
        .filter(|s| !s.is_empty())
        .take(MAX_TASK_STEPS)
        .map(|s| truncate_chars(&s, MAX_STEP_CHARS))
        .collect();
    let urls = record
        .urls
        .into_iter()
        .filter_map(|entry| {
            let url = entry.url.trim().to_string();
            if !is_http_url(&url) {
                return None;
            }
            let raw_label = collapse_whitespace(&entry.label);
            let label = if raw_label.is_empty() {
                crate::url::display_host(&url)
            } else {
                raw_label
            };
            Some(TaskRunUrl {
                label: truncate_chars(&label, MAX_URL_LABEL_CHARS),
                url,
            })
        })
        .take(MAX_TASK_URLS)
        .collect();

    TaskRunRecord {
        id: record.id.trim().to_string(),
        title,
        agent_name,
        status: record.status,
        started_at_ms: record.started_at_ms,
        finished_at_ms: record.finished_at_ms,
        duration_secs: record.duration_secs,
        summary,
        steps,
        urls,
        space_destroyed: record.space_destroyed,
    }
}

fn is_http_url(url: &str) -> bool {
    starts_with_ignore_ascii_case(url, "http://") || starts_with_ignore_ascii_case(url, "https://")
}

fn is_ignored_page_title(title: &str) -> bool {
    title.is_empty()
        || title == "新标签页"
        || title.eq_ignore_ascii_case("New Tab")
        || title.eq_ignore_ascii_case("Sedna")
        || title.eq_ignore_ascii_case("about:blank")
        || starts_with_ignore_ascii_case(title, "sedna://")
}

fn is_ignored_url(url: &str) -> bool {
    starts_with_ignore_ascii_case(url, "about:")
        || starts_with_ignore_ascii_case(url, "sedna://")
        || starts_with_ignore_ascii_case(url, "file://")
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("orbit-task-history-{}-{name}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn sample_record(id: &str) -> TaskRunRecord {
        TaskRunRecord {
            id: id.into(),
            title: "Compare docs".into(),
            agent_name: "Claude Code".into(),
            status: TaskRunStatus::Completed,
            started_at_ms: 1_000,
            finished_at_ms: 49_000,
            duration_secs: 48,
            summary: "Summarized the API changes.".into(),
            steps: vec!["Opened docs".into(), "Extracted notes".into()],
            urls: vec![TaskRunUrl {
                label: "Docs".into(),
                url: "https://example.com/docs".into(),
            }],
            space_destroyed: true,
        }
    }

    #[test]
    fn status_serializes_as_snake_case() {
        assert_eq!(
            serde_json::to_string(&TaskRunStatus::Completed).unwrap(),
            "\"completed\""
        );
        assert_eq!(
            serde_json::to_string(&TaskRunStatus::Delivered).unwrap(),
            "\"delivered\""
        );
        assert_eq!(
            serde_json::to_string(&TaskRunStatus::Stopped).unwrap(),
            "\"stopped\""
        );
        assert_eq!(
            serde_json::to_string(&TaskRunStatus::Failed).unwrap(),
            "\"failed\""
        );
    }

    #[test]
    fn push_sanitizes_fields_filters_urls_and_enforces_caps() {
        let mut store = TaskHistoryStore::default();
        let long_title = "测".repeat(60);
        let long_agent = "a".repeat(60);
        let long_summary = format!("  {}  ", "s".repeat(300));
        let steps = (0..12)
            .map(|i| {
                if i == 1 {
                    "   ".to_string()
                } else {
                    format!("  step   {i}  {}", "x".repeat(130))
                }
            })
            .collect();
        let urls = vec![
            TaskRunUrl {
                label: "bad".into(),
                url: "javascript:alert(1)".into(),
            },
            TaskRunUrl {
                label: "bad-file".into(),
                url: "file:///etc/passwd".into(),
            },
            TaskRunUrl {
                label: "bad-sedna".into(),
                url: "sedna://settings".into(),
            },
            TaskRunUrl {
                label: "  ".into(),
                url: "https://www.example.com/one".into(),
            },
            TaskRunUrl {
                label: "Two".into(),
                url: "http://two.example/".into(),
            },
            TaskRunUrl {
                label: "Three".into(),
                url: "HTTPS://three.example/".into(),
            },
            TaskRunUrl {
                label: "Four".into(),
                url: "https://four.example/".into(),
            },
            TaskRunUrl {
                label: "Five".into(),
                url: "https://five.example/".into(),
            },
        ];

        store.push(TaskRunRecord {
            id: "  r1  ".into(),
            title: format!("  {long_title}  "),
            agent_name: long_agent,
            status: TaskRunStatus::Delivered,
            started_at_ms: 0,
            finished_at_ms: 1000,
            duration_secs: 1,
            summary: long_summary,
            steps,
            urls,
            space_destroyed: false,
        });

        let entry = &store.entries[0];
        assert_eq!(entry.id, "r1");
        assert_eq!(entry.title.chars().count(), MAX_TITLE_CHARS);
        assert!(entry.title.ends_with('…'));
        assert_eq!(entry.agent_name.chars().count(), MAX_AGENT_NAME_CHARS);
        assert_eq!(entry.summary.chars().count(), MAX_SUMMARY_CHARS);
        assert_eq!(entry.steps.len(), MAX_TASK_STEPS);
        assert!(entry.steps.iter().all(|s| !s.is_empty()));
        assert!(entry
            .steps
            .iter()
            .all(|s| s.chars().count() <= MAX_STEP_CHARS));
        assert!(entry.steps[0].starts_with("step 0 "));
        assert!(entry.steps[1].starts_with("step 2 "));

        assert_eq!(entry.urls.len(), MAX_TASK_URLS);
        assert_eq!(entry.urls[0].label, "example.com");
        assert_eq!(entry.urls[0].url, "https://www.example.com/one");
        assert_eq!(entry.urls[1].url, "http://two.example/");
        assert_eq!(entry.urls[2].url, "HTTPS://three.example/");
        assert_eq!(entry.urls[3].url, "https://four.example/");
    }

    #[test]
    fn push_prepends_truncates_to_max_recent_and_clear() {
        let mut store = TaskHistoryStore::default();
        for i in 0..(MAX_TASK_HISTORY + 5) {
            store.push(sample_record(&format!("task-{i}")));
        }
        assert_eq!(store.entries.len(), MAX_TASK_HISTORY);
        assert_eq!(
            store.entries[0].id,
            format!("task-{}", MAX_TASK_HISTORY + 4)
        );
        assert_eq!(store.entries[MAX_TASK_HISTORY - 1].id, "task-5");
        assert_eq!(store.recent(2).len(), 2);
        assert_eq!(store.recent(999).len(), MAX_TASK_HISTORY);
        assert!(store.recent(0).is_empty());

        store.clear();
        assert!(store.entries.is_empty());
        assert!(store.recent(10).is_empty());
    }

    #[test]
    fn persistence_round_trips_and_recovers_from_missing_or_corrupt_files() {
        let dir = TempDir::new("persist");
        let path = dir.file("task-history.json");

        assert!(TaskHistoryStore::read_from(&path).entries.is_empty());

        let mut store = TaskHistoryStore::default();
        store.push(sample_record("first"));
        store.push(sample_record("second"));
        TaskHistoryStore::write_to(&path, &store).unwrap();

        let loaded = TaskHistoryStore::read_from(&path);
        assert_eq!(loaded, store);

        // Corrupt JSON recovers to empty store and leaves no panic.
        let corrupt = dir.file("corrupt.json");
        fs::write(&corrupt, b"{not json").unwrap();
        assert!(TaskHistoryStore::read_from(&corrupt).entries.is_empty());

        // Non-object JSON recovers to empty store.
        let array = dir.file("array.json");
        fs::write(&array, b"[1, 2, 3]").unwrap();
        assert!(TaskHistoryStore::read_from(&array).entries.is_empty());

        // Partially damaged entries list keeps valid records.
        let partial = dir.file("partial.json");
        let payload = serde_json::json!({
            "entries": [
                {"bad": true},
                sample_record("ok")
            ]
        });
        fs::write(&partial, payload.to_string()).unwrap();
        let recovered = TaskHistoryStore::read_from(&partial);
        assert_eq!(recovered.entries.len(), 1);
        assert_eq!(recovered.entries[0].id, "ok");
    }

    #[test]
    fn derive_task_title_prefers_explicit_then_clean_title_then_host() {
        assert_eq!(
            derive_task_title(
                Some("  Explicit   Title "),
                Some("Ignored Page"),
                Some("https://example.com")
            )
            .as_deref(),
            Some("Explicit Title")
        );

        assert_eq!(
            derive_task_title(
                None,
                Some("Rust Documentation"),
                Some("https://doc.rust-lang.org")
            )
            .as_deref(),
            Some("Rust Documentation")
        );

        for ignored in [
            "",
            "   ",
            "New Tab",
            "new tab",
            "新标签页",
            "Sedna",
            "about:blank",
            "sedna://newtab",
        ] {
            assert_eq!(
                derive_task_title(None, Some(ignored), Some("https://www.github.com/openai"))
                    .as_deref(),
                Some("github.com"),
                "ignored page title: {ignored:?}"
            );
        }

        for ignored_url in ["", "about:blank", "sedna://settings", "file:///tmp/a.html"] {
            assert_eq!(
                derive_task_title(None, Some("New Tab"), Some(ignored_url)),
                None
            );
        }

        let long_cjk = "测试标题".repeat(20);
        let derived = derive_task_title(Some(&long_cjk), None, None).unwrap();
        assert_eq!(derived.chars().count(), MAX_TITLE_CHARS);
        assert!(derived.ends_with('…'));
    }

    #[test]
    fn format_duration_formats_compactly_in_en_and_zh() {
        assert_eq!(format_duration(0, false), "0s");
        assert_eq!(format_duration(48, false), "48s");
        assert_eq!(format_duration(60, false), "1m");
        assert_eq!(format_duration(84, false), "1m 24s");
        assert_eq!(format_duration(3600, false), "1h");
        assert_eq!(format_duration(3900, false), "1h 05m");

        assert_eq!(format_duration(48, true), "48 秒");
        assert_eq!(format_duration(60, true), "1 分钟");
        assert_eq!(format_duration(84, true), "1 分 24 秒");
        assert_eq!(format_duration(3600, true), "1 小时");
        assert_eq!(format_duration(3900, true), "1 小时 05 分");
    }

    #[test]
    fn format_relative_age_handles_en_zh_and_future_timestamps() {
        let now = 10 * 86_400 * 1000;
        assert_eq!(format_relative_age(now + 5_000, now, false), "Just now");
        assert_eq!(format_relative_age(now - 30_000, now, false), "Just now");
        assert_eq!(
            format_relative_age(now - 12 * 60_000, now, false),
            "12m ago"
        );
        assert_eq!(
            format_relative_age(now - 2 * 3_600_000, now, false),
            "2h ago"
        );
        assert_eq!(
            format_relative_age(now - 3 * 86_400_000, now, false),
            "3d ago"
        );

        assert_eq!(format_relative_age(now - 30_000, now, true), "刚刚");
        assert_eq!(
            format_relative_age(now - 12 * 60_000, now, true),
            "12 分钟前"
        );
        assert_eq!(
            format_relative_age(now - 2 * 3_600_000, now, true),
            "2 小时前"
        );
        assert_eq!(
            format_relative_age(now - 3 * 86_400_000, now, true),
            "3 天前"
        );
    }
}
