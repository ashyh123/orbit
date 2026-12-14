//! Task runner that assembles, signs and installs the macOS `.app` bundle.
//!
//! CEF looks for `Chromium Embedded Framework.framework` under
//! `.app/Contents/Frameworks/` and launches its child processes as
//! `<name> Helper.app`. A bare executable built by `cargo run` therefore cannot
//! start. Everything here runs on a Mac; docs/release.md says how it fits
//! together.

#[cfg(target_os = "macos")]
mod bundle;
mod bundle_linux;
mod bundle_windows;
mod cef_bundle;
#[cfg(target_os = "macos")]
mod cef_kind;
#[cfg(target_os = "macos")]
mod cmd;
#[cfg(target_os = "macos")]
mod dmg;
#[cfg(target_os = "macos")]
mod dsym;
#[cfg(target_os = "macos")]
mod icon;
#[cfg(target_os = "macos")]
mod info_plist;
#[cfg(target_os = "macos")]
mod install;
#[cfg(target_os = "macos")]
mod notarize;
#[cfg(target_os = "macos")]
mod notices;
#[cfg(target_os = "macos")]
mod preflight;
#[cfg(target_os = "macos")]
mod provisioning;
#[cfg(target_os = "macos")]
mod publish;
#[cfg(target_os = "macos")]
mod releases;
#[cfg(target_os = "macos")]
mod sign;
#[cfg(target_os = "macos")]
mod sparkle;
#[cfg(target_os = "macos")]
mod telemetry;
#[cfg(target_os = "macos")]
mod updates;

use std::path::{Path, PathBuf};

use anyhow::bail;
#[cfg(target_os = "macos")]
use anyhow::Context;

#[cfg(target_os = "macos")]
use bundle::Profile;
#[cfg(target_os = "macos")]
use sign::Signer;

#[cfg(target_os = "macos")]
const ALLOW_STOCK_FLAG: &str = cef_kind::ALLOW_STOCK_FLAG;
#[cfg(not(target_os = "macos"))]
const ALLOW_STOCK_FLAG: &str = "--allow-stock-cef";

/// Builds, tags or publishes without a preflight mark (see `preflight.rs`).
const SKIP_PREFLIGHT: &str = "--skip-preflight";

/// The executable, which CEF also derives the helper names from.
pub const EXECUTABLE: &str = "orbit-browser";
pub const HELPER: &str = "orbit-browser_helper";
/// `sedna`, which agents run to reach the browser (`crates/orbit-agent`). It
/// sits beside the main executable, in `Contents/MacOS` on macOS or the
/// flat bundle directory on Linux and Windows.
pub const AGENT_CLI: &str = "sedna";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const APP_NAME: &str = "Sedna";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const IDENTIFIER: &str = "io.github.ashyh123.sedna";
/// The workspace version, which the app shares.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
usage: cargo run -p xtask -- [task]

  bundle [--no-build]  build the dev profile into target/bundle (the default);
                       --no-build assembles from already-built binaries
  preview              build a local ad-hoc macOS preview with its own profile
  preflight            on a clean tree: fmt, clippy, tests, bundle, smoke
                       test and agent checks, then mark HEAD as passed
  release [--signed] [--allow-stock-cef] [--skip-preflight]
                       build the release profile into target/release-bundle;
                       refuses a HEAD that has not passed preflight, and a
                       signed one refuses stock CEF unless allowed
  tag [--skip-preflight]
                       tag HEAD as vVERSION once it has passed preflight;
                       pushes nothing
  sign [--ad-hoc] [APP]
                       sign a bundle inside-out with ORBIT_SIGN_IDENTITY
  notarize [APP]       send a signed bundle to Apple, staple it, zip it, and
                       make a signed and notarized disk image of it
  publish [--skip-smoke] [--offline] [--skip-preflight]
                       check, build, sign, smoke test, notarize, keep the
                       dSYMs and generate the feed in ORBIT_RELEASES_DIR, then
                       say what to upload. Uploads nothing itself. --offline
                       skips comparing the version with the live feed.
  install [APP]        copy a release bundle to /Applications
  sparkle              fetch the pinned Sparkle and print where its tools are

