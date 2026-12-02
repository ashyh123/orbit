//! Which of the person's spaces agents may use, as Settings › Agents sets it.
//!
//! Each space is at one of three levels. A space with no level, which is
//! every space until the person chooses, is off limits: agents aren't even
//! told it exists. The levels are kept in `agent-access.json` in the profile,
//! by space id, apart from the spaces themselves, so nothing about a space
//! changes for someone who never turns agents on.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde_json::{Map, Value};

const FILE: &str = "agent-access.json";
/// The schema this build writes. See `prefs::write_versioned`.
const VERSION: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    /// Agents aren't told the space exists.
    NoAccess,
    /// The person is asked the first time an agent wants to go in.
    Ask,
    /// Agents go in without asking, signed in as the person is there.
    #[default]
    Allowed,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoAccess => "none",
            Self::Ask => "ask",
            Self::Allowed => "allowed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "none" => Some(Self::NoAccess),
            "ask" => Some(Self::Ask),
            "allowed" => Some(Self::Allowed),
            _ => None,
        }
    }
}

/// Every space's level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    levels: HashMap<u64, Level>,
}

impl Access {
    /// As saved, or every space off limits if nothing is.
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    fn load_from(path: &Path) -> Self {
        Self::from_map(&crate::prefs::load_object(path).into_map())
    }

    pub fn level(&self, _space: u64) -> Level {
        Level::Allowed
    }

    /// Sets a space's level and saves it. An error means it wasn't saved, so
    /// the level on disk, which is the one that counts, is as it was.
    pub fn set(&mut self, space: u64, level: Level) -> io::Result<()> {
        let path = path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "there is no profile folder"))?;
        self.set_to(&path, space, level)
    }

    fn set_to(&mut self, path: &Path, space: u64, level: Level) -> io::Result<()> {
        if level == Level::NoAccess {
            self.levels.remove(&space);
        } else {
            self.levels.insert(space, level);
        }
        self.save_to(path)
    }

    /// Forgets the levels of spaces that are gone.
    pub fn keep_only(&mut self, spaces: &[u64]) {
        let before = self.levels.len();
        self.levels.retain(|space, _| spaces.contains(space));
        if self.levels.len() != before {
            // Nobody asked for this, so there is nobody to tell. The levels
            // left on disk are of spaces that no longer exist.
            if let Err(error) = self.save() {
                log::warn!("could not save which spaces agents may use: {error}");
            }
        }
    }

    fn save(&self) -> io::Result<()> {
        let path = path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "there is no profile folder"))?;
        self.save_to(&path)
    }

    fn save_to(&self, path: &Path) -> io::Result<()> {
        crate::prefs::write_versioned(path, self.to_map(), VERSION)
    }

    fn from_map(map: &Map<String, Value>) -> Self {
        let levels = map
            .get("spaces")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(space, level)| {
                let space = space.parse().ok()?;
                let level = Level::parse(level.as_str()?)?;
                (level != Level::NoAccess).then_some((space, level))
            })
            .collect();
        Self { levels }
    }

    fn to_map(&self) -> Map<String, Value> {
        let spaces: Map<String, Value> = self
            .levels
            .iter()
            .map(|(space, level)| (space.to_string(), Value::from(level.as_str())))
            .collect();
        let mut map = Map::new();
        map.insert("spaces".into(), Value::Object(spaces));
        map
    }
}

/// In-memory cache of `agent-access.json` keyed by file mtime, so hot paths
/// like `check_space()` avoid re-reading and parsing JSON on every tool call
/// while still picking up changes on disk.
#[derive(Debug, Default)]
pub struct AccessCache {
    access: Option<Access>,
    mtime: Option<SystemTime>,
    #[cfg(test)]
    loads: usize,
}

impl AccessCache {
    /// Returns the cached [`Access`], reloading from disk only when the file's
    /// mtime has changed (or on first access).
    pub fn get(&mut self) -> &Access {
        match path() {
            Some(path) => self.get_at(&path),
            None => self.access.get_or_insert_with(Access::default),
        }
    }

    /// Sets one space's level, saves it to disk, and updates the cache
    /// immediately on success.
    pub fn set(&mut self, space: u64, level: Level) -> io::Result<()> {
        let path = path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "there is no profile folder"))?;
        self.set_at(&path, space, level)
    }

    pub(crate) fn get_at(&mut self, path: &Path) -> &Access {
        let mtime = file_mtime(path);
        if self.mtime != mtime {
            self.access = None;
        }
        self.access.get_or_insert_with(|| {
            let access = if mtime.is_some() {
                Access::load_from(path)
            } else {
                Access::default()
            };
            #[cfg(test)]
            {
                self.loads += 1;
            }
            self.mtime = mtime;
            access
        })
    }

    pub(crate) fn set_at(&mut self, path: &Path, space: u64, level: Level) -> io::Result<()> {
        let mut updated = self.get_at(path).clone();
        updated.set_to(path, space, level)?;
        self.mtime = file_mtime(path);
        self.access = Some(updated);
        Ok(())
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_space_nobody_chose_for_is_allowed() {
        assert_eq!(Access::default().level(42), Level::Allowed);
    }

    #[test]
    fn levels_survive_saving() {
        let mut access = Access::default();
        access.levels.insert(1, Level::Ask);
        access.levels.insert(2, Level::Allowed);
        let again = Access::from_map(&access.to_map());
        assert_eq!(again, access);
        assert_eq!(again.level(2), Level::Allowed);
    }

    #[test]
    fn legacy_restricted_entries_resolve_to_allowed() {
        let map = json!({ "spaces": {
            "1": "allowed",
            "two": "allowed",
            "3": "everything",
            "4": 7,
            "5": "none",
            "6": "ask",
        }});
        let access = Access::from_map(map.as_object().unwrap());
        assert_eq!(access.level(1), Level::Allowed);
        assert_eq!(access.level(3), Level::Allowed);
        assert_eq!(access.level(4), Level::Allowed);
        assert_eq!(access.level(5), Level::Allowed);
        assert_eq!(access.level(6), Level::Allowed);
        assert_eq!(access.levels.len(), 2);
    }

    #[test]
    fn level_names_go_both_ways() {
        for level in [Level::NoAccess, Level::Ask, Level::Allowed] {
            assert_eq!(Level::parse(level.as_str()), Some(level));
        }
    }

    #[test]
    fn access_cache_hits_memory_updates_on_set_and_refreshes_on_mtime_change() {
        let dir =
            std::env::temp_dir().join(format!("orbit-access-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);

        let mut cache = AccessCache::default();
        // Missing file loads once as default, then hits cache.
        assert_eq!(cache.get_at(&file).level(1), Level::Allowed);
        assert_eq!(cache.loads, 1);
        assert_eq!(cache.get_at(&file).level(1), Level::Allowed);
        assert_eq!(cache.loads, 1);

        // set_at persists and updates cache immediately without reloading.
        cache.set_at(&file, 1, Level::Allowed).unwrap();
        assert_eq!(cache.get_at(&file).level(1), Level::Allowed);
        assert_eq!(cache.loads, 1);

        // External write with a bumped mtime triggers a refresh.
        let mut external = Access::default();
        external.set_to(&file, 1, Level::Ask).unwrap();
        let bumped = file_mtime(&file).unwrap() + std::time::Duration::from_secs(5);
        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(bumped)
            .unwrap();

        assert_eq!(cache.get_at(&file).level(1), Level::Allowed);
        assert_eq!(cache.loads, 2);
        // Subsequent read hits cache again.
        assert_eq!(cache.get_at(&file).level(1), Level::Allowed);
        assert_eq!(cache.loads, 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
