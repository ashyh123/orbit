//! Pure download formatting, persistence schema, and notification types
//! shared across crates (zero GPUI, zero CEF).

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How many finished downloads are remembered.
pub const MAX_KEPT: usize = 200;
pub const MAX_URL: usize = 2048;
/// How long a finished download stays in the sidebar.
pub const NOTICE_TIME: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedDownload {
    #[serde(default)]
    pub url: String,
    pub path: String,
    #[serde(default)]
    pub received: u64,
    #[serde(default)]
    pub total: u64,
    pub state: String,
}

/// What the prompt on quitting says about the downloads it would stop.
pub fn quit_warning(running: usize) -> String {
    match running {
        1 => "1 download is still in progress. Quitting stops it.".to_string(),
        count => format!("{count} downloads are still in progress. Quitting stops them."),
    }
}

/// Sizes the way the Finder writes them.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    size /= 1000.;
    while size >= 1000. && unit + 1 < UNITS.len() {
        size /= 1000.;
        unit += 1;
    }
    if size < 10. {
        format!("{size:.1} {}", UNITS[unit])
    } else {
        format!("{size:.0} {}", UNITS[unit])
    }
}

/// A download finished, one way or the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Finished(String),
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_formatted_like_finder() {
        assert_eq!(format_bytes(0), "0 bytes");
        assert_eq!(format_bytes(999), "999 bytes");
        assert_eq!(format_bytes(1000), "1.0 KB");
        assert_eq!(format_bytes(12_300), "12 KB");
        assert_eq!(format_bytes(5_400_000), "5.4 MB");
        assert_eq!(format_bytes(2_000_000_000), "2.0 GB");
    }

    #[test]
    fn quit_warning_pluralizes() {
        assert_eq!(
            quit_warning(1),
            "1 download is still in progress. Quitting stops it."
        );
        assert_eq!(
            quit_warning(3),
            "3 downloads are still in progress. Quitting stops them."
        );
    }
}
