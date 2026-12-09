//! The product's name, spelled out here and nowhere else. Window titles,
//! menus, messages, the profile folder and the pages of the built-in extension
//! all take it from here, so a rename is one edit. xtask keeps a copy for the
//! bundle, and a test there checks the two agree.
//!
//! The name is a macro as well as a constant so that `concat!` can build
//! `&'static str` text from it.

use std::path::{Path, PathBuf};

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

pub(crate) use {name, short_name};

pub const NAME: &str = name!();
pub const SHORT_NAME: &str = short_name!();

/// The scheme of the browser's own pages: `sedna://settings`.
pub const SCHEME: &str = "sedna";

/// The scheme of the browser's own pages before the rename, still taken in
/// addresses saved under it: `orbit://settings`.
pub const OLD_SCHEME: &str = "orbit";

/// Where the source and the website are.
pub const SOURCE_URL: Option<&str> = Some("https://github.com/ashyh123/orbit");
pub const WEBSITE_URL: &str = "https://github.com/ashyh123/orbit";

/// The license the browser's own code is under.
pub const LICENSE: &str = "GPL-3.0";

fn library(home: &Path) -> PathBuf {
    home.join("Library")
}

/// The profile folder under `home`: Chromium's user data and the browser's
/// own files.
fn profile_dir_in(home: &Path) -> PathBuf {
    library(home).join("Application Support").join(NAME)
}

/// Where crash logs go under `home`.
fn logs_dir_in(home: &Path) -> PathBuf {
    library(home).join("Logs").join(NAME)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `~/Library/Application Support/<name>`. Everything the browser keeps
/// between launches is in here.
pub fn profile_dir() -> Option<PathBuf> {
    home().map(|home| profile_dir_in(&home))
}

/// `~/Library/Logs/<name>`.
pub fn logs_dir() -> Option<PathBuf> {
    home().map(|home| logs_dir_in(&home))
}

/// Whether a browser has the Chromium profile in `dir` open: its
/// `SingletonLock`, a link to `<host>-<pid>`, names a process that is alive.
/// A lock left by one that is gone names nobody.
pub fn profile_in_use(dir: &Path) -> bool {
    let Ok(holder) = std::fs::read_link(dir.join("SingletonLock")) else {
        return false;
    };
    lock_holder(&holder.to_string_lossy()).is_some_and(|pid| {
        // SAFETY: signal 0 sends nothing. It only says whether the process
        // is there.
        unsafe { libc::kill(pid, 0) == 0 }
    })
}

/// The process named by a `SingletonLock`'s target, `<host>-<pid>`. A host
/// name can have dashes of its own; the pid is what follows the last.
fn lock_holder(target: &str) -> Option<i32> {
    let pid = target.rsplit('-').next()?.parse::<i32>().ok()?;
    (pid > 0).then_some(pid)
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
    fn a_lock_names_its_process_after_the_last_dash() {
        assert_eq!(lock_holder("Emils-MacBook-Pro.local-4242"), Some(4242));
        assert_eq!(lock_holder("host-0"), None);
        assert_eq!(lock_holder("host-x"), None);
        assert_eq!(lock_holder("no pid"), None);
    }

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
}
