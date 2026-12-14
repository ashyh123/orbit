//! Building the binaries and laying out the `.app`.
//!
//! cef-rs's `build_bundle` only knows the dev profile, so this drives the
//! same pieces itself: `cargo build` for the chosen profile, then
//! `cef_bundle::bundle_mac` for the layout, then what that leaves out.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::Context;

use crate::{
    cef_bundle, cef_kind, icon, info_plist, notices, provisioning, sign, sparkle, telemetry,
    updates, AGENT_CLI, APP_NAME, EXECUTABLE, HELPER,
};

pub const CEF_FRAMEWORK: &str = "Chromium Embedded Framework.framework";

/// Read by `option_env!` in the app. Set only for a build that will be
/// signed, which is what lets it use the real Keychain.
const SIGNED_BUILD_VAR: &str = "ORBIT_SIGNED_RELEASE";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Profile {
    Dev,
    Preview,
    Release,
}

impl Profile {
    fn cargo_args(self) -> &'static [&'static str] {
        match self {
            Profile::Dev => &[],
            // A release builds exactly what Cargo.lock says, so what was
            // checked and recorded is what ships.
            Profile::Preview | Profile::Release => &["--release", "--locked"],
        }
    }

    fn binaries(self, target: &Path) -> PathBuf {
        target.join(match self {
            Profile::Dev => "debug",
            Profile::Preview | Profile::Release => "release",
        })
    }

    fn bundle_dir(self, target: &Path) -> PathBuf {
        target.join(match self {
            Profile::Dev => "bundle",
            Profile::Preview => "preview",
            Profile::Release => "release-bundle",
        })
    }

    /// The dev bundle keeps the executable's name, which scripts and `just
    /// run` know it by. A release gets the name Finder shows.
    pub fn app_path(self, target: &Path) -> PathBuf {
        let name = match self {
            Profile::Dev => EXECUTABLE,
            Profile::Preview => "Sedna Preview",
            Profile::Release => APP_NAME,
        };
        self.bundle_dir(target).join(format!("{name}.app"))
    }
}

/// Who a build is to be signed by, which decides whether it gets what only
/// official releases have: the PostHog key and the update feed. Both name
/// the team whose releases they are for, so a fork signing with its own
/// Developer ID neither reports into our project nor takes our updates.
#[derive(Debug, PartialEq)]
pub enum Signing {
    Unsigned,
    Team(String),
    /// Signed, by an identity whose team could not be read.
    Unknown,
}

impl Signing {
    /// From `ORBIT_SIGN_IDENTITY`: the team in brackets at the end of the
    /// name, or for a certificate's SHA-1, the one the Keychain lists for it.
    pub fn of(signed: bool, identity: Option<&str>) -> Self {
        let Some(identity) = identity.filter(|_| signed) else {
            return Signing::Unsigned;
        };
        let named = provisioning::identity_team(identity).map(str::to_string);
        match named.or_else(|| team_of_hash(identity, &keychain_identities())) {
            Some(team) => Signing::Team(team),
            None => Signing::Unknown,
        }
    }

    /// Why a build signed so may not have what is for `team_id`, or None
    /// when it may.
    pub fn refusal(&self, team_id: &str) -> Option<String> {
        match self {
            Signing::Unsigned => Some("only a signed release has it".into()),
            Signing::Team(team) if team == team_id => None,
            Signing::Team(team) => Some(format!(
                "this release is signed by team {team}, and it is for team {team_id}'s"
            )),
            Signing::Unknown => Some(format!(
                "could not tell the team of {}; give its full name, ending in (TEAMID)",
                sign::IDENTITY_VAR
            )),
        }
    }
}

/// What `security find-identity -v -p codesigning` lists, or nothing.
fn keychain_identities() -> String {
    sign::find_identities().unwrap_or_default()
}

