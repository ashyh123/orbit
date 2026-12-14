//! The session file: what was open, so it can come back after a quit or a
//! crash.
//!
//! Pure format types, serialization, and file helpers live in
//! [`orbit_core::session`]; this module binds them to the active profile
//! directory and URL normalization.

use std::path::PathBuf;

use serde_json::Value;

pub use orbit_core::session::{
    from_json_with, normalize_urls, reachable, to_json, unix_now, ClosedTab, Placement, Rect,
    SavedLittle, SavedSplit, SavedTab, SavedWindow, Session, SpaceTabs, TabRef, WindowMode,
};

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("session.json"))
}

/// What can be understood of a session, upgrading legacy extension ids and
/// `sedna://` aliases via [`crate::extensions::current_address`].
pub fn from_json(value: &Value) -> Session {
    from_json_with(value, crate::extensions::current_address)
}

/// The session the last run left, marked as running before anything of it is
/// restored.
pub fn load_to_run() -> Session {
    match path() {
        Some(path) => {
            orbit_core::session::load_to_run_at(&path, crate::extensions::current_address)
        }
        None => Session::default(),
    }
}

/// Sets the session file aside, for when restoring it is what went wrong.
/// Says where it went: it is renamed, not deleted.
pub fn set_aside() -> Option<PathBuf> {
    crate::prefs::set_aside(&path()?)
}

/// Saves a session, unless a later `generation` got there first.
pub fn write(generation: u64, session: &Session) {
    let Some(path) = path() else {
        return;
    };
    orbit_core::session::write_at(&path, generation, session);
}
