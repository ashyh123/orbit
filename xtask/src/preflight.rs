//! What has to pass before a release is built or a version is tagged, and the
//! mark that says it did.
//!
//! The continuous checks never start the app, so a change that only breaks
//! at run time gets as far as a tag unless something runs it first: v0.3.4
//! shipped a panic that way. `preflight` runs the fast gates and then the app
//! itself (the smoke test and a few of the agent checks), on a clean tree,
//! and leaves a mark named after the commit. `release` and `tag` refuse a
//! commit without one.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, Context};

use crate::{bundle::Profile, cmd, releases};

/// The flag that builds or tags without a mark, for when the app cannot be
/// run here. Said out loud every time it is used.
pub const SKIP_FLAG: &str = crate::SKIP_PREFLIGHT;

/// The agent checks that start the app and drive it the way agents do: the
/// tools and their core loop, a quiet Space opened and released, the opt-in
/// guardrails, and a leak check over repeated open and release.
const AGENT_CHECKS: &[&str] = &[
    "tools-and-core",
    "quiet-space-handoff",
    "isolation-guardrails",
    "cycle-leak-probe",
];

fn git(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    cmd::capture(Command::new("git").current_dir(root).args(args))
}

/// The commit checked out, in full.
fn head(root: &Path) -> anyhow::Result<String> {
    Ok(git(root, &["rev-parse", "HEAD"])?.trim().to_string())
}

/// Where the mark for `commit` goes.
fn mark_path(target: &Path, commit: &str) -> PathBuf {
    target.join("preflight").join(format!("{commit}.ok"))
}

/// Whether `commit` has passed, or why it is refused.
fn check_mark(target: &Path, commit: &str) -> anyhow::Result<()> {
    let path = mark_path(target, commit);
    if fs::read_to_string(&path).is_ok_and(|contents| contents.trim() == commit) {
        return Ok(());
    }
    bail!(
        "{commit} has not passed the preflight checks; run `just preflight` \
         (or `cargo run -p xtask -- preflight`) on a clean tree first, or pass \
         {SKIP_FLAG} to go on without them"
    )
}

/// Refuses the commit checked out unless it passed, or says loudly that the
/// checks were skipped.
pub fn require(root: &Path, target: &Path, skip: bool) -> anyhow::Result<()> {
    let commit = head(root)?;
    if skip {
        eprintln!("warning: {SKIP_FLAG}: {commit} has not been checked by running the app");
        return Ok(());
    }
    check_mark(target, &commit)
}

/// `vX.Y.Z` for the workspace version.
fn tag_name(version: &str) -> String {
    format!("v{version}")
}

/// Annotated tag message for `version`.
fn tag_message(version: &str) -> String {
    format!("{} {version}", crate::APP_NAME)
}

