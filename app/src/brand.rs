//! The product's name, spelled out here and nowhere else. Window titles,
//! menus, messages, the profile folder and the pages of the built-in extension
//! all take it from here, so a rename is one edit. xtask keeps a copy for the
//! bundle, and a test there checks the two agree.
//!
//! The name is a macro as well as a constant so that `concat!` can build
//! `&'static str` text from it.

use std::path::{Path, PathBuf};

#[cfg(any(target_os = "macos", test))]
use crate::logging::early;

/// The full name: the app, its menu, its folders.
macro_rules! name {
    () => {
        "Sedna"
    };
}

/// The name in a sentence: "Sedna crashed last time."
macro_rules! short_name {
    () => {
        "Sedna"
    };
}

/// [`OLD_NAME`], for `concat!`.
macro_rules! old_name {
    () => {
        "Bark Browser"
    };
}

pub(crate) use {name, old_name, short_name};

pub const NAME: &str = name!();
pub const SHORT_NAME: &str = short_name!();

/// The scheme of the browser's own pages: `sedna://settings`.
pub const SCHEME: &str = "sedna";

/// What the browser was called before. Only read, to move its folders and to
/// take the old scheme in addresses saved under it.
pub const OLD_NAME: &str = old_name!();
pub const OLD_SCHEME: &str = "orbit";

/// Where the source and the website are.
pub const SOURCE_URL: Option<&str> = Some("https://github.com/ashyh123/orbit");
pub const WEBSITE_URL: &str = "https://github.com/ashyh123/orbit";

/// The license the browser's own code is under.
pub const LICENSE: &str = "GPL-3.0";

#[cfg(any(target_os = "macos", test))]
fn library(home: &Path) -> PathBuf {
    home.join("Library")
}

/// The profile folder under `home` on macOS: Chromium's user data and the
/// browser's own files.
#[cfg(any(target_os = "macos", test))]
fn profile_dir_in(home: &Path) -> PathBuf {
    library(home).join("Application Support").join(NAME)
}

/// Where crash logs go under `home` on macOS.
#[cfg(any(target_os = "macos", test))]
fn logs_dir_in(home: &Path) -> PathBuf {
    library(home).join("Logs").join(NAME)
}

#[cfg(any(not(target_os = "macos"), test))]
fn non_empty_path(path: Option<&Path>) -> Option<&Path> {
    path.filter(|path| !path.as_os_str().is_empty())
}

#[cfg(not(target_os = "macos"))]
fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(any(target_os = "macos", target_os = "linux", not(target_os = "windows")))]
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The Linux profile folder: `$XDG_DATA_HOME/sedna` if non-empty, else
/// `$HOME/.local/share/sedna`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn profile_dir_linux(
    xdg_data_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(xdg) = non_empty_path(xdg_data_home) {
        return Some(xdg.join("sedna"));
    }
    non_empty_path(home).map(|home| home.join(".local").join("share").join("sedna"))
}

/// The Linux logs folder: `$XDG_STATE_HOME/sedna/logs` if non-empty, else
/// `$HOME/.local/state/sedna/logs`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn logs_dir_linux(
    xdg_state_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(xdg) = non_empty_path(xdg_state_home) {
        return Some(xdg.join("sedna").join("logs"));
    }
    non_empty_path(home).map(|home| home.join(".local").join("state").join("sedna").join("logs"))
}

/// The Windows profile folder: `%LOCALAPPDATA%\Sedna` if non-empty, else
/// `%USERPROFILE%\AppData\Local\Sedna`.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn profile_dir_windows(
    local_app_data: Option<&Path>,
    user_profile: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(local) = non_empty_path(local_app_data) {
        return Some(local.join(NAME));
    }
    non_empty_path(user_profile).map(|home| home.join("AppData").join("Local").join(NAME))
}

/// The Windows logs folder: `%LOCALAPPDATA%\Sedna\Logs` if non-empty, else
/// `%USERPROFILE%\AppData\Local\Sedna\Logs`.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn logs_dir_windows(
    local_app_data: Option<&Path>,
    user_profile: Option<&Path>,
) -> Option<PathBuf> {
    profile_dir_windows(local_app_data, user_profile).map(|dir| dir.join("Logs"))
}

/// Everything the browser keeps between launches is in here.
pub fn profile_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home().map(|home| profile_dir_in(&home))
    }
    #[cfg(target_os = "linux")]
    {
        let xdg = non_empty_env_path("XDG_DATA_HOME");
        let home = home();
        profile_dir_linux(xdg.as_deref(), home.as_deref())
    }
    #[cfg(target_os = "windows")]
    {
        let local = non_empty_env_path("LOCALAPPDATA");
        let user_profile = non_empty_env_path("USERPROFILE");
        profile_dir_windows(local.as_deref(), user_profile.as_deref())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let xdg = non_empty_env_path("XDG_DATA_HOME");
        let home = home();
        profile_dir_linux(xdg.as_deref(), home.as_deref())
    }
}

