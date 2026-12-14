//! The settings someone chooses on `sedna://settings`, kept as JSON next to the
//! browser profile.
//!
//! Pure settings types, parsing, validation, and file read/write helpers live in
//! [`orbit_core::settings`]; this module keeps the process-wide cache and
//! runtime side effects (language and adblock allowlist sync).

use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
};

pub use orbit_core::settings::*;

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("settings.json"))
}

static CURRENT: RwLock<Option<Arc<Settings>>> = RwLock::new(None);

/// The settings in force. The first call reads the file; after that this is
/// cheap enough to call anywhere.
pub fn current() -> Arc<Settings> {
    if let Some(settings) = CURRENT.read().ok().and_then(|current| current.clone()) {
        return settings;
    }
    let settings = Arc::new(path().map_or_else(Settings::default, |path| read_from(&path)));
    crate::i18n::set(settings.ui_language);
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(settings.clone());
    }
    settings
}

/// Puts settings in force and saves them.
pub fn set(settings: Settings) {
    crate::i18n::set(settings.ui_language);
    gpui_cef::set_adblock_allowlist(settings.adblock_allowlist.iter().cloned());
    if let Some(path) = path() {
        if let Err(error) = write_to(&path, &settings) {
            log::warn!("could not save settings: {error}");
        }
    }
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(Arc::new(settings));
    }
}

/// Toggles `url_or_host` in the persistent adblock allowlist and syncs it to
/// `gpui_cef`. Returns `(normalized_host, now_paused)`.
pub fn toggle_adblock_site(url_or_host: &str) -> Option<(String, bool)> {
    let host = gpui_cef::normalize_adblock_host(url_or_host)?;
    let mut next = (*current()).clone();
    let paused = if let Some(pos) = next.adblock_allowlist.iter().position(|h| h == &host) {
        next.adblock_allowlist.remove(pos);
        false
    } else {
        if next.adblock_allowlist.len() >= MAX_ADBLOCK_ALLOWLIST {
            return None;
        }
        next.adblock_allowlist.push(host.clone());
        next.adblock_allowlist.sort();
        next.adblock_allowlist.dedup();
        true
    };
    set(next);
    Some((host, paused))
}
