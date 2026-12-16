//! Diff-aware, fingerprinted local verification (`just v`).
//!
//! Replaces automatic cloud CI with fast, incremental checks scoped to the
//! files changed in the current branch or working tree.

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

use anyhow::{bail, Context};

use crate::{bundle::Profile, cmd};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    pub app: bool,
    pub all: bool,
    pub dry_run: bool,
    pub no_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RustScope {
    None,
    DocsToolsOnly,
    Packages(Vec<String>),
    Workspace,
}

impl RustScope {
    fn upgrade_to_docs_tools(&mut self) {
        if matches!(self, Self::None) {
            *self = Self::DocsToolsOnly;
        }
    }

    fn add_package(&mut self, pkg: &str) {
        match self {
            Self::None | Self::DocsToolsOnly => *self = Self::Packages(vec![pkg.to_string()]),
            Self::Packages(pkgs) => {
                if !pkgs.iter().any(|existing| existing == pkg) {
                    pkgs.push(pkg.to_string());
                }
            }
            Self::Workspace => {}
        }
    }

    fn upgrade_to_workspace(&mut self) {
        *self = Self::Workspace;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    rust_fmt: bool,
    rust_scope: RustScope,
    rust_doc: bool,
    python_tests: bool,
    smoke_checks: Vec<String>,
    agent_checks: Vec<String>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        !self.rust_fmt
            && matches!(self.rust_scope, RustScope::None)
            && !self.rust_doc
            && !self.python_tests
            && self.smoke_checks.is_empty()
            && self.agent_checks.is_empty()
    }

    fn summary(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "rust_fmt={}", self.rust_fmt);
        let _ = writeln!(out, "rust_scope={:?}", self.rust_scope);
        let _ = writeln!(out, "rust_doc={}", self.rust_doc);
        let _ = writeln!(out, "python_tests={}", self.python_tests);
        let _ = writeln!(out, "smoke_checks={}", self.smoke_checks.join(","));
        let _ = writeln!(out, "agent_checks={}", self.agent_checks.join(","));
        out
    }
}

fn push_unique(target: &mut Vec<String>, items: &[&str]) {
    for &item in items {
        if !target.iter().any(|existing| existing == item) {
            target.push(item.to_string());
        }
    }
}

fn collect_app_impacts(file: &str, smoke: &mut Vec<String>, agent: &mut Vec<String>) {
    if file == "scripts/smoke_test.py" {
        push_unique(smoke, &["state-file", "target-blank"]);
    } else if file == "scripts/agent_harness.py" || file.starts_with("scripts/agent_harness_pkg/") {
        push_unique(agent, &["tools-and-core"]);
    } else if file.starts_with("crates/orbit-agent/") {
        push_unique(agent, &["tools-and-core", "quiet-space-handoff"]);
    } else if file.starts_with("crates/orbit-helper/") {
        push_unique(smoke, &["renderer-crash-survival"]);
        push_unique(agent, &["tools-and-core"]);
    } else if file.starts_with("app/src/agent/") || file.starts_with("crates/orbit-agent-core/") {
        push_unique(agent, &["tools-and-core", "quiet-space-handoff"]);
    } else if file.starts_with("crates/gpui-cef/") {
        push_unique(agent, &["osr-screenshot", "tools-and-core"]);
        push_unique(smoke, &["renderer-crash-survival"]);
    } else if file.starts_with("app/src/extensions/")
        || file.starts_with("crates/orbit-extensions/")
    {
        push_unique(smoke, &["extension-apis"]);
    } else if file.starts_with("app/src/browser/")
        || file == "app/src/browser.rs"
        || file == "app/src/main.rs"
        || file.starts_with("crates/orbit-browser-core/")
    {
        push_unique(
            smoke,
            &[
                "state-file",
                "settings-page",
                "pin-tab-lifecycle",
                "reopen-closed-tab",
                "quit-and-session-restore",
            ],
        );
    } else if file.starts_with("app/")
        || file.starts_with("crates/")
        || file == "Cargo.toml"
        || file == "Cargo.lock"
        || file.starts_with("patches/")
    {
        push_unique(smoke, &["state-file", "target-blank"]);
    }
}

fn is_non_code_doc_or_meta(file: &str) -> bool {
    file.starts_with("docs/")
        || file.ends_with(".md")
        || file == ".gitignore"
        || file.starts_with("LICENSE")
        || file.starts_with(".agents/")
        || file.starts_with(".github/")
}