/// The team of the identity whose SHA-1 is `hash`, from lines like
/// `  1) 0123…CDEF "Developer ID Application: Name (ABCDE12345)"`.
fn team_of_hash(hash: &str, listing: &str) -> Option<String> {
    let hash = hash.trim();
    if hash.len() != 40 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    sign::identities(listing)
        .into_iter()
        .find_map(|(listed, name)| {
            listed
                .eq_ignore_ascii_case(hash)
                .then(|| provisioning::identity_team(name))
                .flatten()
                .map(str::to_string)
        })
}

fn finish_layout(
    app: &Path,
    binaries: &Path,
    signed: bool,
    embedded: Option<&updates::UpdateConfig>,
    cef_dir_path: Option<&Path>,
    sparkle_license: Option<&Path>,
    incremental: bool,
) -> anyhow::Result<(PathBuf, cef_kind::CefKind)> {
    add_agent_cli(app, binaries)?;
    info_plist::apply(app, signed, embedded)?;
    let framework = app.join("Contents/Frameworks").join(CEF_FRAMEWORK);
    notices::write(
        app,
        &framework,
        cef_dir_path,
        sparkle_license,
        signed,
        incremental,
    )?;
    let kind = cef_kind::read(&framework)?;
    println!("CEF: {kind}");
    Ok((framework, kind))
}

/// Builds and lays out a bundle. A release is left unsigned: the caller signs
/// it, once nothing in it changes any more. `allow_stock_cef` lets a signed
/// release have stock CEF, see [`cef_kind::check_release`]. When `no_build` is
/// `true` (only valid for [`Profile::Dev`]), `cargo build` is skipped and the
/// pre-built binaries under `profile.binaries(target)` are validated instead.
pub fn assemble(
    profile: Profile,
    signed: bool,
    allow_stock_cef: bool,
    no_build: bool,
    target: &Path,
) -> anyhow::Result<PathBuf> {
    let identity = std::env::var(sign::IDENTITY_VAR).ok();
    let signing = Signing::of(signed, identity.as_deref().filter(|id| !id.is_empty()));
    if no_build {
        anyhow::ensure!(
            profile == Profile::Dev,
            "--no-build is only supported for the dev profile"
        );
        ensure_binaries_exist(&profile.binaries(target))?;
    } else {
        build_binaries(profile, signed, &signing)?;
    }
    let resources = match (icon::build(target), profile) {
        (Ok(resources), _) => Some(resources),
        (Err(error), Profile::Preview | Profile::Release) => {
            return Err(error.context("a release needs its icon"));
        }
        (Err(error), Profile::Dev) => {
            eprintln!("building without an icon: {error:#}");
            None
        }
    };

    let out_dir = profile.bundle_dir(target);
    let release = profile != Profile::Dev;
    let cef_dir_path = cef_bundle::cef_dir(target, release);
    let embedded = updates::for_build(updates::configured()?, &signing);
    let dev_incremental = profile == Profile::Dev && !signed && embedded.is_none();
    let stamp =
        dev_incremental.then(|| dev_bundle_stamp(cef_dir_path.as_deref(), resources.as_deref()));
    let app_candidate = out_dir.join(format!("{EXECUTABLE}.app"));
    let can_in_place = stamp.as_deref().is_some_and(|expected| {
        app_candidate
            .join("Contents/Frameworks")
            .join(CEF_FRAMEWORK)
            .exists()
            && app_candidate
                .join("Contents/MacOS")
                .join(EXECUTABLE)
                .is_file()
            && fs::read_to_string(app_candidate.join("Contents/.dev-bundle-stamp"))
                .ok()
                .as_deref()
                == Some(expected)
    });

    if can_in_place {
        let app = app_candidate;
        let binaries = profile.binaries(target);
        let main_from = binaries.join(EXECUTABLE);
        let main_to = app.join("Contents/MacOS").join(EXECUTABLE);
        replace_binary(&main_from, &main_to)?;
        update_helper_executables(&app, &binaries.join(HELPER))?;
        finish_layout(
            &app,
            &binaries,
            signed,
            embedded.as_ref(),
            cef_dir_path.as_deref(),
            None,
            true,
        )?;
        info_plist::name_helpers(&app, crate::IDENTIFIER)?;
        return Ok(app);
    }

    for stale in [app_candidate, profile.app_path(target)] {
        remove_dir_if_present(&stale)?;
    }
    fs::create_dir_all(&out_dir)?;
    let binaries = profile.binaries(target);
    let app = lay_out(
        &out_dir,
        &binaries,
        resources,
        cef_dir_path.as_deref(),
        target,
        release,
    )?;
    let sparkle_license = match embedded {
        Some(_) => Some(sparkle::embed(&app, target)?.join("LICENSE")),
        None => None,
    };
    let (framework, kind) = finish_layout(
        &app,
        &binaries,
        signed,
        embedded.as_ref(),
        cef_dir_path.as_deref(),
        sparkle_license.as_deref(),
        false,
    )?;
    if profile == Profile::Preview {
        info_plist::configure_preview(&app)?;
    } else {
        info_plist::name_helpers(&app, crate::IDENTIFIER)?;
    }
    if profile == Profile::Dev {
        if let Some(stamp) = stamp {
            fs::write(app.join("Contents/.dev-bundle-stamp"), stamp)?;
        }
        return Ok(app);
    }
    if let Some(warning) = cef_kind::check_release(&kind, signed, allow_stock_cef)? {
        eprintln!("{warning}");
    }
    version_framework(&framework)?;
    let renamed = profile.app_path(target);
    fs::rename(&app, &renamed)?;
    Ok(renamed)
}

