//! Persistent history of agent task runs, cached in memory next to the browser
//! profile.
//!
//! Pure types, sanitization, formatting, and file read/write helpers live in
//! [`orbit_core::task_history`]; this module keeps the process-wide cache.

use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

pub use orbit_core::task_history::*;

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("task_history.json"))
}

static CURRENT: RwLock<Option<Arc<TaskHistoryStore>>> = RwLock::new(None);

/// Returns the cached task history store, loading it from disk on first access.
pub fn current() -> Arc<TaskHistoryStore> {
    if let Some(store) = CURRENT.read().ok().and_then(|current| current.clone()) {
        return store;
    }
    let store = Arc::new(path().map_or_else(TaskHistoryStore::default, |path| {
        TaskHistoryStore::read_from(&path)
    }));
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(store.clone());
    }
    store
}

/// Prepends `entry` to the task history store, persists it to disk, and updates
/// the in-memory cache.
pub fn record(entry: TaskRunRecord) {
    let mut next = (*current()).clone();
    next.push(entry);
    save(next);
}

/// Removes all task history records, persists the empty store, and updates the
/// in-memory cache.
pub fn clear() {
    let mut next = (*current()).clone();
    next.clear();
    save(next);
}

/// Current wall-clock timestamp in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn save(store: TaskHistoryStore) {
    if let Some(path) = path() {
        if let Err(error) = TaskHistoryStore::write_to(&path, &store) {
            log::warn!("could not save task history: {error}");
        }
    }
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(Arc::new(store));
    }
}
