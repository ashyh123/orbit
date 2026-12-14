//! Locates the downloaded CEF distribution and assembles the macOS `.app`
//! layout without pulling the `cef` crate (and its `build-util` dependency
//! tree) into `xtask`.

use std::{
    env::consts::{ARCH, OS},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[cfg(target_os = "macos")]
use anyhow::Context;

#[cfg(target_os = "macos")]
const FRAMEWORK: &str = "Chromium Embedded Framework.framework";
#[cfg(target_os = "macos")]
const EXEC_PATH: &str = "Contents/MacOS";
#[cfg(target_os = "macos")]
const FRAMEWORKS_PATH: &str = "Contents/Frameworks";
#[cfg(target_os = "macos")]
const RESOURCES_PATH: &str = "Contents/Resources";
#[cfg(target_os = "macos")]
const HELPERS: &[&str] = &[
    "Helper (GPU)",
    "Helper (Renderer)",
    "Helper (Plugin)",
    "Helper (Alerts)",
    "Helper",
];

/// Locates the CEF distribution directory using the same precedence as
/// `cef-dll-sys::get_cef_dir`:
/// 1. `FLATPAK` (`/usr/lib`) or `CEF_PATH`, checking
///    `<configured>/<cef_version>/cef_<os>_<arch>` then `<configured>`.
/// 2. Most recently modified `target/<profile>/build/cef-dll-sys-*/out/cef_<os>_<arch>`
///    (trying the requested profile first, then the other profile).
pub fn cef_dir(target_dir: &Path, release: bool) -> Option<PathBuf> {
    let flatpak = std::env::var("FLATPAK").ok();
    let cef_path = std::env::var("CEF_PATH").ok();
    let lockfile = crate::workspace_root().join("Cargo.lock");
    cef_dir_with(
        target_dir,
        release,
        flatpak.as_deref(),
        cef_path.as_deref(),
        &lockfile,
    )
}

fn cef_dir_with(
    target_dir: &Path,
    release: bool,
    flatpak: Option<&str>,
    cef_path: Option<&str>,
    lockfile: &Path,
) -> Option<PathBuf> {
    let platform_dir = format!("cef_{OS}_{ARCH}");
    let configured = flatpak.map(|_| "/usr/lib").or(cef_path);
    if let Some(configured) = configured {
        let configured = PathBuf::from(configured);
        let mut candidates = Vec::with_capacity(2);
        if let Some(version) = lockfile_cef_version(lockfile) {
            candidates.push(configured.join(version).join(&platform_dir));
        }
        candidates.push(configured);
        return candidates
            .into_iter()
            .find_map(|path| path.is_dir().then(|| path.canonicalize().ok()).flatten());
    }

    let profiles = if release {
        ["release", "debug"]
    } else {
        ["debug", "release"]
    };
    for profile in profiles {
        if let Some(found) = newest_build_out_cef_dir(&target_dir.join(profile).join("build")) {
            return Some(found);
        }
    }
    None
}

/// Parses the `cef-dll-sys` version from `Cargo.lock` and returns its `+`-suffix
/// (e.g. `158.0.0+158.0.6` -> `158.0.6`).
fn lockfile_cef_version(lockfile: &Path) -> Option<String> {
    let text = fs::read_to_string(lockfile).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line == "[[package]]" {
            in_package = false;
            continue;
        }
        if line == r#"name = "cef-dll-sys""# {
            in_package = true;
            continue;
        }
        if in_package {
            if let Some(rest) = line.strip_prefix("version = ") {
                let version = rest.trim_matches('"');
                let cef_version = version.split_once('+').map(|(_, v)| v).unwrap_or(version);
                return Some(cef_version.to_string());
            }
        }
    }
    None
}

fn newest_build_out_cef_dir(build_dir: &Path) -> Option<PathBuf> {
    let platform_dir = format!("cef_{OS}_{ARCH}");
    let entries = fs::read_dir(build_dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("cef-dll-sys-") {
            continue;
        }
        let candidate = entry.path().join("out").join(&platform_dir);
        if !candidate.is_dir() {
            continue;
        }
        let modified = fs::metadata(&candidate)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let replace = best
            .as_ref()
            .is_none_or(|(best_time, _)| modified > *best_time);
        if replace {
            best = Some((modified, candidate));
        }
    }
    best.and_then(|(_, path)| path.canonicalize().ok())
}

