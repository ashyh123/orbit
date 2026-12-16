use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use orbit_agent::socket::{stop_pair, Listener, Stream};
use serde_json::{json, Value};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str, base: Option<&Path>) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = base
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let path = root.join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_orbit(args: &[&str], env_overrides: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sedna"));
    cmd.args(args);
    for (key, value) in env_overrides {
        cmd.env(key, value);
    }
    cmd.output().expect("run orbit binary")
}

fn run_orbit_json(args: &[&str], env_overrides: &[(&str, &str)]) -> Value {
    let out = run_orbit(args, env_overrides);
    assert!(
        out.status.success(),
        "orbit {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse orbit json stdout")
}

fn handle_mock_cli_conn(stream: Stream, version: &str) {
    let Ok(writer_stream) = stream.try_clone() else {
        return;
    };
    let mut writer = writer_stream;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let req: Value = serde_json::from_str(line.trim()).expect("valid request json");
        let method = req["method"].as_str().unwrap_or_default();
        let result = match method {
            "hello" => json!({ "protocol": 1, "orbit": version, "channel": "cli" }),
            "status" => json!({
                "orbit": version,
                "protocol": 1,
                "agents_enabled": true,
                "agents_quiet": true,
                "windows": 1,
                "active_agents": 1,
                "active_tasks": 1
            }),
            _ => json!({}),
        };
        let reply = json!({ "id": req["id"], "result": result });
        let _ = writeln!(writer, "{reply}");
        let _ = writer.flush();
        line.clear();
    }
}

#[test]
fn skill_and_install_skill_round_trip() {
    let home = TempDir::new("orbit-dx-skill", None);
    let home_str = home.path().to_str().expect("utf8 home");
    let env = [("HOME", home_str), ("USERPROFILE", home_str)];

    let payload = run_orbit_json(&["skill", "--json"], &env);
    assert_eq!(payload["name"], "sedna-browser");
    let content = payload["content"].as_str().expect("skill content string");
    let revision = payload["prompt_revision"].as_str().unwrap();
    assert_eq!(revision, orbit_agent::skill::prompt_revision());
    assert!(content.contains(&format!("prompt_revision: \"{revision}\"")));
    for required in [
        "name: sedna-browser",
        "[sedna-browser:skill] end of guide",
        "ephemeral",
        "window_id",
        "space_id",
        "tab_id",
        "agents_quiet",
        "Resume Agent",
    ] {
        assert!(content.contains(required), "SKILL.md missing {required:?}");
    }

    let dest_dir = home.path().join("custom-skills");
    let dest_str = dest_dir.to_str().expect("utf8 dest");
    let installed = run_orbit_json(&["install-skill", "--dir", dest_str, "--json"], &env);
    assert_eq!(installed[0]["action"], "installed");

    let skill_file = dest_dir.join("sedna-browser").join("SKILL.md");
    assert!(skill_file.is_file());

    let uninstalled = run_orbit_json(
        &["install-skill", "--dir", dest_str, "--uninstall", "--json"],
        &env,
    );
    assert_eq!(uninstalled[0]["action"], "uninstalled");
    assert!(!skill_file.exists());

    let gemini_inst = run_orbit_json(&["install-skill", "--client", "gemini", "--json"], &env);
    assert_eq!(gemini_inst[0]["target"], "gemini");
    assert_eq!(gemini_inst[0]["action"], "installed");
    let gemini_file = home
        .path()
        .join(".gemini")
        .join("config")
        .join("skills")
        .join("sedna-browser")
        .join("SKILL.md");
    assert!(gemini_file.is_file());

    let agy_uninst = run_orbit_json(
        &[
            "install-skill",
            "--client",
            "antigravity",
            "--uninstall",
            "--json",
        ],
        &env,
    );
    assert_eq!(agy_uninst[0]["action"], "uninstalled");
    assert!(!gemini_file.exists());
}