/// Ensures `dir` exists as a real directory (not a symlink) owned by the current
/// user with no group/other write bits (`0o700` on creation or tightened via
/// `mode & !0o022`) so `agent.sock` and `cli.sock` bind cleanly under `umask 0002`.
#[cfg(unix)]
pub fn ensure_private_profile_dir(dir: &Path) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if dir.symlink_metadata().is_err() {
        if std::fs::create_dir_all(dir).is_ok() {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        return;
    }
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_dir()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o022 != 0
        {
            let _ = std::fs::set_permissions(
                dir,
                std::fs::Permissions::from_mode(meta.mode() & !0o022),
            );
        }
    }
}

/// Where crash logs go.
pub fn logs_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home().map(|home| logs_dir_in(&home))
    }
    #[cfg(target_os = "linux")]
    {
        let xdg = non_empty_env_path("XDG_STATE_HOME");
        let home = home();
        logs_dir_linux(xdg.as_deref(), home.as_deref())
    }
    #[cfg(target_os = "windows")]
    {
        let local = non_empty_env_path("LOCALAPPDATA");
        let user_profile = non_empty_env_path("USERPROFILE");
        logs_dir_windows(local.as_deref(), user_profile.as_deref())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let xdg = non_empty_env_path("XDG_STATE_HOME");
        let home = home();
        logs_dir_linux(xdg.as_deref(), home.as_deref())
    }
}

/// Moves the folders an earlier name left behind to this name, once: only
/// while the new one does not exist, so nothing is ever merged or written
/// over. Has to run before CEF starts, which creates the new profile folder,
/// and before the log opens, which creates the new logs folder: so what it
/// has to say goes through [`early`], and is logged once the log is open.
/// Cookies and saved passwords are encrypted with a key in the Keychain that
/// does not depend on the folder, so they come along readable.
///
/// One thing does not survive: an extension added from a folder whose
/// manifest has no `key` gets its id from the path it is loaded from, so it
/// has a new id after the move and starts with empty storage. Its old data
/// stays in the profile under the old id, unread.
///
/// Not while the old app is running: it has another bundle id, so both can
/// be open at once, and the profile would move out from under it. Nor can
/// this launch go on without it, or it would make a new profile, and with
/// that in the way the old one would never move: see [`Moved::OldIsRunning`].
pub fn move_folders_from_old_name() -> Moved {
    #[cfg(not(target_os = "macos"))]
    {
        Moved::Done
    }
    #[cfg(target_os = "macos")]
    {
        let Some(home) = home() else {
            return Moved::Done;
        };
        let folders = old_and_new_folders(&home);
        let (old_profile, new_profile) = &folders[0];
        let would_move = old_profile.is_dir() && new_profile.symlink_metadata().is_err();
        if would_move && profile_in_use(old_profile) {
            early(
                log::Level::Warn,
                format!("{OLD_NAME} is running; its profile moves once it has quit"),
            );
            return Moved::OldIsRunning;
        }
        let mut moved = Moved::Done;
        for (old, new) in &folders {
            if let Err(error) = move_once(old, new) {
                early(
                    log::Level::Error,
                    format!(
                        "could not move {} to {}: {error}",
                        old.display(),
                        new.display()
                    ),
                );
                if !matches!(moved, Moved::Failed(_)) {
                    moved = Moved::Failed(old.clone());
                }
            }
        }
        remove_arc_history(&profile_dir_in(&home));
        moved
    }
}

/// How moving the old name's folders went.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum Moved {
    /// Moved, or nothing to move.
    Done,
    /// The old app has its profile open, and nothing was moved. The launch
    /// has to wait: see [`ask_to_quit_the_old_app`].
    OldIsRunning,
    /// This folder could not be moved, and is still where it was.
    Failed(PathBuf),
}

/// Asks for the old app to be quit, and ends this launch: the next one
/// moves its profile. There is no window to ask in yet, as in
/// `crash::fail_to_start`.
pub fn ask_to_quit_the_old_app() -> ! {
    #[cfg(target_os = "macos")]
    {
        let script = concat!(
            "display alert \"Quit ",
            old_name!(),
            " first\" message \"",
            name!(),
            " brings over your tabs, sign-ins and settings from it, which it can't do while it is open. Quit it, then open ",
            name!(),
            " again.\""
        );
        if let Err(error) = std::process::Command::new("osascript")
            .args(["-e", script])
            .status()
        {
            early(
                log::Level::Warn,
                format!("could not ask for {OLD_NAME} to be quit: {error}"),
            );
        }
    }
    std::process::exit(0);
}