/// Assembles the macOS `.app` bundle layout matching `cef::build_util::mac::bundle`.
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
pub fn bundle_mac(
    out_dir: &Path,
    binaries_dir: &Path,
    executable_name: &str,
    helper_name: &str,
    resources_dir: Option<&Path>,
    cef_dir: &Path,
    app_name: &str,
    identifier: &str,
    version: &str,
) -> anyhow::Result<PathBuf> {
    let info = BundleMeta {
        app_name,
        identifier,
        version,
    };
    let main_app_path = create_app(
        out_dir,
        executable_name,
        false,
        resources_dir,
        info,
        &binaries_dir.join(executable_name),
    )?;
    let framework_dst = main_app_path.join(FRAMEWORKS_PATH).join(FRAMEWORK);
    if fs::symlink_metadata(&framework_dst).is_ok() {
        fs::remove_dir_all(&framework_dst)
            .with_context(|| format!("could not remove {}", framework_dst.display()))?;
    }
    copy_dir_preserving_symlinks(&cef_dir.join(FRAMEWORK), &framework_dst)?;
    for suffix in HELPERS {
        let helper = format!("{executable_name} {suffix}");
        create_app(
            &main_app_path.join(FRAMEWORKS_PATH),
            &helper,
            true,
            None,
            info,
            &binaries_dir.join(helper_name),
        )?;
    }
    if let Some(resources_dir) = resources_dir {
        let mac_resources = resources_dir.join("mac");
        if mac_resources.is_dir() {
            let target_resources = main_app_path.join(RESOURCES_PATH);
            copy_dir_preserving_symlinks(&mac_resources, &target_resources)?;
        }
    }
    Ok(main_app_path)
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct BundleMeta<'a> {
    app_name: &'a str,
    identifier: &'a str,
    version: &'a str,
}

#[cfg(target_os = "macos")]
fn short_version(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(major), Some(minor), Some(patch)) => format!("{major}.{minor}.{patch}"),
        _ => core.to_string(),
    }
}

#[cfg(target_os = "macos")]
fn create_app(
    parent_dir: &Path,
    executable_name: &str,
    is_helper: bool,
    resources_dir: Option<&Path>,
    info: BundleMeta<'_>,
    bin: &Path,
) -> anyhow::Result<PathBuf> {
    let app_path = parent_dir.join(format!("{executable_name}.app"));
    for subdir in [EXEC_PATH, RESOURCES_PATH, FRAMEWORKS_PATH] {
        fs::create_dir_all(app_path.join(subdir))
            .with_context(|| format!("could not create {}", app_path.join(subdir).display()))?;
    }
    let icon_file = resources_dir.and_then(|dir| {
        let icon = format!("{executable_name}.icns");
        dir.join("mac").join(&icon).exists().then_some(icon)
    });
    write_info_plist(
        &app_path.join("Contents/Info.plist"),
        executable_name,
        info,
        is_helper,
        icon_file.as_deref(),
    )?;
    let executable_path = app_path.join(EXEC_PATH).join(executable_name);
    fs::copy(bin, &executable_path).with_context(|| {
        format!(
            "could not copy {} to {}",
            bin.display(),
            executable_path.display()
        )
    })?;
    Ok(app_path)
}

#[cfg(target_os = "macos")]
fn write_info_plist(
    path: &Path,
    executable_name: &str,
    info: BundleMeta<'_>,
    is_helper: bool,
    icon_file: Option<&str>,
) -> anyhow::Result<()> {
    let mut dict = plist::Dictionary::new();
    dict.insert("CFBundleName".into(), info.app_name.into());
    dict.insert("CFBundleIdentifier".into(), info.identifier.into());
    dict.insert("CFBundleDisplayName".into(), info.app_name.into());
    dict.insert("CFBundleDevelopmentRegion".into(), "en".into());
    dict.insert("CFBundleVersion".into(), info.version.into());
    dict.insert(
        "CFBundleShortVersionString".into(),
        short_version(info.version).into(),
    );
    dict.insert("CFBundleExecutable".into(), executable_name.into());
    dict.insert("CFBundleInfoDictionaryVersion".into(), "6.0".into());
    dict.insert("CFBundlePackageType".into(), "APPL".into());
    if let Some(icon_file) = icon_file {
        dict.insert("CFBundleIconFile".into(), icon_file.into());
    }
    dict.insert("CFBundleSignature".into(), "????".into());
    let mut env = plist::Dictionary::new();
    env.insert("MallocNanoZone".into(), "0".into());
    dict.insert("LSEnvironment".into(), plist::Value::Dictionary(env));
    dict.insert("LSFileQuarantineEnabled".into(), true.into());
    dict.insert("LSMinimumSystemVersion".into(), "11.0".into());
    if is_helper {
        dict.insert("LSUIElement".into(), "1".into());
    }
    dict.insert(
        "NSBluetoothAlwaysUsageDescription".into(),
        executable_name.into(),
    );
    dict.insert("NSSupportsAutomaticGraphicsSwitching".into(), true.into());
    dict.insert(
        "NSWebBrowserPublicKeyCredentialUsageDescription".into(),
        executable_name.into(),
    );
    dict.insert("NSCameraUsageDescription".into(), executable_name.into());
    dict.insert(
        "NSMicrophoneUsageDescription".into(),
        executable_name.into(),
    );
    plist::Value::Dictionary(dict)
        .to_file_xml(path)
        .with_context(|| format!("could not write {}", path.display()))
}