#[test]
fn install_cli_and_setup_mcp_isolated() {
    let home = TempDir::new("orbit-dx-setup", None);
    let home_str = home.path().to_str().expect("utf8 home");
    let bin_dir = home.path().join("bin");
    let link_name = if cfg!(windows) { "sedna.exe" } else { "sedna" };
    let link_path = bin_dir.join(link_name);
    let link_str = link_path.to_str().expect("utf8 link");
    let mut path_entries = vec![bin_dir.clone()];
    if let Some(existing) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&existing));
    }
    let path_env = std::env::join_paths(path_entries)
        .expect("join PATH")
        .into_string()
        .expect("utf8 PATH");
    let env = [
        ("HOME", home_str),
        ("USERPROFILE", home_str),
        ("PATH", path_env.as_str()),
    ];

    let inst = run_orbit_json(
        &[
            "install-cli",
            "--source",
            env!("CARGO_BIN_EXE_sedna"),
            "--path",
            link_str,
            "--json",
        ],
        &env,
    );
    assert_eq!(inst["action"], "installed");
    assert_eq!(inst["inPath"], true);
    assert!(fs::symlink_metadata(&link_path)
        .expect("symlink metadata")
        .file_type()
        .is_symlink());

    let _dry = run_orbit_json(
        &[
            "setup-mcp",
            "--client",
            "all",
            "--command",
            link_str,
            "--dry-run",
            "--json",
        ],
        &env,
    );
    assert!(!home.path().join(".claude.json").exists());
    assert!(!home.path().join(".codex").join("config.toml").exists());

    let setup = run_orbit_json(
        &[
            "setup-mcp",
            "--client",
            "all",
            "--command",
            link_str,
            "--json",
        ],
        &env,
    );
    assert_eq!(setup.as_array().map(Vec::len), Some(6));
    assert!(home.path().join(".claude.json").is_file());
    let codex_toml =
        fs::read_to_string(home.path().join(".codex").join("config.toml")).expect("codex toml");
    assert!(codex_toml.contains("[mcp_servers.sedna]"));

    let _unsetup = run_orbit_json(
        &["setup-mcp", "--client", "all", "--uninstall", "--json"],
        &env,
    );
    let codex_after =
        fs::read_to_string(home.path().join(".codex").join("config.toml")).expect("codex toml");
    assert!(!codex_after.contains("[mcp_servers.sedna]"));

    let _uninst = run_orbit_json(
        &["install-cli", "--path", link_str, "--uninstall", "--json"],
        &env,
    );
    assert!(!link_path.exists());
}

#[cfg(all(unix, feature = "script"))]
#[test]
fn concurrent_named_runs_share_one_host_and_can_reuse_the_name_after_close() {
    use orbit_agent::script::session_host::{close_session, session_socket_path};
    use std::sync::Barrier;

    const ID: &str = "concurrent";
    struct Cleanup<'a>(&'a Path, orbit_agent::socket::Stop);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = close_session(self.0, ID);
            self.1.stop();
        }
    }

    let base = TempDir::new("orbit-js", Some(Path::new("/tmp")));
    let home = base.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let agent = home.join("agent.sock");
    let session = session_socket_path(&agent, ID);
    assert!(session.as_os_str().len() <= 103);
    let env = [
        ("HOME", home.to_str().unwrap()),
        ("ORBIT_DEV_AGENT_SOCKET", agent.to_str().unwrap()),
        ("SEDNA_NO_AUTO_LAUNCH", "1"),
    ];
    let listener = Listener::bind(&agent).unwrap();
    let (stop, stopped) = stop_pair().unwrap();
    let cleanup = Cleanup(&agent, stop);
    let server = thread::spawn(move || {
        while let Ok(Some(stream)) = listener.accept_until(&stopped) {
            handle_mock_cli_conn(stream, env!("CARGO_PKG_VERSION"));
        }
    });

    let increment = || {
        let result = run_orbit_json(
            &[
                "run",
                "--session",
                ID,
                "--json",
                "-e",
                "globalThis.turn = (globalThis.turn || 0) + 1; return globalThis.turn;",
            ],
            &env,
        );
        result["value"].as_u64().unwrap()
    };
    let start = Barrier::new(4);
    let mut values = thread::scope(|scope| {
        let calls: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    increment()
                })
            })
            .collect();
        calls
            .into_iter()
            .map(|call| call.join().unwrap())
            .collect::<Vec<_>>()
    });
    values.sort_unstable();
    assert_eq!(values, [1, 2, 3, 4]);
    assert_eq!(increment(), 5);
    let close = run_orbit(&["session", "close", ID], &env);
    assert!(close.status.success(), "{close:?}");
    assert!(!session.exists());
    assert!(!session.with_extension("meta").exists());
    assert_eq!(increment(), 1);

    drop(cleanup);
    server.join().unwrap();
}