/// Replaces a Mach-O executable at `to` with a fresh inode by copying `from`
/// to a sibling staging file and atomically renaming it into place.
///
/// Overwriting a Mach-O binary in place reuses its vnode, which can leave Apple
/// Silicon's kernel code-signature cache stale and cause `SIGKILL` on
/// incremental bundles.
fn replace_binary(from: &Path, to: &Path) -> anyhow::Result<()> {
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parent = to
        .parent()
        .with_context(|| format!("{} has no parent directory", to.display()))?;
    let name = to.file_name().and_then(|n| n.to_str()).unwrap_or("binary");
    let seq = NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp.{}.{seq}", std::process::id()));
    if let Err(error) = fs::copy(from, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(error)
            .with_context(|| format!("could not copy {} to {}", from.display(), to.display()));
    }
    if let Err(error) = fs::rename(&tmp, to) {
        let _ = fs::remove_file(&tmp);
        return Err(error).with_context(|| {
            format!("could not replace {} with {}", to.display(), from.display())
        });
    }
    Ok(())
}

/// Puts `sedna` beside the main executable. It is signed with the rest, as
/// plain code under the hardened runtime (see `sign.rs`).
fn add_agent_cli(app: &Path, binaries: &Path) -> anyhow::Result<()> {
    let from = binaries.join(AGENT_CLI);
    let to = app.join("Contents/MacOS").join(AGENT_CLI);
    replace_binary(&from, &to)
}

fn dev_bundle_stamp(cef_dir: Option<&Path>, resources: Option<&Path>) -> String {
    let cef = cef_dir.map(|p| p.display().to_string()).unwrap_or_default();
    let icon_mtime = resources
        .and_then(|res| fs::metadata(res.join(format!("mac/{EXECUTABLE}.icns"))).ok())
        .and_then(|meta| meta.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| format!("{}.{:09}", d.as_secs(), d.subsec_nanos()))
        .unwrap_or_else(|| "none".to_string());
    format!("v={}\ncef={cef}\nicon={icon_mtime}\n", crate::VERSION)
}

fn helper_executable_name(helper_app: &Path) -> Option<String> {
    let plist = helper_app.join("Contents/Info.plist");
    plist::Value::from_file(plist)
        .ok()?
        .as_dictionary()?
        .get("CFBundleExecutable")?
        .as_string()
        .map(str::to_string)
}