fn plan_for(changed: &[String], opts: Options) -> Plan {
    let mut rust_scope = RustScope::None;
    let mut rust_doc = false;
    let mut python_tests = false;
    let mut smoke_checks = Vec::new();
    let mut agent_checks = Vec::new();

    if opts.all {
        rust_scope = RustScope::Workspace;
        rust_doc = true;
        python_tests = true;
        if opts.app {
            for file in changed {
                collect_app_impacts(file, &mut smoke_checks, &mut agent_checks);
            }
            if smoke_checks.is_empty() && agent_checks.is_empty() {
                push_unique(&mut smoke_checks, &["state-file", "target-blank"]);
                push_unique(&mut agent_checks, &["tools-and-core"]);
            }
        }
        return Plan {
            rust_fmt: true,
            rust_scope,
            rust_doc,
            python_tests,
            smoke_checks,
            agent_checks,
        };
    }

    for file in changed {
        if file == "docs/agents.md" || file == "README.md" {
            rust_scope.upgrade_to_docs_tools();
            continue;
        }
        if is_non_code_doc_or_meta(file) {
            continue;
        }
        if file == "justfile" || file.starts_with("scripts/") {
            python_tests = true;
            if opts.app {
                collect_app_impacts(file, &mut smoke_checks, &mut agent_checks);
            }
            continue;
        }
        if file.starts_with("xtask/") {
            rust_scope.add_package("xtask");
            continue;
        }
        if file.starts_with("crates/orbit-agent/") {
            rust_scope.add_package("orbit-agent");
            if opts.app {
                collect_app_impacts(file, &mut smoke_checks, &mut agent_checks);
            }
            continue;
        }
        if file.starts_with("crates/gpui-pilot/") {
            rust_scope.add_package("gpui-pilot");
            continue;
        }
        if file.starts_with("crates/orbit-helper/") {
            rust_scope.add_package("orbit-helper");
            if opts.app {
                collect_app_impacts(file, &mut smoke_checks, &mut agent_checks);
            }
            continue;
        }

        rust_scope.upgrade_to_workspace();
        if opts.app {
            collect_app_impacts(file, &mut smoke_checks, &mut agent_checks);
        }
    }

    let rust_fmt = matches!(rust_scope, RustScope::Packages(_) | RustScope::Workspace);
    Plan {
        rust_fmt,
        rust_scope,
        rust_doc,
        python_tests,
        smoke_checks,
        agent_checks,
    }
}

fn git_lines(root: &Path, args: &[&str]) -> anyhow::Result<Vec<String>> {
    let out = cmd::capture(Command::new("git").current_dir(root).args(args))?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn git_ok(root: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .is_ok_and(|out| out.status.success())
}

fn collect_changed_files(root: &Path) -> anyhow::Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for line in git_lines(root, &["diff", "--name-only", "HEAD"])? {
        set.insert(line);
    }
    for line in git_lines(root, &["ls-files", "--others", "--exclude-standard"])? {
        set.insert(line);
    }
    if git_ok(root, &["rev-parse", "--verify", "origin/main"]) {
        if let Ok(lines) = git_lines(root, &["diff", "--name-only", "origin/main...HEAD"]) {
            for line in lines {
                set.insert(line);
            }
        }
    }
    if set.is_empty() && git_ok(root, &["rev-parse", "--verify", "HEAD~1"]) {
        for line in git_lines(root, &["diff", "--name-only", "HEAD~1..HEAD"])? {
            set.insert(line);
        }
    }
    Ok(set.into_iter().collect())
}

fn collect_dirty_files(root: &Path) -> anyhow::Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for line in git_lines(root, &["diff", "--name-only", "HEAD"])? {
        set.insert(line);
    }
    for line in git_lines(root, &["ls-files", "--others", "--exclude-standard"])? {
        set.insert(line);
    }
    Ok(set.into_iter().collect())
}