/// Runs everything, and marks the commit if all of it passed. The tree has to
/// be clean, or the mark would vouch for a commit that was not what ran.
///
/// With `full`, runs the full agent suite with `--leak` instead of only the
/// core `AGENT_CHECKS` subset.
pub fn run(root: &Path, target: &Path, full: bool) -> anyhow::Result<()> {
    releases::check_clean(&git(root, &["status", "--porcelain"])?)?;
    let commit = head(root)?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let step = |what: &str| println!("\n==> {what}");

    step("cargo fmt --check");
    cmd::run(
        Command::new(&cargo)
            .current_dir(root)
            .args(["fmt", "--check"]),
    )?;
    step("cargo clippy");
    cmd::run(Command::new(&cargo).current_dir(root).args([
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]))?;
    step("cargo test");
    cmd::run(
        Command::new(&cargo)
            .current_dir(root)
            .args(["test", "--workspace"]),
    )?;
    step("cargo doc");
    // As CI checks it: a broken doc link fails the macOS job.
    cmd::run(
        Command::new(&cargo)
            .current_dir(root)
            .env("RUSTDOCFLAGS", "-D warnings")
            .args(["doc", "--workspace", "--no-deps"]),
    )?;
    step("python tests");
    cmd::run(Command::new("python3").current_dir(root).args([
        "-m",
        "unittest",
        "discover",
        "-s",
        "scripts",
        "-p",
        "test_*.py",
    ]))?;

    step("bundle");
    let app = crate::bundle::assemble(Profile::Dev, false, false, false, target)?;
    let out = target.join("preflight").join(&commit);
    step("smoke test");
    cmd::run(
        Command::new("python3")
            .current_dir(root)
            .arg("scripts/smoke_test.py")
            .arg("--bundle")
            .arg(&app)
            .arg("--out")
            .arg(out.join("smoke")),
    )
    .context("the smoke test failed")?;
    step("agent checks");
    let mut verify = Command::new("python3");
    verify
        .current_dir(root)
        .arg("scripts/agent_harness.py")
        .arg("--bundle")
        .arg(&app)
        .arg("--out")
        .arg(out.join("verify"));
    if full {
        verify.arg("--leak");
    } else {
        for check in AGENT_CHECKS {
            verify.args(["--only", check]);
        }
    }
    cmd::run(&mut verify).context("the agent checks failed")?;

    // The tree could have changed while all that ran.
    releases::check_clean(&git(root, &["status", "--porcelain"])?)?;
    anyhow::ensure!(
        head(root)? == commit,
        "HEAD moved while the checks ran; run them again"
    );
    let mark = mark_path(target, &commit);
    fs::create_dir_all(mark.parent().expect("the mark is in a folder"))?;
    fs::write(&mark, format!("{commit}\n"))
        .with_context(|| format!("could not write {}", mark.display()))?;
    println!("\npreflight passed: {commit}");
    Ok(())
}

/// Tags the commit checked out as the workspace version, once it has passed.
/// Only locally: pushing the tag stays a step of its own.
pub fn tag(root: &Path, target: &Path, version: &str, skip: bool) -> anyhow::Result<String> {
    releases::check_clean(&git(root, &["status", "--porcelain"])?)?;
    require(root, target, skip)?;
    let name = tag_name(version);
    let message = tag_message(version);
    cmd::run(
        Command::new("git")
            .current_dir(root)
            .args(["tag", "-a", &name, "-m", &message]),
    )
    .with_context(|| format!("could not tag {name}; does it exist already?"))?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "e032483f00000000000000000000000000000000";

    #[test]
    fn a_commit_without_a_mark_is_refused_and_told_how_to_get_one() {
        let target = crate::test_dir("preflight-refused");
        let error = check_mark(&target, COMMIT).unwrap_err().to_string();
        assert!(error.contains(COMMIT));
        assert!(error.contains("just preflight"));
        assert!(error.contains(SKIP_FLAG));
    }

    #[test]
    fn a_marked_commit_passes_and_only_that_one() {
        let target = crate::test_dir("preflight-marked");
        let mark = mark_path(&target, COMMIT);
        fs::create_dir_all(mark.parent().unwrap()).unwrap();
        fs::write(&mark, COMMIT).unwrap();
        assert!(check_mark(&target, COMMIT).is_ok());
        assert!(check_mark(&target, "0000000").is_err());

        // An empty or mismatched mark file must not pass.
        fs::write(&mark, "").unwrap();
        assert!(check_mark(&target, COMMIT).is_err());
        fs::write(&mark, "deadbeef\n").unwrap();
        assert!(check_mark(&target, COMMIT).is_err());
    }

    #[test]
    fn the_tag_is_the_version_with_a_v() {
        assert_eq!(tag_name("0.3.5"), "v0.3.5");
        assert_eq!(tag_message("0.3.5"), format!("{} 0.3.5", crate::APP_NAME));
    }

    #[test]
    fn the_agent_checks_are_ones_the_harness_has() {
        let verify = include_str!("../../scripts/agent_harness_pkg/verify.py");
        for check in AGENT_CHECKS {
            assert!(
                verify.contains(&format!("(\"{check}\", check_")),
                "{check} is not a check in scripts/agent_harness_pkg/verify.py"
            );
        }
    }
}