APP defaults to the release bundle. See docs/release.md.";

#[derive(Debug, PartialEq)]
enum Task {
    Preview,
    Bundle {
        no_build: bool,
    },
    Preflight,
    Release {
        signed: bool,
        allow_stock_cef: bool,
        skip_preflight: bool,
    },
    Tag {
        skip_preflight: bool,
    },
    Sign {
        ad_hoc: bool,
        app: Option<PathBuf>,
    },
    Notarize {
        app: Option<PathBuf>,
    },
    Publish {
        skip_smoke: bool,
        offline: bool,
        skip_preflight: bool,
    },
    Install {
        app: Option<PathBuf>,
    },
    Sparkle,
}

fn parse(args: &[String]) -> anyhow::Result<Task> {
    let mut args = args.iter().map(String::as_str);
    let task = args.next().unwrap_or("bundle");
    let (flags, paths): (Vec<&str>, Vec<&str>) = args.partition(|arg| arg.starts_with("--"));
    let app = match paths.as_slice() {
        [] => None,
        [path] => Some(PathBuf::from(path)),
        _ => bail!("too many arguments\n\n{USAGE}"),
    };
    let allow_flags = |allowed: &[&str]| -> anyhow::Result<()> {
        match flags.iter().find(|flag| !allowed.contains(flag)) {
            Some(flag) => bail!("{task} does not take {flag}\n\n{USAGE}"),
            None => Ok(()),
        }
    };
    let no_path = || -> anyhow::Result<()> {
        match &app {
            Some(path) => bail!("{task} does not take {}\n\n{USAGE}", path.display()),
            None => Ok(()),
        }
    };
    match task {
        "preview" => {
            allow_flags(&[])?;
            no_path()?;
            Ok(Task::Preview)
        }
        "bundle" => {
            allow_flags(&["--no-build"])?;
            no_path()?;
            Ok(Task::Bundle {
                no_build: flags.contains(&"--no-build"),
            })
        }
        "preflight" => {
            allow_flags(&[])?;
            no_path()?;
            Ok(Task::Preflight)
        }
        "release" => {
            allow_flags(&["--signed", ALLOW_STOCK_FLAG, SKIP_PREFLIGHT])?;
            no_path()?;
            Ok(Task::Release {
                signed: flags.contains(&"--signed"),
                allow_stock_cef: flags.contains(&ALLOW_STOCK_FLAG),
                skip_preflight: flags.contains(&SKIP_PREFLIGHT),
            })
        }
        "tag" => {
            allow_flags(&[SKIP_PREFLIGHT])?;
            no_path()?;
            Ok(Task::Tag {
                skip_preflight: flags.contains(&SKIP_PREFLIGHT),
            })
        }
        "sign" => {
            allow_flags(&["--ad-hoc"])?;
            Ok(Task::Sign {
                ad_hoc: flags.contains(&"--ad-hoc"),
                app,
            })
        }
        "notarize" => {
            allow_flags(&[])?;
            Ok(Task::Notarize { app })
        }
        "publish" => {
            allow_flags(&["--skip-smoke", "--offline", SKIP_PREFLIGHT])?;
            no_path()?;
            Ok(Task::Publish {
                skip_smoke: flags.contains(&"--skip-smoke"),
                offline: flags.contains(&"--offline"),
                skip_preflight: flags.contains(&SKIP_PREFLIGHT),
            })
        }
        "install" => {
            allow_flags(&[])?;
            Ok(Task::Install { app })
        }
        "sparkle" => {
            allow_flags(&[])?;
            no_path()?;
            Ok(Task::Sparkle)
        }
        other => bail!("unknown task {other}\n\n{USAGE}"),
    }
}

/// The repository, whichever directory the task was started from.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits inside the workspace")
        .to_path_buf()
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("target"))
}