fn compute_fingerprint(root: &Path, opts: Options, plan: &Plan) -> anyhow::Result<String> {
    let head_tree = cmd::capture(
        Command::new("git")
            .current_dir(root)
            .args(["rev-parse", "HEAD^{tree}"]),
    )?;
    let status = cmd::capture(
        Command::new("git")
            .current_dir(root)
            .args(["status", "--porcelain=v1"]),
    )?;
    let dirty_files = collect_dirty_files(root)?;

    let mut payload = Vec::new();
    payload.extend_from_slice(b"v1\n");
    payload.extend_from_slice(format!("app={};all={}\n", opts.app, opts.all).as_bytes());
    payload.extend_from_slice(head_tree.trim().as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(status.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(plan.summary().as_bytes());

    for rel in dirty_files {
        payload.extend_from_slice(b"\n--file:");
        payload.extend_from_slice(rel.as_bytes());
        payload.push(b'\n');
        let full = root.join(&rel);
        match fs::read(&full) {
            Ok(bytes) => {
                payload.extend_from_slice(&bytes);
            }
            Err(_) => {
                payload.extend_from_slice(b"<deleted>");
            }
        }
    }

    Ok(cmd::sha256_hex(&payload))
}

fn cache_path(target: &Path, fingerprint: &str) -> PathBuf {
    target
        .join("verify-cache")
        .join(format!("{fingerprint}.ok"))
}

fn cache_hit(target: &Path, fingerprint: &str) -> bool {
    let path = cache_path(target, fingerprint);
    fs::read_to_string(path).is_ok_and(|contents| contents.trim() == fingerprint)
}

fn write_cache(target: &Path, fingerprint: &str) -> anyhow::Result<()> {
    let path = cache_path(target, fingerprint);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, format!("{fingerprint}\n"))
        .with_context(|| format!("could not write {}", path.display()))
}

fn planned_commands(plan: &Plan) -> Vec<String> {
    let mut cmds = Vec::new();
    if plan.rust_fmt {
        cmds.push("cargo fmt --check".to_string());
    }
    match &plan.rust_scope {
        RustScope::None => {}
        RustScope::DocsToolsOnly => {
            cmds.push("cargo test -p orbit-agent --test docs_tools".to_string());
        }
        RustScope::Packages(pkgs) => {
            let pkg_flags = pkgs
                .iter()
                .map(|pkg| format!("-p {pkg}"))
                .collect::<Vec<_>>()
                .join(" ");
            cmds.push(format!(
                "cargo clippy {pkg_flags} --all-targets -- -D warnings"
            ));
            cmds.push(format!("cargo test {pkg_flags}"));
        }
        RustScope::Workspace => {
            cmds.push("cargo clippy --workspace --all-targets -- -D warnings".to_string());
            cmds.push("cargo test --workspace".to_string());
        }
    }
    if plan.rust_doc {
        cmds.push("RUSTDOCFLAGS=\"-D warnings\" cargo doc --workspace --no-deps".to_string());
    }
    if plan.python_tests {
        cmds.push("python3 -m unittest discover -s scripts -p 'test_*.py'".to_string());
    }
    if !plan.smoke_checks.is_empty() || !plan.agent_checks.is_empty() {
        cmds.push("bundle dev app (xtask::bundle::assemble)".to_string());
    }
    if !plan.smoke_checks.is_empty() {
        cmds.push(format!(
            "python3 scripts/smoke_test.py --only {}",
            plan.smoke_checks.join(",")
        ));
    }
    if !plan.agent_checks.is_empty() {
        let only_flags = plan
            .agent_checks
            .iter()
            .map(|id| format!("--only {id}"))
            .collect::<Vec<_>>()
            .join(" ");
        cmds.push(format!("python3 scripts/agent_harness.py {only_flags}"));
    }
    cmds
}

pub fn run(root: &Path, target: &Path, opts: Options) -> anyhow::Result<()> {
    let started = Instant::now();
    let changed = collect_changed_files(root)?;
    let plan = plan_for(&changed, opts);

    println!("verify: {} changed file(s) considered", changed.len());
    if plan.is_empty() {
        println!("verify: nothing to run for current diff");
        return Ok(());
    }

    let fingerprint = compute_fingerprint(root, opts, &plan)?;
    let short_hash = &fingerprint[..12];
    let hit = !opts.no_cache && cache_hit(target, &fingerprint);

    if opts.dry_run {
        println!("verify: dry-run (fingerprint {short_hash}, cache_hit={hit})");
        for file in &changed {
            println!("  changed: {file}");
        }
        for line in planned_commands(&plan) {
            println!("  would run: {line}");
        }
        return Ok(());
    }

    if hit {
        println!("verify: cached pass ({short_hash})");
        return Ok(());
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let step = |what: &str| println!("\n==> {what}");

    if plan.rust_fmt {
        step("cargo fmt --check");
        cmd::run(
            Command::new(&cargo)
                .current_dir(root)
                .args(["fmt", "--check"]),
        )?;
    }

    match &plan.rust_scope {
        RustScope::None => {}
        RustScope::DocsToolsOnly => {
            step("cargo test -p orbit-agent --test docs_tools");
            cmd::run(Command::new(&cargo).current_dir(root).args([
                "test",
                "-p",
                "orbit-agent",
                "--test",
                "docs_tools",
            ]))?;
        }
        RustScope::Packages(pkgs) => {
            let mut clippy_args: Vec<&str> = vec!["clippy"];
            let mut test_args: Vec<&str> = vec!["test"];
            for pkg in pkgs {
                clippy_args.extend(["-p", pkg.as_str()]);
                test_args.extend(["-p", pkg.as_str()]);
            }
            clippy_args.extend(["--all-targets", "--", "-D", "warnings"]);

            step(&format!("cargo clippy ({})", pkgs.join(", ")));
            cmd::run(Command::new(&cargo).current_dir(root).args(&clippy_args))?;

            step(&format!("cargo test ({})", pkgs.join(", ")));
            cmd::run(Command::new(&cargo).current_dir(root).args(&test_args))?;
        }
        RustScope::Workspace => {
            step("cargo clippy --workspace");
            cmd::run(Command::new(&cargo).current_dir(root).args([
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ]))?;

            step("cargo test --workspace");
            cmd::run(
                Command::new(&cargo)
                    .current_dir(root)
                    .args(["test", "--workspace"]),
            )?;
        }
    }

    if plan.rust_doc {
        step("cargo doc --workspace --no-deps");
        cmd::run(
            Command::new(&cargo)
                .current_dir(root)
                .env("RUSTDOCFLAGS", "-D warnings")
                .args(["doc", "--workspace", "--no-deps"]),
        )?;
    }

    if plan.python_tests {
        step("python unittest");
        cmd::run(Command::new("python3").current_dir(root).args([
            "-m",
            "unittest",
            "discover",
            "-s",
            "scripts",
            "-p",
            "test_*.py",
        ]))?;
    }

    if opts.app && (!plan.smoke_checks.is_empty() || !plan.agent_checks.is_empty()) {
        step("bundle");
        let app = crate::bundle::assemble(Profile::Dev, false, false, false, target)?;
        let out = target.join("verify-run");

        if !plan.smoke_checks.is_empty() {
            step(&format!("smoke ({})", plan.smoke_checks.join(",")));
            let only = plan.smoke_checks.join(",");
            cmd::run(
                Command::new("python3")
                    .current_dir(root)
                    .arg("scripts/smoke_test.py")
                    .arg("--bundle")
                    .arg(&app)
                    .arg("--only")
                    .arg(&only)
                    .arg("--out")
                    .arg(out.join("smoke")),
            )
            .context("targeted smoke checks failed")?;
        }

        if !plan.agent_checks.is_empty() {
            step(&format!("agent harness ({})", plan.agent_checks.join(",")));
            let mut verify_cmd = Command::new("python3");
            verify_cmd
                .current_dir(root)
                .arg("scripts/agent_harness.py")
                .arg("--bundle")
                .arg(&app)
                .arg("--out")
                .arg(out.join("agent"));
            for check in &plan.agent_checks {
                verify_cmd.args(["--only", check]);
            }
            cmd::run(&mut verify_cmd).context("targeted agent checks failed")?;
        }
    }

    if let Err(err) = write_cache(target, &fingerprint) {
        bail!("checks passed but failed to write verify cache: {err}");
    }
    println!(
        "\nverify passed ({short_hash}) in {:.1}s",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plain_docs_skip_all_checks() {
        let plan = plan_for(
            &files(&["docs/bugs.md", ".agents/rules/foo.md"]),
            Options::default(),
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn agents_doc_or_readme_runs_docs_tools_only() {
        let plan = plan_for(&files(&["docs/agents.md"]), Options::default());
        assert_eq!(plan.rust_scope, RustScope::DocsToolsOnly);
        assert!(!plan.rust_fmt);
        assert!(!plan.python_tests);

        let plan_readme = plan_for(&files(&["README.md"]), Options::default());
        assert_eq!(plan_readme.rust_scope, RustScope::DocsToolsOnly);
    }

    #[test]
    fn python_scripts_route_to_python_tests_and_targeted_app_checks() {
        let plan = plan_for(&files(&["scripts/smoke_test.py"]), Options::default());
        assert!(plan.python_tests);
        assert_eq!(plan.rust_scope, RustScope::None);
        assert!(plan.smoke_checks.is_empty());

        let plan_app = plan_for(
            &files(&[
                "scripts/smoke_test.py",
                "scripts/agent_harness_pkg/verify.py",
            ]),
            Options {
                app: true,
                ..Options::default()
            },
        );
        assert!(plan_app.python_tests);
        assert_eq!(plan_app.smoke_checks, vec!["state-file", "target-blank"]);
        assert_eq!(plan_app.agent_checks, vec!["tools-and-core"]);
    }

    #[test]
    fn leaf_crates_route_to_package_scope() {
        let plan_xtask = plan_for(&files(&["xtask/src/verify.rs"]), Options::default());
        assert!(plan_xtask.rust_fmt);
        assert_eq!(
            plan_xtask.rust_scope,
            RustScope::Packages(vec!["xtask".into()])
        );

        let plan_pilot = plan_for(
            &files(&["crates/gpui-pilot/src/lib.rs"]),
            Options::default(),
        );
        assert_eq!(
            plan_pilot.rust_scope,
            RustScope::Packages(vec!["gpui-pilot".into()])
        );

        let plan_agent = plan_for(
            &files(&["crates/orbit-agent/src/tools.rs"]),
            Options {
                app: true,
                ..Options::default()
            },
        );
        assert_eq!(
            plan_agent.rust_scope,
            RustScope::Packages(vec!["orbit-agent".into()])
        );
        assert_eq!(
            plan_agent.agent_checks,
            vec!["tools-and-core", "quiet-space-handoff"]
        );
    }

    #[test]
    fn shared_or_app_changes_route_to_workspace_and_impacted_checks() {
        let plan_cef = plan_for(
            &files(&["crates/gpui-cef/src/platform/cef/capture.rs"]),
            Options {
                app: true,
                ..Options::default()
            },
        );
        assert_eq!(plan_cef.rust_scope, RustScope::Workspace);
        assert_eq!(
            plan_cef.agent_checks,
            vec!["osr-screenshot", "tools-and-core"]
        );
        assert_eq!(plan_cef.smoke_checks, vec!["renderer-crash-survival"]);

        let plan_browser = plan_for(
            &files(&["app/src/browser/tabs.rs"]),
            Options {
                app: true,
                ..Options::default()
            },
        );
        assert_eq!(plan_browser.rust_scope, RustScope::Workspace);
        assert_eq!(
            plan_browser.smoke_checks,
            vec![
                "state-file",
                "settings-page",
                "pin-tab-lifecycle",
                "reopen-closed-tab",
                "quit-and-session-restore",
            ]
        );

        let plan_ext = plan_for(
            &files(&["app/src/extensions/shim.js"]),
            Options {
                app: true,
                ..Options::default()
            },
        );
        assert_eq!(plan_ext.smoke_checks, vec!["extension-apis"]);
    }

    #[test]
    fn mixed_leaf_and_workspace_upgrades_to_workspace() {
        let plan = plan_for(
            &files(&["xtask/src/main.rs", "app/src/main.rs"]),
            Options::default(),
        );
        assert_eq!(plan.rust_scope, RustScope::Workspace);
    }

    #[test]
    fn all_flag_runs_full_static_suite_and_default_app_checks_when_requested() {
        let plan = plan_for(
            &files(&["docs/bugs.md"]),
            Options {
                app: true,
                all: true,
                ..Options::default()
            },
        );
        assert!(plan.rust_fmt);
        assert_eq!(plan.rust_scope, RustScope::Workspace);
        assert!(plan.rust_doc);
        assert!(plan.python_tests);
        assert_eq!(plan.smoke_checks, vec!["state-file", "target-blank"]);
        assert_eq!(plan.agent_checks, vec!["tools-and-core"]);
    }

    #[test]
    fn referenced_smoke_and_agent_check_ids_exist_in_harnesses() {
        let smoke_src = include_str!("../../scripts/smoke_test.py");
        let verify_src = include_str!("../../scripts/agent_harness_pkg/verify.py");

        let sample_files = files(&[
            "scripts/smoke_test.py",
            "scripts/agent_harness.py",
            "crates/orbit-agent/src/tools.rs",
            "crates/orbit-helper/src/main.rs",
            "crates/gpui-cef/src/lib.rs",
            "app/src/agent/mod.rs",
            "app/src/extensions/mod.rs",
            "app/src/browser.rs",
            "app/src/lib.rs",
        ]);
        let plan = plan_for(
            &sample_files,
            Options {
                app: true,
                ..Options::default()
            },
        );

        assert!(!plan.smoke_checks.is_empty());
        assert!(!plan.agent_checks.is_empty());

        for id in &plan.smoke_checks {
            assert!(
                smoke_src.contains(&format!("@check(\"{id}\",")),
                "smoke check '{id}' not found in scripts/smoke_test.py"
            );
        }
        for id in &plan.agent_checks {
            assert!(
                verify_src.contains(&format!("(\"{id}\", check_")),
                "agent check '{id}' not found in scripts/agent_harness_pkg/verify.py"
            );
        }
    }
}