fn update_helper_executables(app: &Path, helper_bin: &Path) -> anyhow::Result<()> {
    let frameworks = app.join("Contents/Frameworks");
    for entry in fs::read_dir(&frameworks)
        .with_context(|| format!("could not read {}", frameworks.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !path.is_dir() || !name.ends_with(".app") || !name.contains("Helper") {
            continue;
        }
        let macos = path.join("Contents/MacOS");
        if !macos.is_dir() {
            continue;
        }
        if let Some(exe) = helper_executable_name(&path) {
            let dest = macos.join(&exe);
            replace_binary(helper_bin, &dest)?;
        } else {
            let mut targets = Vec::new();
            for file_entry in fs::read_dir(&macos)? {
                let file_entry = file_entry?;
                if file_entry.file_type()?.is_file() {
                    targets.push(file_entry.path());
                }
            }
            for dest in targets {
                replace_binary(helper_bin, &dest)?;
            }
        }
    }
    Ok(())
}

fn ensure_binaries_exist(binaries_dir: &Path) -> anyhow::Result<()> {
    for bin in [EXECUTABLE, HELPER, AGENT_CLI] {
        let path = binaries_dir.join(bin);
        if !path.is_file() {
            anyhow::bail!(
                "missing pre-built binary {}; run `cargo build --workspace --bins` first",
                path.display()
            );
        }
    }
    Ok(())
}

fn build_binaries(profile: Profile, signed: bool, signing: &Signing) -> anyhow::Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(crate::workspace_root())
        .arg("build")
        .args(profile.cargo_args())
        .args(["--bin", EXECUTABLE, "--bin", HELPER, "--bin", AGENT_CLI]);
    if profile == Profile::Preview {
        command.env("ORBIT_LOCAL_PREVIEW", "1");
    } else {
        command.env_remove("ORBIT_LOCAL_PREVIEW");
    }
    if signed {
        command.env(SIGNED_BUILD_VAR, "1");
    } else {
        command.env_remove(SIGNED_BUILD_VAR);
    }
    match telemetry::for_build(telemetry::configured()?, signing) {
        Some(config) => {
            command.env(telemetry::KEY_VAR, config.key);
            command.env(telemetry::HOST_VAR, config.host);
        }
        None => {
            command.env_remove(telemetry::KEY_VAR);
            command.env_remove(telemetry::HOST_VAR);
        }
    }
    let status = command.status().context("could not start cargo")?;
    anyhow::ensure!(status.success(), "cargo build failed");
    Ok(())
}

#[cfg(target_os = "macos")]
fn lay_out(
    out_dir: &Path,
    binaries: &Path,
    resources: Option<PathBuf>,
    cef_dir_path: Option<&Path>,
    target: &Path,
    release: bool,
) -> anyhow::Result<PathBuf> {
    let resolved;
    let cef_dir = match cef_dir_path {
        Some(path) => path,
        None => {
            resolved = cef_bundle::cef_dir(target, release).context(
                "could not locate CEF distribution (set CEF_PATH or ensure cef-dll-sys downloaded CEF)",
            )?;
            &resolved
        }
    };
    cef_bundle::bundle_mac(
        out_dir,
        binaries,
        EXECUTABLE,
        HELPER,
        resources.as_deref(),
        cef_dir,
        APP_NAME,
        crate::IDENTIFIER,
        crate::VERSION,
    )
}

#[cfg(not(target_os = "macos"))]
fn lay_out(
    _: &Path,
    _: &Path,
    _: Option<PathBuf>,
    _: Option<&Path>,
    _: &Path,
    _: bool,
) -> anyhow::Result<PathBuf> {
    anyhow::bail!("macOS bundle layout is only supported on macOS")
}