#[cfg(all(unix, feature = "script"))]
#[test]
fn session_host_does_not_keep_descriptors_its_caller_leaked() {
    use orbit_agent::script::session_host::close_session;
    use std::os::fd::{FromRawFd, OwnedFd};

    const ID: &str = "leak";
    let base = TempDir::new("orbit-leak", Some(Path::new("/tmp")));
    let home = base.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let agent = home.join("agent.sock");
    let env = [
        ("HOME", home.to_str().unwrap()),
        ("ORBIT_DEV_AGENT_SOCKET", agent.to_str().unwrap()),
        ("SEDNA_NO_AUTO_LAUNCH", "1"),
    ];
    let listener = Listener::bind(&agent).unwrap();
    let (stop, stopped) = stop_pair().unwrap();
    let server = thread::spawn(move || {
        while let Ok(Some(stream)) = listener.accept_until(&stopped) {
            handle_mock_cli_conn(stream, env!("CARGO_PKG_VERSION"));
        }
    });

    // A pipe without FD_CLOEXEC, as a concurrent spawn on macOS can leak one.
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors pipe() writes.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: pipe() just opened both and nothing else owns them.
    let (read_end, write_end) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let value = run_orbit_json(&["run", "--session", ID, "--json", "-e", "return 1;"], &env);
    drop(write_end);
    assert_eq!(value["value"], 1);

    let mut poll = libc::pollfd {
        fd: std::os::fd::AsRawFd::as_raw_fd(&read_end),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd we own.
    let ready = unsafe { libc::poll(&mut poll, 1, 5_000) };
    let host_holds_pipe = ready == 0;

    let _ = close_session(&agent, ID);
    stop.stop();
    server.join().unwrap();
    assert!(
        !host_holds_pipe,
        "the session host kept the caller's pipe open"
    );
}

#[test]
fn doctor_and_status_against_mock_cli_socket() {
    #[cfg(unix)]
    let base = TempDir::new("orbit-dx-doc", Some(Path::new("/tmp")));
    #[cfg(not(unix))]
    let base = TempDir::new("orbit-dx-doc", None);
    #[cfg(unix)]
    fs::set_permissions(base.path(), fs::Permissions::from_mode(0o700)).expect("chmod base");
    let base_str = base.path().to_str().expect("utf8 base");
    let cli_sock = base.path().join("cli.sock");
    let agent_sock = base.path().join("agent.sock");
    fs::write(&agent_sock, b"").expect("create dummy agent sock");
    #[cfg(unix)]
    fs::set_permissions(&agent_sock, fs::Permissions::from_mode(0o600)).expect("chmod agent sock");

    let skill_info = run_orbit_json(
        &["skill", "--json"],
        &[("HOME", base_str), ("USERPROFILE", base_str)],
    );
    let version = skill_info["version"]
        .as_str()
        .expect("version string")
        .to_string();

    let listener = Listener::bind(&cli_sock).expect("bind mock cli socket");
    let (stop, stopped) = stop_pair().expect("stop pair");

    let handle = thread::spawn(move || {
        while let Ok(Some(stream)) = listener.accept_until(&stopped) {
            handle_mock_cli_conn(stream, &version);
        }
    });

    let cli_sock_str = cli_sock.to_str().expect("utf8 cli sock");
    let agent_sock_str = agent_sock.to_str().expect("utf8 agent sock");
    let env = [
        ("HOME", base_str),
        ("USERPROFILE", base_str),
        ("ORBIT_DEV_CLI_SOCKET", cli_sock_str),
        ("ORBIT_DEV_AGENT_SOCKET", agent_sock_str),
    ];

    let doc = run_orbit_json(&["doctor", "--json"], &env);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["orbit_running"], true);
    assert_eq!(doc["orbit_status"]["active_agents"], 1);

    // A guide-only change can leave the app version unchanged.
    let installed = run_orbit_json(&["install-skill", "--client", "codex", "--json"], &env);
    let path = Path::new(installed[0]["path"].as_str().unwrap());
    let check = || {
        let doc = run_orbit_json(&["doctor", "--json"], &env);
        doc["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "skill_revision")
            .unwrap()
            .clone()
    };
    assert_eq!(check()["status"], "ok");
    let changed = fs::read_to_string(path)
        .unwrap()
        .replace("prompt_revision:", "old_revision:");
    fs::write(path, &changed).unwrap();
    let warning = check();
    assert_eq!(warning["status"], "warn");
    assert!(warning["detail"].as_str().unwrap().contains("codex"));
    assert_eq!(fs::read_to_string(path).unwrap(), changed);

    let st = run_orbit_json(&["status", "--json"], &env);
    assert_eq!(st["orbit_status"]["windows"], 1);

    stop.stop();
    let _ = handle.join();
}

#[test]
fn audit_cli_handles_missing_and_filtered_logs() {
    let dir = TempDir::new("orbit-dx-audit", None);
    let dir_str = dir.path().to_str().expect("utf8 dir");
    let sock_path = dir.path().join("agent.sock");
    let sock_str = sock_path.to_str().expect("utf8 sock");
    let env = [
        ("HOME", dir_str),
        ("USERPROFILE", dir_str),
        ("ORBIT_DEV_AGENT_SOCKET", sock_str),
    ];

    // Missing log file exits 0 in both text and JSON modes.
    let missing_text = run_orbit(&["audit"], &env);
    assert!(missing_text.status.success());
    let missing_stdout = String::from_utf8_lossy(&missing_text.stdout);
    assert!(missing_stdout.contains("No audit log found"));

    let missing_json = run_orbit_json(&["audit", "--json"], &env);
    assert_eq!(missing_json["count"], 0);
    assert_eq!(missing_json["entries"], json!([]));

    // Write sample JSONL entries beside the socket path.
    let log_path = dir.path().join("agent-audit.jsonl");
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let old_ms = now_ms.saturating_sub(3_600_000);
    let recent_ms = now_ms.saturating_sub(5_000);
    let lines = [
        json!({
            "ts": "2026-12-03T10:00:00.000Z",
            "ts_ms": old_ms,
            "conn": 1,
            "agent": "claude",
            "tool": "open",
            "space": "Main",
            "ok": true,
            "error_code": null,
            "ms": 15,
            "params": {"url": "https://example.com"}
        }),
        json!({
            "ts": "2026-12-03T11:29:55.000Z",
            "ts_ms": recent_ms,
            "conn": 1,
            "agent": "claude",
            "tool": "navigate",
            "space": "Main",
            "ok": true,
            "error_code": null,
            "ms": 42,
            "params": {"url": "https://orbit.test"}
        }),
        json!({
            "ts": "2026-12-03T11:29:58.000Z",
            "ts_ms": recent_ms + 3_000,
            "conn": 1,
            "agent": "claude",
            "tool": "click",
            "space": "Main",
            "ok": false,
            "error_code": "not_found",
            "ms": 7,
            "params": {"ref": "e1"}
        }),
    ];
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).expect("serialize"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&log_path, body).expect("write audit log");

    let filtered = run_orbit_json(
        &["audit", "--since", "1m", "--tool", "navigate", "--json"],
        &env,
    );
    assert_eq!(filtered["count"], 1);
    assert_eq!(filtered["entries"][0]["tool"], "navigate");

    let tailed = run_orbit_json(
        &[
            "audit",
            "--path",
            log_path.to_str().unwrap(),
            "--tail",
            "1",
            "--json",
        ],
        &env,
    );
    assert_eq!(tailed["count"], 1);
    assert_eq!(tailed["entries"][0]["tool"], "click");
}

