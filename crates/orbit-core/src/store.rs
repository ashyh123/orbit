//! Atomic and versioned JSON persistence helpers shared across profile stores.
//!
//! A save never touches the file in place: a crash leaves either the old file
//! or the new one. The copy before the last save stays beside it as `.bak`. A
//! file that cannot be read is moved aside, never written over, so whatever
//! is left in it can still be dug out by hand.

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde_json::{Map, Value};

/// Saves run from several threads and share a temp file name per file.
static SAVES: Mutex<()> = Mutex::new(());

pub fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn rename_temp_into_place(temp: &Path, path: &Path) -> io::Result<()> {
    match fs::rename(temp, path) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists || path.exists() => {
            // `fs::rename` on Windows can fail with `AlreadyExists` when the
            // target exists. `temp` is already written and synced, so remove
            // the target and retry.
            fs::remove_file(path)?;
            fs::rename(temp, path)
        }
        Err(error) => Err(error),
    }
}

/// Puts `bytes` at `path` in one step: it is on disk under a temp name before
/// it takes the real one.
fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent();
    if let Some(dir) = dir {
        fs::create_dir_all(dir)?;
    }
    let temp = sibling(path, ".tmp");
    let written = fs::File::create(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    if let Err(error) = written.and_then(|()| rename_temp_into_place(&temp, path)) {
        fs::remove_file(&temp).ok();
        return Err(error);
    }
    // The rename is only safe once the folder has reached the disk too. Not
    // every filesystem can sync a folder, and the file is in place regardless.
    // On Windows, `File::open` on a directory fails, so skip folder sync there.
    #[cfg(unix)]
    if let Some(dir) = dir.and_then(|dir| fs::File::open(dir).ok()) {
        dir.sync_all().ok();
    }
    Ok(())
}

/// Moves a damaged file out of the way, under a name no later save uses.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let aside = rename_aside(path, "corrupt")?;
    log::warn!(
        "{} is damaged; moved to {}",
        path.display(),
        aside.display()
    );
    Ok(aside)
}

/// Renames `path` to `<path>.<label>-<time>`, under a name nothing else has.
fn rename_aside(path: &Path, label: &str) -> io::Result<PathBuf> {
    let now = crate::time::unix_now();
    let mut aside = sibling(path, &format!(".{label}-{now}"));
    let mut attempt = 1;
    while aside.exists() {
        aside = sibling(path, &format!(".{label}-{now}-{attempt}"));
        attempt += 1;
    }
    fs::rename(path, &aside)?;
    Ok(aside)
}

/// Keeps what is at `path` as its `.bak`. A link rather than a copy: the file
/// is never written in place, so the two cannot drift, and it spares a second
/// sync on every save.
fn keep_last_good(path: &Path) -> io::Result<()> {
    let backup = sibling(path, ".bak");
    match fs::remove_file(&backup) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::hard_link(path, &backup).or_else(|_| fs::copy(path, &backup).map(|_| ()))
}

fn is_json(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes).is_ok()
}

/// Replaces `path` atomically under the shared save lock without creating a `.bak`.
pub fn write_raw_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _one_at_a_time = SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    replace_file(path, bytes)
}

/// Saves `bytes` at `path`, all or nothing, and keeps what was there as the
/// file's `.bak`. A JSON file that no longer parses is not the last good copy,
/// and it does not get written over either: it is moved aside first.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_checked(path, bytes, false)
}