#[cfg(target_os = "macos")]
fn existing_app(app: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let app = app.unwrap_or_else(|| Profile::Release.app_path(&target_dir()));
    if !app.join("Contents/Info.plist").is_file() {
        bail!(
            "{} is not a bundle; run `cargo run -p xtask -- release` first",
            app.display()
        );
    }
    Ok(app)
}

/// The checked provisioning profile, for a Developer ID signature when
/// `ORBIT_PROVISIONING_PROFILE` names one. Without it nothing changes.
#[cfg(target_os = "macos")]
fn provisioning_for(
    signer: &Signer,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Option<provisioning::Profile>> {
    let path = env(provisioning::PROFILE_VAR);
    let Signer::DeveloperId(identity) = signer else {
        if path.is_some() {
            eprintln!(
                "{} is ignored: an ad-hoc signature cannot carry a provisioning profile",
                provisioning::PROFILE_VAR
            );
        }
        return Ok(None);
    };
    let profile = provisioning::configured(path, identity)?;
    if let Some(profile) = &profile {
        println!("Provisioning profile: {}", profile.describe());
    }
    Ok(profile)
}

#[cfg(target_os = "macos")]
fn sign_bundle(
    app: &Path,
    signer: &Signer,
    profile: Option<&provisioning::Profile>,
) -> anyhow::Result<()> {
    let app_entitlements = profile.map(|profile| profile.install(app)).transpose()?;
    sign::sign(app, signer, app_entitlements.as_deref())
}

/// Builds and signs a release bundle, and returns where it is.
#[cfg(target_os = "macos")]
fn release(
    signed: bool,
    allow_stock_cef: bool,
    env: &impl Fn(&str) -> Option<String>,
    target: &Path,
) -> anyhow::Result<PathBuf> {
    // Fails before the long build rather than after it.
    let signer = sign::signer(!signed, env(sign::IDENTITY_VAR))?;
    let profile = provisioning_for(&signer, env)?;
    let app = bundle::assemble(Profile::Release, signed, allow_stock_cef, false, target)?;
    sign_bundle(&app, &signer, profile.as_ref())?;
    Ok(app)
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let target = target_dir();

    #[cfg(target_os = "macos")]
    {
        let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        match parse(&args)? {
            Task::Bundle { no_build } => {
                let app = bundle::assemble(Profile::Dev, false, false, no_build, &target)?;
                println!("{}", app.display());
            }
            Task::Preview => {
                let app = bundle::assemble(Profile::Preview, false, false, false, &target)?;
                sign_bundle(&app, &Signer::AdHoc, None)?;
                println!("{}", app.display());
            }
            Task::Preflight => preflight::run(&workspace_root(), &target)?,
            Task::Release {
                signed,
                allow_stock_cef,
                skip_preflight,
            } => {
                preflight::require(&workspace_root(), &target, skip_preflight)?;
                let app = release(signed, allow_stock_cef, &env, &target)?;
                println!("{}", app.display());
            }
            Task::Tag { skip_preflight } => {
                let tag = preflight::tag(&workspace_root(), &target, VERSION, skip_preflight)?;
                println!("tagged {tag}; push it with `git push origin {tag}`");
            }
            Task::Sign { ad_hoc, app } => {
                let signer = sign::signer(ad_hoc, env(sign::IDENTITY_VAR))?;
                let profile = provisioning_for(&signer, &env)?;
                let app = existing_app(app)?;
                info_plist::check_signature_kind(&app, !ad_hoc)?;
                sign_bundle(&app, &signer, profile.as_ref())?;
            }
            Task::Notarize { app } => {
                let credentials = notarize::credentials(env)?;
                let Signer::DeveloperId(identity) = sign::signer(false, env(sign::IDENTITY_VAR))?
                else {
                    bail!("the disk image needs a Developer ID signature");
                };
                let app = existing_app(app)?;
                info_plist::check_signature_kind(&app, true)?;
                let scratch = target.join("release-bundle");
                let out = target.join("updates");
                let archive = notarize::notarize(&app, &credentials, &scratch, &out)?;
                println!("{}", archive.display());
                let image = dmg::build(&app, &identity, &credentials, &scratch, &out)?;
                println!("{}", image.display());
            }
            Task::Publish {
                skip_smoke,
                offline,
                skip_preflight,
            } => {
                preflight::require(&workspace_root(), &target, skip_preflight)?;
                publish::publish(skip_smoke, offline, &env, &target)?
            }
            Task::Install { app } => {
                let installed = install::install(&existing_app(app)?)
                    .context("could not install the bundle")?;
                println!("{}", installed.display());
            }
            Task::Sparkle => println!("{}", sparkle::fetch(&target)?.join("bin").display()),
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        match parse(&args)? {
            Task::Bundle { no_build } => {
                let out = bundle_linux::assemble(false, no_build, &target)?;
                println!("{}", out.display());
            }
            Task::Release { signed, .. } => {
                if signed {
                    bail!("`xtask release --signed` is only supported on macOS");
                }
                let out = bundle_linux::assemble(true, false, &target)?;
                println!("{}", out.display());
            }
            Task::Preview
            | Task::Preflight
            | Task::Tag { .. }
            | Task::Sign { .. }
            | Task::Notarize { .. }
            | Task::Publish { .. }
            | Task::Install { .. }
            | Task::Sparkle => {
                bail!("macOS-only subcommands (preflight, tag, sign, notarize, publish, install, sparkle) are not supported on Linux");
            }
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        match parse(&args)? {
            Task::Bundle { no_build } => {
                let out = bundle_windows::assemble(false, no_build, &target)?;
                println!("{}", out.display());
            }
            Task::Release { signed, .. } => {
                if signed {
                    bail!("`xtask release --signed` is only supported on macOS");
                }
                let out = bundle_windows::assemble(true, false, &target)?;
                println!("{}", out.display());
            }
            Task::Preview
            | Task::Preflight
            | Task::Tag { .. }
            | Task::Sign { .. }
            | Task::Notarize { .. }
            | Task::Publish { .. }
            | Task::Install { .. }
            | Task::Sparkle => {
                bail!("macOS-only subcommands (preflight, tag, sign, notarize, publish, install, sparkle) are not supported on Windows");
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (args, target);
        bail!("unsupported target OS for xtask");
    }
}

/// An empty folder for a test, under the target directory.
#[cfg(test)]
fn test_dir(name: &str) -> PathBuf {
    let dir = target_dir().join("xtask-tests").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn preview_is_local_only() {
        assert_eq!(parse(&args(&["preview"])).unwrap(), Task::Preview);
        assert!(parse(&args(&["preview", "--signed"])).is_err());
        assert!(parse(&args(&["preview", "Other.app"])).is_err());
    }

    #[test]
    fn no_arguments_bundles_as_it_always_did() {
        assert_eq!(parse(&[]).unwrap(), Task::Bundle { no_build: false });
        assert_eq!(
            parse(&args(&["bundle"])).unwrap(),
            Task::Bundle { no_build: false }
        );
    }

    #[test]
    fn bundle_no_build_skips_cargo_build_and_rejects_paths() {
        assert_eq!(
            parse(&args(&["bundle", "--no-build"])).unwrap(),
            Task::Bundle { no_build: true }
        );
        assert!(parse(&args(&["bundle", "--no-build", "Some.app"])).is_err());
    }

    #[test]
    fn release_only_builds_the_signed_kind_when_asked() {
        assert_eq!(
            parse(&args(&["release"])).unwrap(),
            Task::Release {
                signed: false,
                allow_stock_cef: false,
                skip_preflight: false
            }
        );
        assert_eq!(
            parse(&args(&["release", "--signed"])).unwrap(),
            Task::Release {
                signed: true,
                allow_stock_cef: false,
                skip_preflight: false
            }
        );
    }

    #[test]
    fn stock_cef_in_a_signed_release_takes_its_own_flag() {
        assert_eq!(
            parse(&args(&["release", "--signed", "--allow-stock-cef"])).unwrap(),
            Task::Release {
                signed: true,
                allow_stock_cef: true,
                skip_preflight: false
            }
        );
        assert!(parse(&args(&["bundle", "--allow-stock-cef"])).is_err());
    }

    #[test]
    fn sign_takes_an_optional_bundle_and_the_ad_hoc_flag() {
        assert_eq!(
            parse(&args(&["sign", "--ad-hoc", "target/Some.app"])).unwrap(),
            Task::Sign {
                ad_hoc: true,
                app: Some("target/Some.app".into())
            }
        );
    }

    #[test]
    fn publish_runs_the_smoke_test_unless_told_not_to() {
        assert_eq!(
            parse(&args(&["publish"])).unwrap(),
            Task::Publish {
                skip_smoke: false,
                offline: false,
                skip_preflight: false
            }
        );
        assert_eq!(
            parse(&args(&["publish", "--skip-smoke"])).unwrap(),
            Task::Publish {
                skip_smoke: true,
                offline: false,
                skip_preflight: false
            }
        );
        assert_eq!(
            parse(&args(&["publish", "--offline", "--skip-smoke"])).unwrap(),
            Task::Publish {
                skip_smoke: true,
                offline: true,
                skip_preflight: false
            }
        );
        assert!(parse(&args(&["publish", "Some.app"])).is_err());
        assert!(parse(&args(&["publish", "--signed"])).is_err());
    }

    #[test]
    fn release_tag_and_publish_skip_preflight_only_when_told() {
        assert_eq!(
            parse(&args(&["release", "--signed", "--skip-preflight"])).unwrap(),
            Task::Release {
                signed: true,
                allow_stock_cef: false,
                skip_preflight: true
            }
        );
        assert_eq!(
            parse(&args(&["tag"])).unwrap(),
            Task::Tag {
                skip_preflight: false
            }
        );
        assert_eq!(
            parse(&args(&["tag", "--skip-preflight"])).unwrap(),
            Task::Tag {
                skip_preflight: true
            }
        );
        assert_eq!(
            parse(&args(&["publish", "--skip-preflight"])).unwrap(),
            Task::Publish {
                skip_smoke: false,
                offline: false,
                skip_preflight: true
            }
        );
        assert_eq!(parse(&args(&["preflight"])).unwrap(), Task::Preflight);
        assert!(parse(&args(&["preflight", "--skip-preflight"])).is_err());
        assert!(parse(&args(&["bundle", "--skip-preflight"])).is_err());
    }

    #[test]
    fn unknown_tasks_and_flags_are_refused_with_the_usage() {
        for bad in [
            &["ship"][..],
            &["release", "--ad-hoc"],
            &["release", "--no-build"],
            &["bundle", "Some.app"],
            &["bundle", "--no-build", "Some.app"],
            &["install", "one.app", "two.app"],
        ] {
            let message = parse(&args(bad)).unwrap_err().to_string();
            assert!(message.contains("usage:"), "{bad:?}: {message}");
        }
    }

    #[test]
    fn the_manifest_agrees_with_these_names() {
        let manifest = include_str!("../../app/Cargo.toml");
        assert!(manifest.contains(&format!("name = \"{EXECUTABLE}\"")));
        assert!(manifest.contains(&format!("helper_name = \"{HELPER}\"")));
        assert!(include_str!("../../crates/orbit-helper/Cargo.toml")
            .contains(&format!("name = \"{HELPER}\"")));
        assert!(manifest.contains(&format!("identifier = \"{IDENTIFIER}\"")));
        assert!(manifest.contains(&format!("display-name = \"{APP_NAME}\"")));
        // The app's own name for itself, which its menus, folders and pages
        // take from `brand.rs`.
        let brand = include_str!("../../crates/orbit-core/src/brand.rs").replace("\r\n", "\n");
        assert!(brand.contains(&format!("\n        \"{APP_NAME}\"\n")));
    }
}
