//! What a launch brings back after a run that did not quit.
//!
//! Pure recovery logic lives in [`orbit_core::restore`]; this module binds it
//! to the active profile directory.

use std::path::Path;

pub use orbit_core::restore::{little_into_window, Notice, Plan};

/// The plan for this launch. `clean_exit` is what the session file says.
pub fn plan(clean_exit: bool) -> Plan {
    match crate::prefs::profile_dir() {
        Some(dir) => orbit_core::restore::plan_in(&dir, clean_exit),
        None => orbit_core::restore::decide(clean_exit, 0).0,
    }
}

/// Says, for the next launch, that this one set the session aside at `at`.
pub fn note_set_aside(at: Option<&Path>) {
    if let Some(dir) = crate::prefs::profile_dir() {
        orbit_core::restore::note_set_aside_in(&dir, at);
    }
}
