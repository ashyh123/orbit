//! Install, uninstall, and inspect the `orbit` CLI symlink in `PATH`.
//!
//! Shared by both `orbit install-cli` and Orbit's Settings › Agents UI so both
//! resolve the exact same binary, symlink destination, and safety checks.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::{
    ffi::CString,
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, MetadataExt},
    },
};

use serde_json::{json, Value};

/// Standard bundle/system path for the `sedna` CLI binary.
#[cfg(target_os = "macos")]
pub const DEFAULT_APP_ORBIT_PATH: &str = "/Applications/Sedna.app/Contents/MacOS/sedna";
/// Standard system path for the `sedna` CLI binary on Linux.
#[cfg(target_os = "linux")]
pub const DEFAULT_APP_ORBIT_PATH: &str = "/usr/local/bin/sedna";
/// Standard executable name for the `sedna` CLI binary on Windows.
#[cfg(target_os = "windows")]
pub const DEFAULT_APP_ORBIT_PATH: &str = "sedna.exe";
/// Fallback path on other platforms.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub const DEFAULT_APP_ORBIT_PATH: &str = "/usr/local/bin/sedna";

/// Preferred system-wide symlink destination when writable.
pub const SYSTEM_BIN_DIR: &str = "/usr/local/bin";

fn cli_exe_name() -> &'static str {
    if cfg!(windows) {
        "sedna.exe"
    } else {
        "sedna"
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Current installation status of the `orbit` CLI symlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliInstallStatus {
    pub installed: bool,
    pub link_path: Option<PathBuf>,
    pub target: Option<PathBuf>,
    pub source: Option<PathBuf>,
    pub in_path: bool,
    pub points_to_source: bool,
}

impl CliInstallStatus {
    /// Serializes the status for JSON CLI output and the Settings UI bridge.
    pub fn to_json(&self) -> Value {
        json!({
            "installed": self.installed,
            "linkPath": self.link_path.as_ref().map(|p| p.display().to_string()),
            "target": self.target.as_ref().map(|p| p.display().to_string()),
            "source": self.source.as_ref().map(|p| p.display().to_string()),
            "inPath": self.in_path,
            "pointsToSource": self.points_to_source,
        })
    }
}

/// Outcome of an install or uninstall operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallResult {
    pub action: &'static str,
    pub link_path: PathBuf,
    pub source: Option<PathBuf>,
    pub in_path: bool,
}

impl InstallResult {
    /// Serializes the outcome for JSON CLI output and the Settings UI bridge.
    pub fn to_json(&self) -> Value {
        json!({
            "action": self.action,
            "linkPath": self.link_path.display().to_string(),
            "source": self.source.as_ref().map(|p| p.display().to_string()),
            "inPath": self.in_path,
        })
    }
}

/// Resolves the `orbit` binary to link to.
///
/// Prefers `/Applications/Orbit Browser.app/Contents/MacOS/orbit` when running
/// from inside an `.app` bundle (or if `current_exe` sits beside it), otherwise
/// uses `std::env::current_exe()` canonicalized (with sibling `orbit` if called
/// from `orbit-browser`).
pub fn resolve_orbit_binary(explicit_source: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(src) = explicit_source {
        if !src.is_file() {
            return Err(format!("Source binary does not exist: {}", src.display()));
        }
        return fs::canonicalize(src)
            .map_err(|err| format!("Failed to resolve {}: {err}", src.display()));
    }

    let exe = std::env::current_exe()
        .map_err(|err| format!("Failed to locate current executable: {err}"))?;
    resolve_from_exe(&exe, Path::new(DEFAULT_APP_ORBIT_PATH))
}