pub fn write_atomic_checked(path: &Path, bytes: &[u8], known_json: bool) -> io::Result<()> {
    let _one_at_a_time = SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match fs::read(path) {
        Ok(old) if !is_json(&old) && (known_json || is_json(bytes)) => {
            move_aside(path)?;
        }
        Ok(_) => {
            // The save matters more than its backup.
            if let Err(error) = keep_last_good(path) {
                log::warn!("could not keep a copy of {}: {error}", path.display());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => {
            move_aside(path)?;
        }
    }
    replace_file(path, bytes)
}

/// What came back from reading a JSON file in the profile.
#[derive(Debug, PartialEq)]
pub enum Loaded {
    /// It has never been saved.
    Missing,
    Good(Map<String, Value>),
    /// The file was lost or damaged, and this is its `.bak`, now back in
    /// place. A damaged file has been moved aside.
    Restored(Map<String, Value>),
    /// The file was damaged and has been moved aside, with no good `.bak`.
    Damaged,
}

impl Loaded {
    /// The contents, or nothing. Safe to modify and save: a damaged file is
    /// out of the way by now.
    pub fn into_map(self) -> Map<String, Value> {
        match self {
            Self::Good(map) | Self::Restored(map) => map,
            Self::Missing | Self::Damaged => Map::new(),
        }
    }
}

fn parse_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Reads a JSON file that holds an object.
pub fn load_object(path: &Path) -> Loaded {
    let _one_at_a_time = SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let damaged = match fs::read(path) {
        Ok(bytes) => match parse_object(&bytes) {
            Some(map) => return Loaded::Good(map),
            None => true,
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            log::warn!("could not read {}: {error}", path.display());
            true
        }
    };
    let aside = damaged.then(|| move_aside(path));
    if let Some(Err(error)) = &aside {
        log::error!("could not move {} aside: {error}", path.display());
    }
    let backup = fs::read(sibling(path, ".bak")).ok();
    let Some((bytes, map)) = backup.and_then(|bytes| parse_object(&bytes).map(|map| (bytes, map)))
    else {
        return if damaged {
            Loaded::Damaged
        } else {
            Loaded::Missing
        };
    };
    log::warn!("restoring {} from its last good copy", path.display());
    // With the damaged file still there, leave it for a later attempt.
    if !matches!(aside, Some(Err(_))) {
        if let Err(error) = replace_file(path, &bytes) {
            log::warn!("could not put {} back: {error}", path.display());
        }
    }
    Loaded::Restored(map)
}

/// Sets a file that cannot be trusted aside, and its `.bak` too, which would
/// otherwise come straight back in its place. Both are renamed, not deleted,
/// so what was in them can still be got back. Says where the file went.
pub fn set_aside(path: &Path) -> Option<PathBuf> {
    let _one_at_a_time = SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let moved: Vec<_> = [path.to_path_buf(), sibling(path, ".bak")]
        .into_iter()
        .filter(|path| path.exists())
        .filter_map(|path| match rename_aside(&path, "set-aside") {
            Ok(aside) => {
                log::warn!("set {} aside, as {}", path.display(), aside.display());
                Some(aside)
            }
            Err(error) => {
                log::error!("could not move {} aside: {error}", path.display());
                None
            }
        })
        .collect();
    moved.into_iter().next()
}

/// Saves a JSON object, saying so in the log if it cannot.
pub fn save_object(path: &Path, map: Map<String, Value>, what: &str) {
    if let Err(error) = write_atomic_checked(path, Value::Object(map).to_string().as_bytes(), true)
    {
        log::warn!("could not save {what}: {error}");
    }
}

/// The schema version of a profile file's contents. A file from before files
/// had versions is version 1.
pub fn version_of(map: &Map<String, Value>) -> u64 {
    map.get("version").and_then(Value::as_u64).unwrap_or(1)
}

/// Saves `map` at `path`, all or nothing, as a file of schema `version`, the
/// one this build writes. Callers merge into what the file already holds
/// rather than rebuild it, so keys this build does not know are written back
/// as they were.
///
/// A file a newer build wrote may hold what no merge can keep, such as a field
/// this build reads under its old name. So before the first save over one, the
/// whole file is copied aside as `<name>.v<its version>` and the save goes
/// ahead: refusing every save would lose each change made in this build
/// instead. The file then says this build's version, which is true of what is
/// in it. If the copy cannot be made, nothing is written.
pub fn write_versioned(path: &Path, mut map: Map<String, Value>, version: u64) -> io::Result<()> {
    let _one_at_a_time = SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match fs::read(path) {
        Ok(old) => {
            if let Some(on_disk) = parse_object(&old) {
                let found = version_of(&on_disk);
                if found > version {
                    let aside = sibling(path, &format!(".v{found}"));
                    fs::copy(path, &aside)?;
                    log::warn!(
                        "{} is from a newer version ({found}; this build knows {version}); \
                         a copy is kept at {} before it is saved over",
                        path.display(),
                        aside.display()
                    );
                }
                if let Err(error) = keep_last_good(path) {
                    log::warn!("could not keep a copy of {}: {error}", path.display());
                }
            } else if !is_json(&old) {
                move_aside(path)?;
            } else if let Err(error) = keep_last_good(path) {
                log::warn!("could not keep a copy of {}: {error}", path.display());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => {
            move_aside(path)?;
        }
    }
    map.insert("version".into(), Value::from(version));
    let bytes = Value::Object(map).to_string();
    replace_file(path, bytes.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("orbit-store-{}-{name}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("state.json")
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }

        fn aside(&self) -> Vec<String> {
            let names = self.names();
            names
                .into_iter()
                .filter(|name| name.contains(".corrupt-"))
                .collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_save_replaces_the_file_and_leaves_no_temp_file() {
        let folder = Folder::new("replace");
        write_atomic(&folder.file(), b"{\"a\":1}").unwrap();
        write_atomic(&folder.file(), b"{\"a\":2}").unwrap();
        assert_eq!(fs::read(folder.file()).unwrap(), b"{\"a\":2}");
        assert_eq!(folder.names(), ["state.json", "state.json.bak"]);
    }

    #[test]
    fn write_atomic_overwrites_existing_and_preserves_bak() {
        let folder = Folder::new("overwrite-bak");
        write_atomic(&folder.file(), b"{\"step\":1}").unwrap();
        assert_eq!(fs::read(folder.file()).unwrap(), b"{\"step\":1}");
        assert!(!sibling(&folder.file(), ".bak").exists());

        write_atomic(&folder.file(), b"{\"step\":2}").unwrap();
        assert_eq!(fs::read(folder.file()).unwrap(), b"{\"step\":2}");
        assert_eq!(
            fs::read(sibling(&folder.file(), ".bak")).unwrap(),
            b"{\"step\":1}"
        );

        write_atomic(&folder.file(), b"{\"step\":3}").unwrap();
        assert_eq!(fs::read(folder.file()).unwrap(), b"{\"step\":3}");
        assert_eq!(
            fs::read(sibling(&folder.file(), ".bak")).unwrap(),
            b"{\"step\":2}"
        );
        assert_eq!(folder.names(), ["state.json", "state.json.bak"]);
    }

    #[test]
    fn a_save_creates_the_folder_it_needs() {
        let folder = Folder::new("create");
        let path = folder.0.join("deeper/still/state.json");
        write_atomic(&path, b"{}").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"{}");
    }

    #[test]
    fn the_last_good_copy_is_kept() {
        let folder = Folder::new("backup");
        write_atomic(&folder.file(), b"{\"a\":1}").unwrap();
        write_atomic(&folder.file(), b"{\"a\":2}").unwrap();
        write_atomic(&folder.file(), b"{\"a\":3}").unwrap();
        let backup = sibling(&folder.file(), ".bak");
        assert_eq!(fs::read(backup).unwrap(), b"{\"a\":2}");
    }

    #[test]
    fn the_backup_does_not_follow_the_file_it_was_linked_from() {
        let folder = Folder::new("link");
        write_atomic(&folder.file(), b"{\"a\":1}").unwrap();
        write_atomic(&folder.file(), b"{\"a\":2}").unwrap();
        let backup = fs::read(sibling(&folder.file(), ".bak")).unwrap();
        assert_ne!(backup, fs::read(folder.file()).unwrap());
    }

    #[test]
    fn a_file_that_was_never_saved_is_missing() {
        let folder = Folder::new("missing");
        assert_eq!(load_object(&folder.file()), Loaded::Missing);
        assert!(folder.names().is_empty());
    }

    #[test]
    fn a_good_file_reads_back() {
        let folder = Folder::new("good");
        write_atomic(&folder.file(), b"{\"a\":1}").unwrap();
        assert_eq!(
            load_object(&folder.file()),
            Loaded::Good(object(json!({"a": 1})))
        );
    }

    #[test]
    fn a_half_written_file_is_moved_aside_and_the_backup_used() {
        let folder = Folder::new("restore");
        write_atomic(&folder.file(), b"{\"spaces\":[1]}").unwrap();
        write_atomic(&folder.file(), b"{\"spaces\":[1,2]}").unwrap();
        fs::write(folder.file(), b"{\"spaces\":[1,2").unwrap();

        assert_eq!(
            load_object(&folder.file()),
            Loaded::Restored(object(json!({"spaces": [1]})))
        );
        let aside = folder.aside();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            fs::read(folder.0.join(&aside[0])).unwrap(),
            b"{\"spaces\":[1,2"
        );
        assert_eq!(
            load_object(&folder.file()),
            Loaded::Good(object(json!({"spaces": [1]})))
        );
    }

    #[test]
    fn valid_json_that_is_not_an_object_counts_as_damage() {
        let folder = Folder::new("not-object");
        fs::write(folder.file(), b"[1, 2]").unwrap();
        assert_eq!(load_object(&folder.file()), Loaded::Damaged);
        assert_eq!(folder.aside().len(), 1);
    }

    #[test]
    fn a_damaged_file_with_no_backup_is_still_not_overwritten() {
        let folder = Folder::new("no-backup");
        fs::write(folder.file(), b"{\"spaces\":").unwrap();

        let mut prefs = load_object(&folder.file()).into_map();
        assert!(prefs.is_empty());
        prefs.insert("sidebar_width".into(), Value::from(240));
        save_object(&folder.file(), prefs, "the test");

        let aside = folder.aside();
        assert_eq!(aside.len(), 1);
        assert_eq!(fs::read(folder.0.join(&aside[0])).unwrap(), b"{\"spaces\":");
    }

    #[test]
    fn a_save_never_writes_over_a_file_that_was_damaged_behind_its_back() {
        let folder = Folder::new("direct");
        write_atomic(&folder.file(), b"{\"a\":1}").unwrap();
        write_atomic(&folder.file(), b"{\"a\":2}").unwrap();
        fs::write(folder.file(), b"garbage").unwrap();

        write_atomic(&folder.file(), b"{\"a\":3}").unwrap();

        let aside = folder.aside();
        assert_eq!(aside.len(), 1);
        assert_eq!(fs::read(folder.0.join(&aside[0])).unwrap(), b"garbage");
        let backup = fs::read(sibling(&folder.file(), ".bak")).unwrap();
        assert_eq!(backup, b"{\"a\":1}");
    }

    #[test]
    fn a_missing_file_with_a_backup_comes_back() {
        let folder = Folder::new("gone");
        write_atomic(&folder.file(), b"{\"a\":1}").unwrap();
        write_atomic(&folder.file(), b"{\"a\":2}").unwrap();
        fs::remove_file(folder.file()).unwrap();
        assert_eq!(
            load_object(&folder.file()),
            Loaded::Restored(object(json!({"a": 1})))
        );
        assert_eq!(fs::read(folder.file()).unwrap(), b"{\"a\":1}");
    }

    #[test]
    fn damage_to_both_copies_keeps_the_file_and_finds_nothing() {
        let folder = Folder::new("both");
        fs::write(folder.file(), b"{").unwrap();
        fs::write(sibling(&folder.file(), ".bak"), b"[").unwrap();
        assert_eq!(load_object(&folder.file()), Loaded::Damaged);
        assert_eq!(folder.aside().len(), 1);
    }

    #[test]
    fn files_that_are_not_json_just_rotate() {
        let folder = Folder::new("text");
        write_atomic(&folder.file(), b"one").unwrap();
        write_atomic(&folder.file(), b"two").unwrap();
        assert!(folder.aside().is_empty());
        assert_eq!(fs::read(sibling(&folder.file(), ".bak")).unwrap(), b"one");
    }

    #[test]
    fn repeated_damage_never_reuses_a_name() {
        let folder = Folder::new("twice");
        for _ in 0..3 {
            fs::write(folder.file(), b"{").unwrap();
            load_object(&folder.file());
        }
        assert_eq!(folder.aside().len(), 3);
    }

    #[test]
    fn setting_aside_takes_the_backup_along() {
        let folder = Folder::new("set-aside");
        let path = folder.0.join("session.json");
        fs::write(&path, "{\"new\":1}").unwrap();
        fs::write(sibling(&path, ".bak"), "{\"old\":1}").unwrap();
        let aside = set_aside(&path).unwrap();
        assert!(matches!(load_object(&path), Loaded::Missing));
        assert_eq!(fs::read_to_string(&aside).unwrap(), "{\"new\":1}");
        let names = folder.names();
        assert_eq!(names.len(), 2);
        assert!(names.iter().all(|name| name.contains(".set-aside-")));
    }

    #[test]
    fn a_versioned_save_stamps_the_version_and_keeps_unknown_keys() {
        let folder = Folder::new("versioned");
        let path = folder.file();
        fs::write(&path, r#"{"unknown":[1,2],"sidebar_width":200}"#).unwrap();
        let mut prefs = load_object(&path).into_map();
        prefs.insert("sidebar_width".into(), json!(300));
        write_versioned(&path, prefs, 1).unwrap();
        let saved = load_object(&path).into_map();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["unknown"], json!([1, 2]));
        assert_eq!(saved["sidebar_width"], 300);
        assert!(!folder.names().iter().any(|name| name.ends_with(".v1")));
    }

    #[test]
    fn a_file_from_a_newer_version_is_copied_aside_before_it_is_saved_over() {
        let folder = Folder::new("newer");
        let path = folder.file();
        let newer = r#"{"version":7,"renamed_field":"precious"}"#;
        fs::write(&path, newer).unwrap();
        let mut prefs = load_object(&path).into_map();
        prefs.insert("sidebar_width".into(), json!(300));
        write_versioned(&path, prefs, 1).unwrap();
        let aside = sibling(&path, ".v7");
        assert_eq!(fs::read_to_string(&aside).unwrap(), newer);
        let saved = load_object(&path).into_map();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["renamed_field"], "precious");
        write_versioned(&path, saved, 1).unwrap();
        assert_eq!(fs::read_to_string(&aside).unwrap(), newer);
    }
}
