//! New Tab Page preferences, theme palette, and shortcut resolution.
//!
//! Pure types, persistence, and shortcut resolution live in
//! [`orbit_core::ntp_store`]; this module wraps them in a GPUI global entity.

use std::path::PathBuf;

use gpui::{App, AppContext as _, Context, Entity, Global};

use crate::prefs::profile_dir;

pub use orbit_core::ntp_store::{
    add_shortcut, apply_shortcut_edit, badge_color_for_host, ensure_shortcut_ids,
    load_ntp_prefs_from, next_shortcut_id, normalize_shortcut_url, remove_shortcut_by_id,
    resolve_shortcuts, save_ntp_prefs_to, update_ntp_prefs_at, NtpLogo, NtpPrefs, NtpShortcut,
    NtpTheme, ResolvedShortcut, ShortcutEditResult, TopSite, PREFS_FILE,
};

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
            ensure_shortcut_ids(&mut self.prefs);
            f(&mut self.prefs);
            ensure_shortcut_ids(&mut self.prefs);
        }
        cx.notify();
    }
}