fn resolve_from_exe(exe: &Path, app_orbit: &Path) -> Result<PathBuf, String> {
    let sibling = exe.with_file_name(cli_exe_name());
    let in_bundle = exe
        .ancestors()
        .any(|p| p.extension().is_some_and(|ext| ext == "app"));

    if in_bundle && app_orbit.is_file() {
        return fs::canonicalize(app_orbit)
            .map_err(|err| format!("Failed to resolve {}: {err}", app_orbit.display()));
    }
    if sibling.is_file() {
        return fs::canonicalize(&sibling)
            .map_err(|err| format!("Failed to resolve {}: {err}", sibling.display()));
    }
    if exe.is_file() {
        return fs::canonicalize(exe)
            .map_err(|err| format!("Failed to resolve {}: {err}", exe.display()));
    }
    if app_orbit.is_file() {
        return fs::canonicalize(app_orbit)
            .map_err(|err| format!("Failed to resolve {}: {err}", app_orbit.display()));
    }
    Err(format!(
        "Could not locate the `sedna` binary near {}",
        exe.display()
    ))
}

/// Returns the default destination symlink path (`/usr/local/bin/orbit` if
/// writable, otherwise `~/.local/bin/orbit`).
pub fn default_link_path() -> Result<PathBuf, String> {
    let home = home_dir();
    default_link_path_with(Path::new(SYSTEM_BIN_DIR), home.as_deref())
}

fn default_link_path_with(system_bin_dir: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    if is_dir_writable(system_bin_dir) {
        return Ok(system_bin_dir.join(cli_exe_name()));
    }
    let Some(home) = home else {
        return Err(format!(
            "{} is not writable and HOME is not set",
            system_bin_dir.display()
        ));
    };
    Ok(home.join(".local").join("bin").join(cli_exe_name()))
}

#[cfg(unix)]
fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let Ok(cstr) = CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `cstr` is a valid NUL-terminated path string; `access(W_OK)` only checks permissions.
    unsafe { libc::access(cstr.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn is_dir_writable(dir: &Path) -> bool {
    dir.is_dir() && !fs::metadata(dir).is_ok_and(|m| m.permissions().readonly())
}

/// Checks whether `dir` is present in `PATH`.
pub fn dir_in_path(dir: Option<&Path>, path_env: Option<&OsStr>) -> bool {
    let Some(dir) = dir else {
        return false;
    };
    let Some(path_env) = path_env else {
        return false;
    };
    let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    std::env::split_paths(path_env).any(|entry| {
        if entry == dir {
            return true;
        }
        fs::canonicalize(&entry).is_ok_and(|c| c == canonical_dir)
    })
}

/// Returns the current CLI symlink installation status.
pub fn cli_install_status() -> CliInstallStatus {
    let home = home_dir();
    let path_env = std::env::var_os("PATH");
    let source = resolve_orbit_binary(None).ok();
    cli_install_status_with(
        None,
        source.as_deref(),
        Path::new(SYSTEM_BIN_DIR),
        home.as_deref(),
        path_env.as_deref(),
    )
}

/// Parameterized status check for isolated testing.
pub fn cli_install_status_with(
    explicit_dest: Option<&Path>,
    resolved_source: Option<&Path>,
    system_bin_dir: &Path,
    home: Option<&Path>,
    path_env: Option<&OsStr>,
) -> CliInstallStatus {
    let candidate = if let Some(dest) = explicit_dest {
        Some(dest.to_path_buf())
    } else {
        find_existing_install(system_bin_dir, home)
            .or_else(|| default_link_path_with(system_bin_dir, home).ok())
    };

    let Some(link_path) = candidate else {
        return CliInstallStatus {
            installed: false,
            link_path: None,
            target: None,
            source: resolved_source.map(Path::to_path_buf),
            in_path: false,
            points_to_source: false,
        };
    };

    let in_path = dir_in_path(link_path.parent(), path_env);
    let Ok(meta) = fs::symlink_metadata(&link_path) else {
        return CliInstallStatus {
            installed: false,
            link_path: Some(link_path),
            target: None,
            source: resolved_source.map(Path::to_path_buf),
            in_path,
            points_to_source: false,
        };
    };

    let target = if meta.file_type().is_symlink() {
        fs::read_link(&link_path)
            .ok()
            .map(|t| fs::canonicalize(&link_path).unwrap_or(t))
    } else if meta.file_type().is_file() {
        fs::canonicalize(&link_path).ok()
    } else {
        None
    };

    let points_to_source = match (&target, resolved_source) {
        (Some(t), Some(s)) => {
            t == s || fs::canonicalize(s).is_ok_and(|cs| t == &cs) || same_inode(&link_path, s)
        }
        _ => false,
    };

    let installed = meta.file_type().is_symlink() || points_to_source;
    CliInstallStatus {
        installed,
        link_path: Some(link_path),
        target,
        source: resolved_source.map(Path::to_path_buf),
        in_path,
        points_to_source,
    }
}

fn find_existing_install(system_bin_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let sys = system_bin_dir.join(cli_exe_name());
    if fs::symlink_metadata(&sys).is_ok() {
        return Some(sys);
    }
    let user = home?.join(".local").join("bin").join(cli_exe_name());
    if fs::symlink_metadata(&user).is_ok() {
        return Some(user);
    }
    None
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    ma.dev() == mb.dev() && ma.ino() == mb.ino()
}

#[cfg(not(unix))]
fn same_inode(a: &Path, b: &Path) -> bool {
    let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) else {
        return false;
    };
    ca == cb
}

#[cfg(unix)]
fn create_symlink(source: &Path, dest: &Path) -> io::Result<()> {
    symlink(source, dest)
}

#[cfg(windows)]
fn create_symlink(source: &Path, dest: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(source, dest)
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_source: &Path, _dest: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlinks are not supported on this platform",
    ))
}