/// Whether a browser has the Chromium profile in `dir` open: its
/// `SingletonLock`, a link to `<host>-<pid>`, names a process that is alive.
/// A lock left by one that is gone names nobody.
pub fn profile_in_use(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        let Ok(holder) = std::fs::read_link(dir.join("SingletonLock")) else {
            return false;
        };
        lock_holder(&holder.to_string_lossy()).is_some_and(|pid| {
            // SAFETY: signal 0 sends nothing. It only says whether the process
            // is there.
            unsafe { libc::kill(pid, 0) == 0 }
        })
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        false
    }
}

/// The process named by a `SingletonLock`'s target, `<host>-<pid>`. A host
/// name can have dashes of its own; the pid is what follows the last.
#[cfg(any(unix, test))]
fn lock_holder(target: &str) -> Option<i32> {
    let pid = target.rsplit('-').next()?.parse::<i32>().ok()?;
    (pid > 0).then_some(pid)
}

/// The copy of Arc's history that the Arc import kept in the profile, and
/// what SQLite leaves beside it. The import is gone and nothing reads or
/// clears the file any more, so it goes too, rather than outlive "Clear
/// browsing data".
#[cfg(any(target_os = "macos", test))]
const ARC_HISTORY: [&str; 4] = [
    "Arc History.sqlite",
    "Arc History.sqlite-journal",
    "Arc History.sqlite-wal",
    "Arc History.sqlite-shm",
];

