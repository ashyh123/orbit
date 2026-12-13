//! New Tab Page preferences, theme palette, and shortcut resolution.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use gpui::{App, AppContext as _, Context, Entity, Global};
use serde::{Deserialize, Serialize};

use crate::{
    prefs::{profile_dir, write_atomic},
    url::display_host,
};

const PREFS_FILE: &str = "ntp_prefs.json";

const STARTER_SITES: &[(&str, &str)] = &[
    ("GitHub", "https://github.com"),
    ("Docs.rs", "https://docs.rs"),
    ("YouTube", "https://www.youtube.com"),
    ("Gmail", "https://mail.google.com"),
];

const BADGE_PALETTE: &[u32] = &[
    0x3b82f6ff, // Blue
    0x6366f1ff, // Indigo
    0x8b5cf6ff, // Violet
    0xec4899ff, // Pink
    0xef4444ff, // Red
    0xf97316ff, // Orange
    0xeab308ff, // Amber
    0x22c55eff, // Green
    0x14b8a6ff, // Teal
    0x06b6d4ff, // Cyan
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NtpShortcut {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NtpTheme {
    #[default]
    Charcoal,
    Oled,
    Indigo,
    Forest,
    Rose,
}

impl NtpTheme {
    pub const ALL: &[Self] = &[
        Self::Charcoal,
        Self::Oled,
        Self::Indigo,
        Self::Forest,
        Self::Rose,
    ];

    /// `(canvas_bg, card_bg)` for `(self, dark)`.
    fn surfaces(self, dark: bool) -> (u32, u32) {
        match (self, dark) {
            (Self::Charcoal, true) => (0x1a1a1dff, 0x252529ff),
            (Self::Charcoal, false) => (0xf4f4f6ff, 0xffffffff),
            (Self::Oled, true) => (0x000000ff, 0x121214ff),
            (Self::Oled, false) => (0xffffffff, 0xf5f5f7ff),
            (Self::Indigo, true) => (0x151828ff, 0x1f243aff),
            (Self::Indigo, false) => (0xeeeffaff, 0xffffffff),
            (Self::Forest, true) => (0x131d19ff, 0x1c2a24ff),
            (Self::Forest, false) => (0xecf5f0ff, 0xffffffff),
            (Self::Rose, true) => (0x22151bff, 0x2e1e26ff),
            (Self::Rose, false) => (0xfbf0f4ff, 0xffffffff),
        }
    }

    pub fn canvas_bg(self, dark: bool) -> u32 {
        self.surfaces(dark).0
    }

    pub fn card_bg(self, dark: bool) -> u32 {
        self.surfaces(dark).1
    }

    pub fn swatch_bg(self) -> u32 {
        match self {
            Self::Charcoal => 0x2a2a2eff,
            Self::Oled => 0x09090bff,
            Self::Indigo => 0x3b4278ff,
            Self::Forest => 0x264e3eff,
            Self::Rose => 0x6b324bff,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NtpLogo {
    #[default]
    Google,
    Sedna,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NtpPrefs {
    pub theme: NtpTheme,
    pub logo: NtpLogo,
    pub show_shortcuts: bool,
    pub show_resume: bool,
    pub show_bookmarks: bool,
    pub custom_shortcuts: Vec<NtpShortcut>,
    pub hidden_hosts: Vec<String>,
}

impl Default for NtpPrefs {
    fn default() -> Self {
        Self {
            theme: NtpTheme::Charcoal,
            logo: NtpLogo::Google,
            show_shortcuts: true,
            show_resume: true,
            show_bookmarks: true,
            custom_shortcuts: Vec::new(),
            hidden_hosts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopSite {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedShortcut {
    pub name: String,
    pub url: String,
    pub host: String,
    pub custom_index: Option<usize>,
    pub badge_color: u32,
}

struct NtpPrefsStoreHandle(Entity<NtpPrefsStore>);

impl Global for NtpPrefsStoreHandle {}

/// Shared NTP preferences owned by the app so updates in one window
/// propagate immediately to every other open window without overwriting.
pub struct NtpPrefsStore {
    prefs: NtpPrefs,
    path: Option<PathBuf>,
}

impl NtpPrefsStore {
    /// The store, made from the profile's file by the first window that asks.
    /// Made here and not at launch: a window opened ahead of the engine
    /// (`open_ahead` in main.rs) asks before the rest of the app is set up.
    pub fn get_or_init(cx: &mut App) -> Entity<Self> {
        if let Some(handle) = cx.try_global::<NtpPrefsStoreHandle>() {
            return handle.0.clone();
        }
        let path = profile_dir().map(|dir| dir.join(PREFS_FILE));
        let prefs = path.as_deref().map(load_ntp_prefs_from).unwrap_or_default();
        let store = cx.new(|_| Self { prefs, path });
        cx.set_global(NtpPrefsStoreHandle(store.clone()));
        store
    }

    /// The store, once a window has made it with [`Self::get_or_init`].
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<NtpPrefsStoreHandle>().0.clone()
    }

    pub fn prefs(&self) -> &NtpPrefs {
        &self.prefs
    }

    pub fn update(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut NtpPrefs)) {
        if let Some(path) = self.path.as_deref() {
            self.prefs = update_ntp_prefs_at(path, f);
        } else {
            f(&mut self.prefs);
        }
        cx.notify();
    }
}

/// Reads the latest prefs from `path`, applies a field mutation, and writes
/// the merged result back atomically.
pub fn update_ntp_prefs_at(path: &Path, f: impl FnOnce(&mut NtpPrefs)) -> NtpPrefs {
    let mut prefs = load_ntp_prefs_from(path);
    f(&mut prefs);
    save_ntp_prefs_to(path, &prefs);
    prefs
}

fn load_ntp_prefs_from(path: &Path) -> NtpPrefs {
    let Ok(bytes) = std::fs::read(path) else {
        return NtpPrefs::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_ntp_prefs_to(path: &Path, prefs: &NtpPrefs) {
    if let Some(dir) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            log::warn!("failed to create ntp prefs dir {}: {error}", dir.display());
            return;
        }
    }
    let Ok(bytes) = serde_json::to_vec_pretty(prefs) else {
        return;
    };
    if let Err(error) = write_atomic(path, &bytes) {
        log::warn!("failed to save ntp prefs {}: {error}", path.display());
    }
}

pub fn normalize_shortcut_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let normalized = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains("://") {
        return None;
    } else {
        format!("https://{trimmed}")
    };
    if display_host(&normalized).is_empty() {
        return None;
    }
    Some(normalized)
}

pub fn badge_color_for_host(host: &str) -> u32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in host.to_ascii_lowercase().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    BADGE_PALETTE[(hash as usize) % BADGE_PALETTE.len()]
}

fn push_shortcut(
    out: &mut Vec<ResolvedShortcut>,
    seen_hosts: &mut HashSet<String>,
    name: &str,
    raw_url: &str,
    custom_index: Option<usize>,
    hidden_hosts: Option<&HashSet<String>>,
) {
    let Some(url) = normalize_shortcut_url(raw_url) else {
        return;
    };
    let host = display_host(&url);
    let host_key = host.to_ascii_lowercase();
    if host_key.is_empty() {
        return;
    }
    if hidden_hosts.is_some_and(|hidden| hidden.contains(&host_key)) {
        return;
    }
    if !seen_hosts.insert(host_key) {
        return;
    }
    let label = name.trim();
    let display_name = if label.is_empty() {
        host.clone()
    } else {
        label.to_string()
    };
    let badge_color = badge_color_for_host(&host);
    out.push(ResolvedShortcut {
        name: display_name,
        url,
        host,
        custom_index,
        badge_color,
    });
}

pub fn resolve_shortcuts(
    prefs: &NtpPrefs,
    top_sites: &[TopSite],
    max_slots: usize,
) -> Vec<ResolvedShortcut> {
    if max_slots == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(max_slots.min(16));
    let mut seen_hosts = HashSet::new();

    for (idx, shortcut) in prefs.custom_shortcuts.iter().enumerate() {
        if out.len() >= max_slots {
            break;
        }
        push_shortcut(
            &mut out,
            &mut seen_hosts,
            &shortcut.name,
            &shortcut.url,
            Some(idx),
            None,
        );
    }

    let hidden_hosts: HashSet<String> = prefs
        .hidden_hosts
        .iter()
        .map(|h| display_host(h.trim()).to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();

    for site in top_sites {
        if out.len() >= max_slots {
            break;
        }
        push_shortcut(
            &mut out,
            &mut seen_hosts,
            &site.name,
            &site.url,
            None,
            Some(&hidden_hosts),
        );
    }

    if out.is_empty() {
        for &(name, url) in STARTER_SITES {
            if out.len() >= max_slots {
                break;
            }
            push_shortcut(
                &mut out,
                &mut seen_hosts,
                name,
                url,
                None,
                Some(&hidden_hosts),
            );
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntp_prefs_defaults_and_roundtrip() {
        let dir = std::env::temp_dir().join(format!("orbit-ntp-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(PREFS_FILE);

        let prefs = NtpPrefs {
            theme: NtpTheme::Indigo,
            logo: NtpLogo::Sedna,
            show_shortcuts: true,
            show_resume: false,
            show_bookmarks: true,
            custom_shortcuts: vec![NtpShortcut {
                name: "Rust".to_string(),
                url: "https://www.rust-lang.org".to_string(),
            }],
            hidden_hosts: vec!["youtube.com".to_string()],
        };
        save_ntp_prefs_to(&path, &prefs);
        let loaded = load_ntp_prefs_from(&path);
        assert_eq!(loaded, prefs);

        let missing = load_ntp_prefs_from(&dir.join("missing.json"));
        assert_eq!(missing, NtpPrefs::default());
        assert!(missing.show_shortcuts);
        assert!(missing.show_resume);
        assert!(missing.show_bookmarks);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_shortcut_url_validates_and_prepends_https() {
        assert_eq!(normalize_shortcut_url(""), None);
        assert_eq!(normalize_shortcut_url("   "), None);
        assert_eq!(normalize_shortcut_url("has space.com"), None);
        assert_eq!(normalize_shortcut_url("ftp://example.com"), None);
        assert_eq!(normalize_shortcut_url("https://"), None);
        assert_eq!(
            normalize_shortcut_url("  github.com/rust-lang  "),
            Some("https://github.com/rust-lang".to_string())
        );
        assert_eq!(
            normalize_shortcut_url("http://localhost:3000/app"),
            Some("http://localhost:3000/app".to_string())
        );
        assert_eq!(
            normalize_shortcut_url("https://docs.rs"),
            Some("https://docs.rs".to_string())
        );
    }

    #[test]
    fn resolve_shortcuts_deduplicates_and_filters_hidden_hosts() {
        let prefs = NtpPrefs {
            custom_shortcuts: vec![
                NtpShortcut {
                    name: "My GitHub".to_string(),
                    url: "github.com".to_string(),
                },
                NtpShortcut {
                    name: "Dup GitHub".to_string(),
                    url: "https://www.github.com/trending".to_string(),
                },
                NtpShortcut {
                    name: "Bad".to_string(),
                    url: "not valid".to_string(),
                },
            ],
            hidden_hosts: vec!["news.ycombinator.com".to_string()],
            ..NtpPrefs::default()
        };
        let top_sites = vec![
            TopSite {
                name: "GitHub".to_string(),
                url: "https://github.com/".to_string(),
            },
            TopSite {
                name: "Hacker News".to_string(),
                url: "https://news.ycombinator.com/".to_string(),
            },
            TopSite {
                name: "Docs.rs".to_string(),
                url: "https://docs.rs/".to_string(),
            },
        ];

        let resolved = resolve_shortcuts(&prefs, &top_sites, 8);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].name, "My GitHub");
        assert_eq!(resolved[0].custom_index, Some(0));
        assert_eq!(resolved[0].host, "github.com");
        assert_eq!(resolved[1].name, "Docs.rs");
        assert_eq!(resolved[1].custom_index, None);
        assert_eq!(resolved[1].host, "docs.rs");
    }

    #[test]
    fn resolve_shortcuts_preserves_top_site_name_and_url() {
        let top_sites = vec![
            TopSite {
                name: "Docs".to_string(),
                url: "https://manual.test/guide".to_string(),
            },
            TopSite {
                name: "A title".to_string(),
                url: "https://second.test/path?q=1".to_string(),
            },
            TopSite {
                name: String::new(),
                url: "https://empty-title.test/home".to_string(),
            },
        ];

        let resolved = resolve_shortcuts(&NtpPrefs::default(), &top_sites, 8);
        assert_eq!(resolved.len(), 3);
        assert_eq!(resolved[0].name, "Docs");
        assert_eq!(resolved[0].url, "https://manual.test/guide");
        assert_eq!(resolved[0].host, "manual.test");
        assert_eq!(resolved[1].name, "A title");
        assert_eq!(resolved[1].url, "https://second.test/path?q=1");
        assert_eq!(resolved[1].host, "second.test");
        assert_eq!(resolved[2].name, "empty-title.test");
        assert_eq!(resolved[2].url, "https://empty-title.test/home");
        assert_eq!(resolved[2].host, "empty-title.test");
    }

    #[test]
    fn update_ntp_prefs_at_merges_multi_window_updates() {
        let dir = std::env::temp_dir().join(format!(
            "orbit-ntp-prefs-merge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(PREFS_FILE);

        // Window A adds a shortcut.
        update_ntp_prefs_at(&path, |prefs| {
            prefs.custom_shortcuts.push(NtpShortcut {
                name: "Rust".to_string(),
                url: "https://www.rust-lang.org".to_string(),
            });
        });

        // Window B changes theme without clobbering Window A's shortcut.
        let after_b = update_ntp_prefs_at(&path, |prefs| {
            prefs.theme = NtpTheme::Forest;
        });
        assert_eq!(after_b.theme, NtpTheme::Forest);
        assert_eq!(after_b.custom_shortcuts.len(), 1);
        assert_eq!(after_b.custom_shortcuts[0].name, "Rust");

        // Reload and verify opposite order: Window B toggles logo, Window A adds another shortcut.
        update_ntp_prefs_at(&path, |prefs| {
            prefs.logo = NtpLogo::Sedna;
        });
        update_ntp_prefs_at(&path, |prefs| {
            prefs.custom_shortcuts.push(NtpShortcut {
                name: "Docs".to_string(),
                url: "https://docs.rs".to_string(),
            });
        });

        let reloaded = load_ntp_prefs_from(&path);
        assert_eq!(reloaded.theme, NtpTheme::Forest);
        assert_eq!(reloaded.logo, NtpLogo::Sedna);
        assert_eq!(reloaded.custom_shortcuts.len(), 2);
        assert_eq!(reloaded.custom_shortcuts[0].name, "Rust");
        assert_eq!(reloaded.custom_shortcuts[1].name, "Docs");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_shortcuts_uses_starter_fallback_when_empty() {
        let prefs = NtpPrefs {
            hidden_hosts: vec!["youtube.com".to_string()],
            ..NtpPrefs::default()
        };
        let resolved = resolve_shortcuts(&prefs, &[], 8);
        let hosts: Vec<&str> = resolved.iter().map(|s| s.host.as_str()).collect();
        assert_eq!(hosts, vec!["github.com", "docs.rs", "mail.google.com"]);
        assert!(resolved.iter().all(|s| s.custom_index.is_none()));
    }
}