fn remove_dir_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// CEF ships a flat framework, and current Xcode's codesign wants the
/// versioned layout with relative symlinks. CEF's own CMake macro does this
/// same conversion when it builds an app.
pub fn version_framework(framework: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let versions = framework.join("Versions");
    if versions.exists() {
        return Ok(());
    }
    let payload = versions.join("A");
    fs::create_dir_all(&payload)?;
    for entry in fs::read_dir(framework)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "Versions" {
            continue;
        }
        fs::rename(entry.path(), payload.join(&name))?;
        // A signature belongs inside the version, a link to it at the root
        // would be unsealed content.
        if name != "_CodeSignature" {
            symlink(Path::new("Versions/A").join(&name), framework.join(&name))?;
        }
    }
    symlink("A", versions.join("Current"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_profile_has_its_own_place() {
        let target = Path::new("/t");
        assert_eq!(
            Profile::Dev.app_path(target),
            Path::new("/t/bundle/orbit-browser.app")
        );
        assert_eq!(
            Profile::Release.app_path(target),
            Path::new("/t/release-bundle/Sedna.app")
        );
        assert_eq!(
            Profile::Preview.app_path(target),
            Path::new("/t/preview/Sedna Preview.app")
        );
        assert_eq!(Profile::Dev.binaries(target), Path::new("/t/debug"));
        assert_eq!(Profile::Release.binaries(target), Path::new("/t/release"));
    }

    #[test]
    fn only_the_official_team_gets_the_official_keys() {
        let ours = "Developer ID Application: Sedna (TEAM123456)";
        let fork = "Developer ID Application: Someone Else (ABCDE12345)";
        assert_eq!(Signing::of(true, Some(ours)).refusal("TEAM123456"), None);
        let refused = Signing::of(true, Some(fork)).refusal("TEAM123456").unwrap();
        assert!(refused.contains("ABCDE12345"), "{refused}");
        assert_eq!(Signing::of(false, Some(ours)), Signing::Unsigned);
        assert!(Signing::Unsigned.refusal("TEAM123456").is_some());
        assert!(Signing::Unknown.refusal("TEAM123456").is_some());
    }

    #[test]
    fn a_certificates_hash_finds_its_team_in_the_keychain() {
        let hash = "0123456789ABCDEF0123456789ABCDEF01234567";
        let listing = format!(
            "  1) FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF \"Apple Development: Me (ZZZZZZZZZZ)\"\n  \
             2) {hash} \"Developer ID Application: Sedna (TEAM123456)\"\n     \
             2 valid identities found\n"
        );
        assert_eq!(
            team_of_hash(&hash.to_lowercase(), &listing).as_deref(),
            Some("TEAM123456")
        );
        assert_eq!(
            team_of_hash("Developer ID Application: Sedna", &listing),
            None
        );
        assert_eq!(team_of_hash(&"1".repeat(40), &listing), None);
    }

    #[test]
    fn a_flat_framework_gets_the_versioned_layout() {
        let dir = crate::test_dir("version_framework");
        let framework = dir.join(CEF_FRAMEWORK);
        fs::create_dir_all(framework.join("Libraries")).unwrap();
        fs::create_dir_all(framework.join("Resources")).unwrap();
        fs::create_dir_all(framework.join("_CodeSignature")).unwrap();
        fs::write(framework.join("Chromium Embedded Framework"), "binary").unwrap();
        fs::write(framework.join("Libraries/libEGL.dylib"), "library").unwrap();

        version_framework(&framework).unwrap();

        assert!(framework
            .join("Versions/A/Libraries/libEGL.dylib")
            .is_file());
        assert!(framework.join("Versions/A/_CodeSignature").is_dir());
        assert_eq!(
            fs::read_link(framework.join("Versions/Current")).unwrap(),
            Path::new("A")
        );
        assert_eq!(
            fs::read_link(framework.join("Libraries")).unwrap(),
            Path::new("Versions/A/Libraries")
        );
        assert_eq!(
            fs::read_to_string(framework.join("Chromium Embedded Framework")).unwrap(),
            "binary"
        );
        assert!(!framework.join("_CodeSignature").exists());
    }

    #[test]
    fn versioning_twice_changes_nothing() {
        let dir = crate::test_dir("version_framework_twice");
        let framework = dir.join(CEF_FRAMEWORK);
        fs::create_dir_all(framework.join("Resources")).unwrap();
        version_framework(&framework).unwrap();
        version_framework(&framework).unwrap();
        assert!(framework.join("Versions/A/Resources").is_dir());
        assert!(!framework.join("Versions/A/Versions").exists());
    }

    #[test]
    fn no_build_requires_all_binaries_to_exist() {
        let dir = crate::test_dir("ensure_binaries_exist");
        let err = ensure_binaries_exist(&dir).unwrap_err().to_string();
        assert!(err.contains(EXECUTABLE), "{err}");
        assert!(err.contains("cargo build --workspace --bins"), "{err}");

        fs::write(dir.join(EXECUTABLE), "").unwrap();
        fs::write(dir.join(HELPER), "").unwrap();
        let err = ensure_binaries_exist(&dir).unwrap_err().to_string();
        assert!(err.contains(AGENT_CLI), "{err}");
        assert!(err.contains("cargo build --workspace --bins"), "{err}");

        fs::write(dir.join(AGENT_CLI), "").unwrap();
        ensure_binaries_exist(&dir).unwrap();
    }

    #[test]
    fn in_place_helper_update_replaces_every_helper_executable() {
        let dir = crate::test_dir("in_place_helper_update");
        let app = dir.join(format!("{EXECUTABLE}.app"));
        let frameworks = app.join("Contents/Frameworks");

        let cef_sentinel = frameworks.join(CEF_FRAMEWORK).join("sentinel");
        fs::create_dir_all(cef_sentinel.parent().unwrap()).unwrap();
        fs::write(&cef_sentinel, b"cef-data").unwrap();

        for (bundle_name, exe_name, write_plist) in [
            ("orbit-browser Helper.app", "orbit-browser Helper", true),
            (
                "orbit-browser Helper (GPU).app",
                "orbit-browser Helper (GPU)",
                true,
            ),
            (
                "orbit-browser Helper (Renderer).app",
                "orbit-browser Helper (Renderer)",
                false,
            ),
        ] {
            let bundle = frameworks.join(bundle_name);
            fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
            fs::write(bundle.join("Contents/MacOS").join(exe_name), b"old").unwrap();
            if write_plist {
                let mut info = plist::Dictionary::new();
                info.insert("CFBundleExecutable".into(), exe_name.into());
                plist::Value::Dictionary(info)
                    .to_file_xml(bundle.join("Contents/Info.plist"))
                    .unwrap();
            }
        }

        let other = frameworks.join("Other.app/Contents/MacOS/Other");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, b"keep").unwrap();

        let new_helper = dir.join(HELPER);
        fs::write(&new_helper, b"new-helper-binary").unwrap();

        update_helper_executables(&app, &new_helper).unwrap();

        for (bundle_name, exe_name) in [
            ("orbit-browser Helper.app", "orbit-browser Helper"),
            (
                "orbit-browser Helper (GPU).app",
                "orbit-browser Helper (GPU)",
            ),
            (
                "orbit-browser Helper (Renderer).app",
                "orbit-browser Helper (Renderer)",
            ),
        ] {
            let actual = fs::read(
                frameworks
                    .join(bundle_name)
                    .join("Contents/MacOS")
                    .join(exe_name),
            )
            .unwrap();
            assert_eq!(actual, b"new-helper-binary", "{bundle_name}");
        }
        assert_eq!(fs::read(&other).unwrap(), b"keep");
        assert_eq!(fs::read(&cef_sentinel).unwrap(), b"cef-data");
    }

    #[test]
    fn replace_binary_replaces_inode_cleanly_on_overwrite() {
        use std::os::unix::fs::MetadataExt;

        let dir = crate::test_dir("replace_binary_inode");
        let src = dir.join("src-bin");
        let dest = dir.join("dest-bin");

        fs::write(&src, b"v1").unwrap();
        replace_binary(&src, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"v1");
        let first_ino = fs::metadata(&dest).unwrap().ino();

        fs::write(&src, b"v2-updated").unwrap();
        replace_binary(&src, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"v2-updated");
        let second_ino = fs::metadata(&dest).unwrap().ino();
        assert_ne!(
            first_ino, second_ino,
            "overwriting a binary must allocate a fresh inode so vnode signature caches stay valid"
        );

        let leftover_temps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover_temps.is_empty(), "{leftover_temps:?}");
    }
}
