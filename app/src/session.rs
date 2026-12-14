//! The session file: what was open, so it can come back after a quit or a
//! crash.
//!
//! Pure format types, serialization, and file helpers live in
//! [`orbit_core::session`]; this module binds them to the active profile
//! directory and URL normalization.

use std::path::PathBuf;

pub use orbit_core::session::{
    reachable, unix_now, ClosedTab, Placement, Rect, SavedLittle, SavedSplit, SavedTab,
    SavedWindow, Session, SpaceTabs, TabRef, WindowMode,
};

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("session.json"))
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