#[cfg(any(target_os = "macos", test))]
fn remove_arc_history(profile: &Path) {
    for name in ARC_HISTORY {
        let file = profile.join(name);
        match std::fs::remove_file(&file) {
            Ok(()) => early(log::Level::Info, format!("removed {}", file.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => early(
                log::Level::Warn,
                format!("could not remove {}: {error}", file.display()),
            ),
        }
    }
}

/// In the order they have to move: the extensions' folder is in the
/// profile.
#[cfg(any(target_os = "macos", test))]
fn old_and_new_folders(home: &Path) -> [(PathBuf, PathBuf); 3] {
    let library = library(home);
    let profile = profile_dir_in(home);
    [
        (
            library.join("Application Support").join(OLD_NAME),
            profile.clone(),
        ),
        (library.join("Logs").join(OLD_NAME), logs_dir_in(home)),
        (
            profile.join(crate::extensions::OLD_ROOT_DIR),
            profile.join(crate::extensions::ROOT_DIR),
        ),
    ]
}

/// Renames `old` to `new` if `old` is a folder and nothing is at `new`. Says
/// whether it moved anything.
#[cfg(any(target_os = "macos", test))]
fn move_once(old: &Path, new: &Path) -> std::io::Result<bool> {
    // `symlink_metadata`: a dangling link at `new` still counts as something.
    if !old.is_dir() || new.symlink_metadata().is_ok() {
        return Ok(false);
    }
    std::fs::rename(old, new)?;
    early(
        log::Level::Info,
        format!("moved {} to {}", old.display(), new.display()),
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("brand-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_name_and_its_macro_are_the_same() {
        assert_eq!(NAME, concat!(name!()));
        assert!(NAME.starts_with(SHORT_NAME));
    }

    #[test]
    fn the_bundle_is_named_the_same() {
        let manifest = include_str!("../Cargo.toml");
        assert!(manifest.contains(&format!("display-name = \"{NAME}\"")));
    }

    #[test]
    fn the_folders_are_named_after_the_browser() {
        let home = Path::new("/Users/me");
        assert_eq!(
            profile_dir_in(home),
            Path::new("/Users/me/Library/Application Support/Sedna")
        );
        assert_eq!(logs_dir_in(home), Path::new("/Users/me/Library/Logs/Sedna"));
    }

    #[test]
    fn an_old_profile_moves_to_the_new_name() {
        let home = scratch("move");
        let [(old, new), (old_logs, new_logs), (old_extensions, new_extensions)] =
            old_and_new_folders(&home);
        fs::create_dir_all(old.join("Bark Extensions/bark-core")).unwrap();
        fs::write(old.join("settings.json"), "{}").unwrap();
        fs::create_dir_all(&old_logs).unwrap();
        for (old, new) in old_and_new_folders(&home) {
            assert!(move_once(&old, &new).unwrap(), "{}", old.display());
        }
        assert_eq!(fs::read_to_string(new.join("settings.json")).unwrap(), "{}");
        assert!(!old.exists() && new_logs.is_dir());
        assert!(!old_extensions.exists());
        assert!(new_extensions.join("bark-core").is_dir());
        // Once moved there is nothing left to move.
        assert!(!move_once(&old, &new).unwrap());
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_lock_names_its_process_after_the_last_dash() {
        assert_eq!(lock_holder("Emils-MacBook-Pro.local-4242"), Some(4242));
        assert_eq!(lock_holder("host-0"), None);
        assert_eq!(lock_holder("host-x"), None);
        assert_eq!(lock_holder("no pid"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_is_in_use_only_while_its_lock_names_a_live_process() {
        let dir = scratch("lock");
        assert!(!profile_in_use(&dir));
        let lock = dir.join("SingletonLock");
        std::os::unix::fs::symlink(format!("here-{}", std::process::id()), &lock).unwrap();
        assert!(profile_in_use(&dir));
        fs::remove_file(&lock).unwrap();
        // Far past any pid macOS or Linux hands out.
        std::os::unix::fs::symlink("here-2000000000", &lock).unwrap();
        assert!(!profile_in_use(&dir));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_arc_history_left_in_a_profile_is_removed() {
        let profile = scratch("arc");
        for name in ARC_HISTORY {
            fs::write(profile.join(name), "visits").unwrap();
        }
        fs::write(profile.join("settings.json"), "{}").unwrap();
        remove_arc_history(&profile);
        let left: Vec<_> = fs::read_dir(&profile)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["settings.json"]);
        // Nothing to remove is not an error.
        remove_arc_history(&profile);
        fs::remove_dir_all(&profile).ok();
    }

    #[test]
    fn a_new_profile_that_exists_is_never_written_over() {
        let home = scratch("keep");
        let [(old, new), ..] = old_and_new_folders(&home);
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("settings.json"), "old").unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("settings.json"), "new").unwrap();
        assert!(!move_once(&old, &new).unwrap());
        assert_eq!(
            fs::read_to_string(new.join("settings.json")).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(old.join("settings.json")).unwrap(),
            "old"
        );
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_file_where_the_old_folder_was_is_left_alone() {
        let home = scratch("file");
        let [(old, new), ..] = old_and_new_folders(&home);
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, "not a folder").unwrap();
        assert!(!move_once(&old, &new).unwrap());
        assert!(!new.exists());
        fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn profile_paths_match_orbit_agent_across_platforms() {
        let mac_home = Path::new("/Users/me");
        assert_eq!(
            profile_dir_in(mac_home),
            orbit_agent::protocol::profile_in(mac_home)
        );

        let linux_home = Path::new("/home/me");
        let xdg_data = Path::new("/custom/data");
        assert_eq!(
            profile_dir_linux(Some(xdg_data), Some(linux_home)),
            orbit_agent::protocol::profile_dir_linux(Some(xdg_data), Some(linux_home))
        );
        assert_eq!(
            profile_dir_linux(None, Some(linux_home)),
            orbit_agent::protocol::profile_dir_linux(None, Some(linux_home))
        );
        assert_eq!(
            profile_dir_linux(Some(Path::new("")), Some(linux_home)),
            orbit_agent::protocol::profile_dir_linux(Some(Path::new("")), Some(linux_home))
        );

        let local_app_data = Path::new(r"C:\Users\me\AppData\Local");
        let user_profile = Path::new(r"C:\Users\me");
        assert_eq!(
            profile_dir_windows(Some(local_app_data), Some(user_profile)),
            orbit_agent::protocol::profile_dir_windows(Some(local_app_data), Some(user_profile))
        );
        assert_eq!(
            profile_dir_windows(None, Some(user_profile)),
            orbit_agent::protocol::profile_dir_windows(None, Some(user_profile))
        );
        assert_eq!(
            profile_dir_windows(Some(Path::new("")), Some(user_profile)),
            orbit_agent::protocol::profile_dir_windows(Some(Path::new("")), Some(user_profile))
        );
    }

    #[test]
    fn logs_dirs_follow_platform_conventions() {
        assert_eq!(
            logs_dir_linux(
                Some(Path::new("/custom/state")),
                Some(Path::new("/home/me"))
            ),
            Some(PathBuf::from("/custom/state/sedna/logs"))
        );
        assert_eq!(
            logs_dir_linux(None, Some(Path::new("/home/me"))),
            Some(PathBuf::from("/home/me/.local/state/sedna/logs"))
        );

        let local_app_data = Path::new(r"C:\Users\me\AppData\Local");
        assert_eq!(
            logs_dir_windows(Some(local_app_data), None),
            Some(local_app_data.join("Sedna").join("Logs"))
        );
        let user_profile = Path::new(r"C:\Users\me");
        assert_eq!(
            logs_dir_windows(None, Some(user_profile)),
            Some(
                user_profile
                    .join("AppData")
                    .join("Local")
                    .join("Sedna")
                    .join("Logs")
            )
        );
    }
}