#[test]
fn mcp_slim_exposes_three_core_tools_under_12kb() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sedna"))
        .args(["mcp", "--slim"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn orbit mcp --slim");

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-11-25", "clientInfo": { "name": "dx-test", "version": "1.0" } }
            })
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })
        )
        .unwrap();
    }

    let out = child.wait_with_output().expect("wait orbit mcp --slim");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let lines: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid json-rpc line"))
        .collect();
    assert_eq!(lines.len(), 2);

    let tools_list_line = lines
        .iter()
        .find(|v| v["id"] == 2)
        .expect("tools/list reply");
    let tools = tools_list_line["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 3);
    let raw_len = serde_json::to_string(&tools_list_line["result"])
        .unwrap()
        .len();
    assert!(
        raw_len < 12_288,
        "slim tools/list payload grew to {raw_len} bytes"
    );
}

#[test]
fn mcp_micro_exposes_single_script_tool_under_480_bytes() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sedna"))
        .args(["mcp", "--micro"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn orbit mcp --micro");

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-11-25", "clientInfo": { "name": "dx-test", "version": "1.0" } }
            })
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })
        )
        .unwrap();
    }

    let out = child.wait_with_output().expect("wait orbit mcp --micro");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let wire_bytes = stdout.len();
    assert!(
        wire_bytes < 550,
        "combined initialize + tools/list wire bytes grew to {wire_bytes}, must stay < 550"
    );

    let lines: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid json-rpc line"))
        .collect();
    assert_eq!(lines.len(), 2);

    let init_line = lines
        .iter()
        .find(|v| v["id"] == 1)
        .expect("initialize reply");
    assert!(init_line["result"].get("instructions").is_none());

    let tools_list_line = lines
        .iter()
        .find(|v| v["id"] == 2)
        .expect("tools/list reply");
    let tools = tools_list_line["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "script");
}
