//! The product's name, spelled out here and nowhere else. Window titles,
//! menus, messages, the profile folder and the pages of the built-in extension
//! all take it from here, so a rename is one edit. xtask keeps a copy for the
//! bundle, and a test there checks the two agree.
//!
//! The name is a macro as well as a constant so that `concat!` can build
//! `&'static str` text from it.

use std::path::{Path, PathBuf};

/// The full name: the app, its menu, its folders.
#[macro_export]
macro_rules! name {
    () => {
        "Sedna"
    };
}

/// The name in a sentence: "Sedna crashed last time."
#[macro_export]
macro_rules! short_name {
    () => {
        "Sedna"
    };
}

pub use crate::{name, short_name};

pub const NAME: &str = name!();
pub const SHORT_NAME: &str = short_name!();

/// The scheme of the browser's own pages: `sedna://settings`.
pub const SCHEME: &str = "sedna";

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
    orbit_agent::protocol::profile_in(home)
}

/// Where crash logs go under `home` on macOS.
#[cfg(any(target_os = "macos", test))]
fn logs_dir_in(home: &Path) -> PathBuf {
    library(home)
        .join("Logs")
        .join(orbit_agent::protocol::PROFILE_FOLDER)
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

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;

    use super::*;

    /// Only the lock test, which needs Unix symlinks, uses a scratch folder.
    #[cfg(unix)]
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
        let manifest = include_str!("../../../app/Cargo.toml");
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