/// Installs the `orbit` CLI symlink at `dest` (or the default destination).
pub fn install_cli(
    explicit_source: Option<&Path>,
    explicit_dest: Option<&Path>,
) -> Result<InstallResult, String> {
    let source = resolve_orbit_binary(explicit_source)?;
    let dest = match explicit_dest {
        Some(path) => path.to_path_buf(),
        None => default_link_path()?,
    };
    let path_env = std::env::var_os("PATH");
    install_cli_at(&source, &dest, path_env.as_deref())
}

/// Installs a symlink from `dest` to `source`, refusing to clobber unrelated files.
pub fn install_cli_at(
    source: &Path,
    dest: &Path,
    path_env: Option<&OsStr>,
) -> Result<InstallResult, String> {
    let canonical_source = fs::canonicalize(source)
        .map_err(|err| format!("Failed to resolve {}: {err}", source.display()))?;
    if !canonical_source.is_file() {
        return Err(format!(
            "Source binary is not a file: {}",
            canonical_source.display()
        ));
    }

    let in_path = dir_in_path(dest.parent(), path_env);
    let mut action = "installed";

    if let Ok(meta) = fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() {
            if fs::canonicalize(dest).is_ok_and(|t| t == canonical_source) {
                return Ok(InstallResult {
                    action: "already_installed",
                    link_path: dest.to_path_buf(),
                    source: Some(canonical_source),
                    in_path,
                });
            }
            fs::remove_file(dest).map_err(|err| {
                format!(
                    "Failed to replace existing symlink {}: {err}",
                    dest.display()
                )
            })?;
            action = "updated";
        } else if meta.file_type().is_file() && same_inode(dest, &canonical_source) {
            return Ok(InstallResult {
                action: "already_installed",
                link_path: dest.to_path_buf(),
                source: Some(canonical_source),
                in_path,
            });
        } else {
            return Err(format!(
                "Refusing to overwrite existing non-Orbit file at {}",
                dest.display()
            ));
        }
    }

    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create directory {}: {err}", parent.display()))?;
    }

    create_symlink(&canonical_source, dest)
        .map_err(|err| format!("Failed to create symlink {}: {err}", dest.display()))?;

    Ok(InstallResult {
        action,
        link_path: dest.to_path_buf(),
        source: Some(canonical_source),
        in_path,
    })
}

/// Removes the `orbit` CLI symlink at `dest` (or the detected default destination).
pub fn uninstall_cli(explicit_dest: Option<&Path>) -> Result<InstallResult, String> {
    let home = home_dir();
    let path_env = std::env::var_os("PATH");
    uninstall_cli_with(
        explicit_dest,
        Path::new(SYSTEM_BIN_DIR),
        home.as_deref(),
        path_env.as_deref(),
    )
}