#[cfg(target_os = "macos")]
fn copy_dir_preserving_symlinks(src: &Path, dst: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("could not create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("could not read {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&from)
            .with_context(|| format!("could not stat {}", from.display()))?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            let target = fs::read_link(&from)
                .with_context(|| format!("could not read symlink {}", from.display()))?;
            if fs::symlink_metadata(&to).is_ok() {
                let _ = fs::remove_file(&to);
            }
            std::os::unix::fs::symlink(&target, &to).with_context(|| {
                format!(
                    "could not create symlink {} -> {}",
                    to.display(),
                    target.display()
                )
            })?;
        } else if file_type.is_dir() {
            copy_dir_preserving_symlinks(&from, &to)?;
        } else {
            fs::copy(&from, &to).with_context(|| {
                format!("could not copy {} to {}", from.display(), to.display())
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_lockfile(path: &Path, version: &str) {
        let content = format!(
            "[[package]]\nname = \"other\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"cef-dll-sys\"\nversion = \"{version}\"\n"
        );
        fs::write(path, content).unwrap();
    }

    #[test]
    fn cef_dir_prefers_versioned_env_subdirectory() {
        let root = crate::test_dir("cef_dir_versioned_env");
        let lock = root.join("Cargo.lock");
        write_lockfile(&lock, "158.0.0+158.0.6");
        let env_dir = root.join("cef-env");
        let versioned = env_dir.join("158.0.6").join(format!("cef_{OS}_{ARCH}"));
        fs::create_dir_all(&versioned).unwrap();

        let found = cef_dir_with(
            &root.join("target"),
            false,
            None,
            Some(env_dir.to_str().unwrap()),
            &lock,
        );
        assert_eq!(found.unwrap(), versioned.canonicalize().unwrap());
    }

    #[test]
    fn cef_dir_falls_back_to_direct_env_path() {
        let root = crate::test_dir("cef_dir_direct_env");
        let lock = root.join("Cargo.lock");
        write_lockfile(&lock, "158.0.0+158.0.6");
        let env_dir = root.join("direct-cef");
        fs::create_dir_all(&env_dir).unwrap();

        let found = cef_dir_with(
            &root.join("target"),
            false,
            None,
            Some(env_dir.to_str().unwrap()),
            &lock,
        );
        assert_eq!(found.unwrap(), env_dir.canonicalize().unwrap());
    }

    #[test]
    fn cef_dir_scans_target_build_dir_fallback() {
        let root = crate::test_dir("cef_dir_target_fallback");
        let lock = root.join("Cargo.lock");
        let target = root.join("target");
        let platform = format!("cef_{OS}_{ARCH}");
        let cef_out = target
            .join("debug/build/cef-dll-sys-abc123/out")
            .join(&platform);
        fs::create_dir_all(&cef_out).unwrap();

        let found = cef_dir_with(&target, false, None, None, &lock);
        assert_eq!(found.unwrap(), cef_out.canonicalize().unwrap());

        let found_from_release = cef_dir_with(&target, true, None, None, &lock);
        assert_eq!(found_from_release.unwrap(), cef_out.canonicalize().unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundle_mac_creates_main_app_helpers_framework_and_plists() {
        let root = crate::test_dir("bundle_mac_layout");
        let out_dir = root.join("out");
        let bin_dir = root.join("bin");
        let res_dir = root.join("resources");
        let cef_dir = root.join("cef");

        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(bin_dir.join("orbit-browser"), b"main-bin").unwrap();
        fs::write(bin_dir.join("orbit-browser_helper"), b"helper-bin").unwrap();

        fs::create_dir_all(res_dir.join("mac")).unwrap();
        fs::write(res_dir.join("mac/orbit-browser.icns"), b"icon-data").unwrap();

        let fw_src = cef_dir.join(FRAMEWORK);
        fs::create_dir_all(fw_src.join("Resources")).unwrap();
        fs::write(fw_src.join("Chromium Embedded Framework"), b"fw-bin").unwrap();
        std::os::unix::fs::symlink("Chromium Embedded Framework", fw_src.join("FrameworkLink"))
            .unwrap();

        let app = bundle_mac(
            &out_dir,
            &bin_dir,
            "orbit-browser",
            "orbit-browser_helper",
            Some(&res_dir),
            &cef_dir,
            "Sedna",
            "io.github.ashyh123.sedna",
            "0.3.11-rc.1",
        )
        .unwrap();

        assert_eq!(app, out_dir.join("orbit-browser.app"));
        assert_eq!(
            fs::read(app.join("Contents/MacOS/orbit-browser")).unwrap(),
            b"main-bin"
        );
        assert_eq!(
            fs::read(app.join("Contents/Resources/orbit-browser.icns")).unwrap(),
            b"icon-data"
        );

        let fw_dst = app.join("Contents/Frameworks").join(FRAMEWORK);
        assert_eq!(
            fs::read(fw_dst.join("Chromium Embedded Framework")).unwrap(),
            b"fw-bin"
        );
        assert_eq!(
            fs::read_link(fw_dst.join("FrameworkLink")).unwrap(),
            Path::new("Chromium Embedded Framework")
        );

        let main_plist = plist::Value::from_file(app.join("Contents/Info.plist"))
            .unwrap()
            .into_dictionary()
            .unwrap();
        assert_eq!(
            main_plist
                .get("CFBundleName")
                .and_then(plist::Value::as_string),
            Some("Sedna")
        );
        assert_eq!(
            main_plist
                .get("CFBundleIdentifier")
                .and_then(plist::Value::as_string),
            Some("io.github.ashyh123.sedna")
        );
        assert_eq!(
            main_plist
                .get("CFBundleVersion")
                .and_then(plist::Value::as_string),
            Some("0.3.11-rc.1")
        );
        assert_eq!(
            main_plist
                .get("CFBundleShortVersionString")
                .and_then(plist::Value::as_string),
            Some("0.3.11")
        );
        assert_eq!(
            main_plist
                .get("CFBundleIconFile")
                .and_then(plist::Value::as_string),
            Some("orbit-browser.icns")
        );
        assert_eq!(
            main_plist
                .get("LSMinimumSystemVersion")
                .and_then(plist::Value::as_string),
            Some("11.0")
        );
        assert!(main_plist.get("LSUIElement").is_none());
        assert_eq!(
            main_plist
                .get("LSEnvironment")
                .and_then(plist::Value::as_dictionary)
                .and_then(|d| d.get("MallocNanoZone"))
                .and_then(plist::Value::as_string),
            Some("0")
        );
        assert_eq!(
            main_plist
                .get("LSFileQuarantineEnabled")
                .and_then(plist::Value::as_boolean),
            Some(true)
        );
        assert_eq!(
            main_plist
                .get("NSSupportsAutomaticGraphicsSwitching")
                .and_then(plist::Value::as_boolean),
            Some(true)
        );

        for suffix in HELPERS {
            let helper = format!("orbit-browser {suffix}");
            let helper_app = app
                .join("Contents/Frameworks")
                .join(format!("{helper}.app"));
            assert_eq!(
                fs::read(helper_app.join("Contents/MacOS").join(&helper)).unwrap(),
                b"helper-bin"
            );
            let helper_plist = plist::Value::from_file(helper_app.join("Contents/Info.plist"))
                .unwrap()
                .into_dictionary()
                .unwrap();
            assert_eq!(
                helper_plist
                    .get("CFBundleExecutable")
                    .and_then(plist::Value::as_string),
                Some(helper.as_str())
            );
            assert_eq!(
                helper_plist
                    .get("LSUIElement")
                    .and_then(plist::Value::as_string),
                Some("1")
            );
            assert!(helper_plist.get("CFBundleIconFile").is_none());
        }
    }
}
