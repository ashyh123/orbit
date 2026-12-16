//! Task runner that assembles, signs and installs the macOS `.app` bundle.
//!
//! CEF looks for `Chromium Embedded Framework.framework` under
//! `.app/Contents/Frameworks/` and launches its child processes as
//! `<name> Helper.app`. A bare executable built by `cargo run` therefore cannot
//! start. Everything here runs on a Mac; docs/release.md says how it fits
//! together.

#[cfg(not(target_os = "macos"))]
compile_error!("Sedna xtask currently supports macOS only.");

mod bundle;
mod cef_bundle;
mod cef_kind;
mod cmd;
mod dmg;
mod dsym;
mod icon;
mod info_plist;
mod install;
mod notarize;
mod notices;
mod preflight;
mod provisioning;
mod publish;
mod releases;
mod sign;
mod sparkle;
mod telemetry;
mod updates;
mod verify;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};

use bundle::Profile;
use sign::Signer;

const ALLOW_STOCK_FLAG: &str = cef_kind::ALLOW_STOCK_FLAG;

/// Builds, tags or publishes without a preflight mark (see `preflight.rs`).
const SKIP_PREFLIGHT: &str = "--skip-preflight";

/// The executable, which CEF also derives the helper names from.
pub const EXECUTABLE: &str = "orbit-browser";
pub const HELPER: &str = "orbit-browser_helper";
/// `sedna`, which agents run to reach the browser (`crates/orbit-agent`). It
/// sits beside the main executable in `Contents/MacOS`.
pub const AGENT_CLI: &str = "sedna";
pub const APP_NAME: &str = "Sedna";
pub const IDENTIFIER: &str = "io.github.ashyh123.sedna";
/// The workspace version, which the app shares.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
usage: cargo run -p xtask -- [task]

  bundle [--no-build]  build the dev profile into target/bundle (the default);
                       --no-build assembles from already-built binaries
  preview              build a local ad-hoc macOS preview with its own profile
  verify [--app] [--all] [--dry-run] [--no-cache]
                       diff-aware, fingerprinted local check (`just v`);
                       --app also runs impacted smoke/agent checks in the bundle
  preflight [--full]   on a clean tree: fmt, clippy, tests, bundle, smoke
                       test and agent checks, then mark HEAD as passed;
                       --full runs the full agent suite with --leak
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
    Verify {
        app: bool,
        all: bool,
        dry_run: bool,
        no_cache: bool,
    },
    Preflight {
        full: bool,
    },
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
        "verify" => {
            allow_flags(&["--app", "--all", "--dry-run", "--no-cache"])?;
            no_path()?;
            Ok(Task::Verify {
                app: flags.contains(&"--app"),
                all: flags.contains(&"--all"),
                dry_run: flags.contains(&"--dry-run"),
                no_cache: flags.contains(&"--no-cache"),
            })
        }
        "preflight" => {
            allow_flags(&["--full"])?;
            no_path()?;
            Ok(Task::Preflight {
                full: flags.contains(&"--full"),
            })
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

fn sign_bundle(
    app: &Path,
    signer: &Signer,
    profile: Option<&provisioning::Profile>,
) -> anyhow::Result<()> {
    let app_entitlements = profile.map(|profile| profile.install(app)).transpose()?;
    sign::sign(app, signer, app_entitlements.as_deref())
}

/// Builds and signs a release bundle, and returns where it is.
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
        Task::Verify {
            app,
            all,
            dry_run,
            no_cache,
        } => verify::run(
            &workspace_root(),
            &target,
            verify::Options {
                app,
                all,
                dry_run,
                no_cache,
            },
        )?,
        Task::Preflight { full } => preflight::run(&workspace_root(), &target, full)?,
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
            let installed =
                install::install(&existing_app(app)?).context("could not install the bundle")?;
            println!("{}", installed.display());
        }
        Task::Sparkle => println!("{}", sparkle::fetch(&target)?.join("bin").display()),
    }
    Ok(())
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
        assert_eq!(
            parse(&args(&["preflight"])).unwrap(),
            Task::Preflight { full: false }
        );
        assert_eq!(
            parse(&args(&["preflight", "--full"])).unwrap(),
            Task::Preflight { full: true }
        );
        assert!(parse(&args(&["preflight", "--skip-preflight"])).is_err());
        assert!(parse(&args(&["bundle", "--skip-preflight"])).is_err());
    }

    #[test]
    fn verify_parses_its_flags_and_rejects_paths() {
        assert_eq!(
            parse(&args(&["verify"])).unwrap(),
            Task::Verify {
                app: false,
                all: false,
                dry_run: false,
                no_cache: false,
            }
        );
        assert_eq!(
            parse(&args(&[
                "verify",
                "--app",
                "--all",
                "--dry-run",
                "--no-cache"
            ]))
            .unwrap(),
            Task::Verify {
                app: true,
                all: true,
                dry_run: true,
                no_cache: true,
            }
        );
        assert!(parse(&args(&["verify", "Some.app"])).is_err());
        assert!(parse(&args(&["verify", "--full"])).is_err());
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