/// Parameterized uninstall for isolated testing.
pub fn uninstall_cli_with(
    explicit_dest: Option<&Path>,
    system_bin_dir: &Path,
    home: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Result<InstallResult, String> {
    let dest = match explicit_dest {
        Some(path) => path.to_path_buf(),
        None => match find_existing_install(system_bin_dir, home) {
            Some(existing) => existing,
            None => {
                let fallback = default_link_path_with(system_bin_dir, home)?;
                return Ok(InstallResult {
                    action: "not_installed",
                    in_path: dir_in_path(fallback.parent(), path_env),
                    link_path: fallback,
                    source: None,
                });
            }
        },
    };

    let in_path = dir_in_path(dest.parent(), path_env);
    let Ok(meta) = fs::symlink_metadata(&dest) else {
        return Ok(InstallResult {
            action: "not_installed",
            link_path: dest,
            source: None,
            in_path,
        });
    };

    if !meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing to remove regular file (not an Orbit symlink) at {}",
            dest.display()
        ));
    }

    let target = fs::read_link(&dest).ok();
    fs::remove_file(&dest)
        .map_err(|err| format!("Failed to remove symlink {}: {err}", dest.display()))?;

    Ok(InstallResult {
        action: "uninstalled",
        link_path: dest,
        source: target,
        in_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::socket::tests::Folder;

    #[test]
    fn install_is_idempotent_and_uninstalls_cleanly() {
        let dir = Folder::new("cli-install");
        let bin_dir = dir.0.join("bin");
        let source = dir.0.join("sedna-real");
        fs::write(&source, b"#!/bin/sh\necho sedna\n").unwrap();
        let dest = bin_dir.join("sedna");

        let path_env = OsStr::new(bin_dir.to_str().unwrap());

        let first = install_cli_at(&source, &dest, Some(path_env)).unwrap();
        assert_eq!(first.action, "installed");
        assert!(first.in_path);
        assert!(fs::symlink_metadata(&dest)
            .unwrap()
            .file_type()
            .is_symlink());

        let second = install_cli_at(&source, &dest, Some(path_env)).unwrap();
        assert_eq!(second.action, "already_installed");

        let status = cli_install_status_with(
            Some(&dest),
            Some(&source),
            &bin_dir,
            Some(&dir.0),
            Some(path_env),
        );
        assert!(status.installed);
        assert!(status.points_to_source);
        assert!(status.in_path);

        let removed =
            uninstall_cli_with(Some(&dest), &bin_dir, Some(&dir.0), Some(path_env)).unwrap();
        assert_eq!(removed.action, "uninstalled");
        assert!(fs::symlink_metadata(&dest).is_err());

        let removed_again =
            uninstall_cli_with(Some(&dest), &bin_dir, Some(&dir.0), Some(path_env)).unwrap();
        assert_eq!(removed_again.action, "not_installed");
    }

    #[test]
    fn refuses_to_overwrite_or_remove_unrelated_regular_file() {
        let dir = Folder::new("cli-refuse");
        let source = dir.0.join("sedna-real");
        fs::write(&source, b"sedna").unwrap();
        let dest = dir.0.join("sedna");
        fs::write(&dest, b"unrelated tool").unwrap();

        let err = install_cli_at(&source, &dest, None).unwrap_err();
        assert!(err.contains("Refusing to overwrite"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"unrelated tool");

        let err = uninstall_cli_with(Some(&dest), &dir.0, Some(&dir.0), None).unwrap_err();
        assert!(err.contains("Refusing to remove"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"unrelated tool");
    }

    #[test]
    fn default_link_path_falls_back_to_local_bin_when_system_not_writable() {
        let dir = Folder::new("cli-fallback");
        let missing_sys = dir.0.join("no-such-usr-local-bin");
        let path = default_link_path_with(&missing_sys, Some(&dir.0)).unwrap();
        assert_eq!(path, dir.0.join(".local").join("bin").join(cli_exe_name()));
    }
}
