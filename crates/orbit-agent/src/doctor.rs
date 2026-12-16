//! Diagnostics (`orbit doctor`) and live status (`orbit status`) for Orbit CLI & agents.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    client::Client,
    install::{self, CliInstallStatus},
    protocol,
    setup::{self, ClientStatus},
    skill::{self, SkillClient},
};

#[cfg(feature = "script")]
use crate::script::session_host::{self, SessionInfo};

/// Severity of one diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Ok,
    Warn,
    Fail,
}

/// One diagnostic check item produced by `doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckItem {
    pub id: &'static str,
    pub label: &'static str,
    #[serde(rename = "status")]
    pub state: CheckState,
    pub detail: String,
    pub hint: Option<String>,
}

impl CheckItem {
    /// Serializes this check item for JSON output.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn default_true() -> bool {
    true
}

/// Live status snapshot from `cli.sock` (`status` RPC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrbitLiveStatus {
    #[serde(rename = "orbit")]
    pub orbit_version: Option<String>,
    pub protocol: Option<u64>,
    pub agents_enabled: bool,
    #[serde(default = "default_true")]
    pub agents_quiet: bool,
    pub agent_socket: Option<PathBuf>,
    pub cli_socket: Option<PathBuf>,
    pub windows: u64,
    pub active_agents: u64,
    pub active_tasks: u64,
}

impl Default for OrbitLiveStatus {
    fn default() -> Self {
        Self {
            orbit_version: None,
            protocol: None,
            agents_enabled: false,
            agents_quiet: true,
            agent_socket: None,
            cli_socket: None,
            windows: 0,
            active_agents: 0,
            active_tasks: 0,
        }
    }
}

impl OrbitLiveStatus {
    /// Parses the JSON result returned by `cli.sock` `"status"`.
    pub fn from_rpc(val: &Value) -> Self {
        serde_json::from_value(val.clone()).unwrap_or_default()
    }

    /// Serializes the live status for JSON output.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Complete diagnostic report for `orbit doctor` / `orbit status`.
#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub cli_version: String,
    pub cli_install: CliInstallStatus,
    pub live: Result<OrbitLiveStatus, String>,
    pub agent_socket_path: Option<PathBuf>,
    pub agent_socket_mode: Option<u32>,
    pub mcp_clients: Vec<ClientStatus>,
    #[cfg(feature = "script")]
    pub sessions: Vec<SessionInfo>,
    pub checks: Vec<CheckItem>,
}

impl DoctorReport {
    /// Returns `true` if any check has [`CheckState::Fail`].
    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|c| c.state == CheckState::Fail)
    }

    /// Serializes the full diagnostic report to JSON.
    pub fn to_json(&self) -> Value {
        #[cfg(feature = "script")]
        let sessions_json: Vec<Value> = self
            .sessions
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "pid": s.pid,
                    "socket": s.socket.display().to_string(),
                    "log": s.log.display().to_string(),
                })
            })
            .collect();
        #[cfg(not(feature = "script"))]
        let sessions_json: Vec<Value> = Vec::new();

        json!({
            "ok": !self.has_failures(),
            "cli_version": self.cli_version,
            "cli_install": self.cli_install.to_json(),
            "orbit_running": self.live.is_ok(),
            "orbit_status": match &self.live {
                Ok(status) => status.to_json(),
                Err(err) => json!({ "error": err }),
            },
            "agent_socket": {
                "path": self.agent_socket_path.as_ref().map(|p| p.display().to_string()),
                "mode": self.agent_socket_mode.map(|m| format!("{m:04o}")),
            },
            "sessions": sessions_json,
            "mcp_clients": self.mcp_clients.iter().map(ClientStatus::to_json).collect::<Vec<_>>(),
            "checks": self.checks.iter().map(CheckItem::to_json).collect::<Vec<_>>(),
        })
    }

    /// Formats a human-readable diagnostic report for `sedna doctor`.
    pub fn format_doctor(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!("Sedna Doctor (sedna {})", self.cli_version));
        lines.push(String::new());
        for check in &self.checks {
            let tag = match check.state {
                CheckState::Ok => "[OK]  ",
                CheckState::Warn => "[WARN]",
                CheckState::Fail => "[FAIL]",
            };
            lines.push(format!("{tag} {}: {}", check.label, check.detail));
            if let Some(hint) = &check.hint {
                lines.push(format!("       Hint: {hint}"));
            }
        }

        #[cfg(feature = "script")]
        if !self.sessions.is_empty() {
            lines.push(String::new());
            lines.push("Active script sessions:".to_string());
            for s in &self.sessions {
                lines.push(format!(
                    "  - {} (pid {}, log: {})",
                    s.id,
                    s.pid,
                    s.log.display()
                ));
            }
        }

        lines.join("\n")
    }

    /// Formats a concise live summary for `orbit status`.
    pub fn format_status(&self) -> String {
        let mut lines = Vec::new();
        match &self.live {
            Ok(live) => {
                lines.push(format!(
                    "Sedna: running (v{}, {} window(s))",
                    live.orbit_version.as_deref().unwrap_or("unknown"),
                    live.windows
                ));
                lines.push(format!(
                    "Agents:        {} (quiet mode: {})",
                    if live.agents_enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    if live.agents_quiet { "on" } else { "off" }
                ));
                lines.push(format!(
                    "Active:        {} agent space(s), {} task(s)",
                    live.active_agents, live.active_tasks
                ));
            }
            Err(err) => {
                lines.push(format!("Sedna: not running ({err})"));
            }
        }

        let cli_state = if self.cli_install.installed {
            format!(
                "{}{}",
                self.cli_install
                    .link_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                if self.cli_install.in_path {
                    " (in PATH)"
                } else {
                    " (not in PATH)"
                }
            )
        } else {
            "not installed (run `sedna install-cli`)".to_string()
        };
        lines.push(format!("CLI symlink:   {cli_state}"));

        #[cfg(feature = "script")]
        lines.push(format!("Sessions:      {} active", self.sessions.len()));

        let configured: Vec<&str> = self
            .mcp_clients
            .iter()
            .filter(|c| c.configured)
            .map(|c| c.client.label())
            .collect();
        lines.push(format!(
            "MCP clients:   {}",
            if configured.is_empty() {
                "none configured".to_string()
            } else {
                configured.join(", ")
            }
        ));

        lines.join("\n")
    }
}

/// Runs live diagnostics against the current user environment.
pub fn collect_report() -> DoctorReport {
    let cli_version = env!("CARGO_PKG_VERSION").to_string();
    let cli_install = install::cli_install_status();
    let live = query_cli_status();
    let agent_socket_path = live
        .as_ref()
        .ok()
        .and_then(|s| s.agent_socket.clone())
        .or_else(protocol::socket_path);
    let agent_socket_mode = agent_socket_path.as_deref().and_then(read_socket_mode);
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let mcp_clients = home
        .as_deref()
        .map(setup::detect_clients)
        .unwrap_or_default();

    #[cfg(feature = "script")]
    let sessions = agent_socket_path
        .as_deref()
        .map(session_host::list_sessions)
        .unwrap_or_default();

    let mut report = evaluate_report(
        cli_version,
        cli_install,
        live,
        agent_socket_path,
        agent_socket_mode,
        mcp_clients,
        #[cfg(feature = "script")]
        sessions,
    );
    if let Some(home) = home {
        report.checks.push(check_installed_guides(&home));
    }
    report
}

fn check_installed_guides(home: &Path) -> CheckItem {
    let guide = skill::skill_markdown();
    let revision = skill::prompt_revision();
    let mut different = Vec::new();
    let mut checked = 0;
    for client in SkillClient::ALL {
        let path = client.skill_path(home);
        if !path.is_file() {
            continue;
        }
        checked += 1;
        if !fs::read_to_string(path).is_ok_and(|s| s.replace("\r\n", "\n") == guide) {
            different.push(client.id());
        }
    }
    let matched = different.is_empty();
    CheckItem {
        id: "skill_revision",
        label: "Sedna browser guide",
        state: if matched { CheckState::Ok } else { CheckState::Warn },
        detail: if matched {
            format!("CLI guide {revision}, {checked} installed copies checked")
        } else {
            format!("Different from CLI guide {revision} or unreadable: {}", different.join(", "))
        },
        hint: (!matched).then(|| "Check the MCP executable and any local edits. To refresh a client, run `sedna install-skill --client <name>` from the same build and reconnect MCP.".into()),
    }
}

/// Pure evaluation of collected inputs into a [`DoctorReport`].
pub fn evaluate_report(
    cli_version: String,
    cli_install: CliInstallStatus,
    live: Result<OrbitLiveStatus, String>,
    agent_socket_path: Option<PathBuf>,
    agent_socket_mode: Option<u32>,
    mcp_clients: Vec<ClientStatus>,
    #[cfg(feature = "script")] sessions: Vec<SessionInfo>,
) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. CLI binary & PATH
    checks.push(evaluate_cli_check(&cli_install));

    // 2. Orbit running & cli.sock status RPC + version match
    checks.push(evaluate_orbit_check(&cli_version, &live));

    // 3. Experimental Agents & agents_quiet
    if let Ok(status) = &live {
        checks.push(evaluate_agents_setting_check(status));
    }

    // 4. agent.sock existence & 0600 permissions
    checks.push(evaluate_agent_socket_check(
        agent_socket_path.as_deref(),
        agent_socket_mode,
        live.as_ref().ok(),
    ));

    // 5. MCP client configs
    checks.push(evaluate_mcp_clients_check(&mcp_clients));

    DoctorReport {
        cli_version,
        cli_install,
        live,
        agent_socket_path,
        agent_socket_mode,
        mcp_clients,
        #[cfg(feature = "script")]
        sessions,
        checks,
    }
}

fn evaluate_cli_check(cli_install: &CliInstallStatus) -> CheckItem {
    if cli_install.installed && cli_install.in_path {
        let path_str = cli_install
            .link_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "installed".to_string());
        CheckItem {
            id: "cli_path",
            label: "CLI binary & PATH",
            state: CheckState::Ok,
            detail: format!("{path_str} (in PATH)"),
            hint: None,
        }
    } else if cli_install.installed {
        let dir_hint = cli_install
            .link_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|d| format!("Add {} to PATH or run `sedna install-cli`.", d.display()))
            .unwrap_or_else(|| "Run `sedna install-cli`.".to_string());
        CheckItem {
            id: "cli_path",
            label: "CLI binary & PATH",
            state: CheckState::Warn,
            detail: "symlink exists, but its directory is not in PATH".to_string(),
            hint: Some(dir_hint),
        }
    } else {
        CheckItem {
            id: "cli_path",
            label: "CLI binary & PATH",
            state: CheckState::Warn,
            detail: "sedna symlink is not installed in PATH".to_string(),
            hint: Some(
                "Run `sedna install-cli` (or click Install CLI in Settings › Agents).".to_string(),
            ),
        }
    }
}

fn evaluate_orbit_check(cli_version: &str, live: &Result<OrbitLiveStatus, String>) -> CheckItem {
    match live {
        Ok(status) => match status.orbit_version.as_deref() {
            Some(ver) if ver == cli_version => CheckItem {
                id: "orbit_rpc",
                label: "Sedna (cli.sock)",
                state: CheckState::Ok,
                detail: format!("running v{ver}, {} window(s)", status.windows),
                hint: None,
            },
            Some(ver) => CheckItem {
                id: "orbit_rpc",
                label: "Sedna (cli.sock)",
                state: CheckState::Fail,
                detail: format!("version mismatch (Sedna v{ver} vs sedna CLI v{cli_version})"),
                hint: Some("Update Sedna and re-run `sedna install-cli`.".to_string()),
            },
            None => CheckItem {
                id: "orbit_rpc",
                label: "Sedna (cli.sock)",
                state: CheckState::Warn,
                detail: "connected, but Sedna did not report a version".to_string(),
                hint: None,
            },
        },
        Err(err) => CheckItem {
            id: "orbit_rpc",
            label: "Sedna (cli.sock)",
            state: CheckState::Fail,
            detail: format!("not reachable ({err})"),
            hint: Some("Launch Sedna and try again.".to_string()),
        },
    }
}

fn evaluate_agents_setting_check(status: &OrbitLiveStatus) -> CheckItem {
    if status.agents_enabled {
        CheckItem {
            id: "agents_setting",
            label: "Experimental Agents",
            state: CheckState::Ok,
            detail: format!(
                "enabled (quiet mode: {})",
                if status.agents_quiet { "on" } else { "off" }
            ),
            hint: None,
        }
    } else {
        CheckItem {
            id: "agents_setting",
            label: "Experimental Agents",
            state: CheckState::Warn,
            detail: "disabled (sedna import works; sedna mcp/run require enabling it)".to_string(),
            hint: Some("Enable Settings › Experimental › Let agents use Sedna.".to_string()),
        }
    }
}

fn evaluate_agent_socket_check(
    socket_path: Option<&Path>,
    mode: Option<u32>,
    live: Option<&OrbitLiveStatus>,
) -> CheckItem {
    let Some(path) = socket_path else {
        return CheckItem {
            id: "agent_socket",
            label: "Agent socket (agent.sock)",
            state: CheckState::Warn,
            detail: "could not determine agent.sock path".to_string(),
            hint: None,
        };
    };

    if cfg!(windows) && mode.is_none() {
        let pipe = crate::socket::pipe_name_for_path(path);
        let agents_on = live.is_some_and(|s| s.agents_enabled);
        return if agents_on {
            CheckItem {
                id: "agent_socket",
                label: "Agent socket (Named Pipe)",
                state: CheckState::Ok,
                detail: format!("{pipe} (owner-only ACL)"),
                hint: None,
            }
        } else {
            CheckItem {
                id: "agent_socket",
                label: "Agent socket (Named Pipe)",
                state: CheckState::Warn,
                detail: format!("not listening ({pipe})"),
                hint: Some("Turn on Settings › Experimental › Let agents use Sedna.".to_string()),
            }
        };
    }

    match mode {
        Some(0o600) => CheckItem {
            id: "agent_socket",
            label: "Agent socket (agent.sock)",
            state: CheckState::Ok,
            detail: format!("{} (mode 0600)", path.display()),
            hint: None,
        },
        Some(other) => CheckItem {
            id: "agent_socket",
            label: "Agent socket (agent.sock)",
            state: CheckState::Fail,
            detail: format!(
                "{} has unsafe mode {other:04o} (expected 0600)",
                path.display()
            ),
            hint: Some(
                "Restart Sedna so it recreates agent.sock with 0600 permissions.".to_string(),
            ),
        },
        None => {
            let agents_on = live.is_some_and(|s| s.agents_enabled);
            if agents_on {
                CheckItem {
                    id: "agent_socket",
                    label: "Agent socket (agent.sock)",
                    state: CheckState::Fail,
                    detail: format!(
                        "missing at {} even though Agents is enabled",
                        path.display()
                    ),
                    hint: Some(
                        "Toggle Settings › Experimental › Let agents use Sedna off and on."
                            .to_string(),
                    ),
                }
            } else {
                CheckItem {
                    id: "agent_socket",
                    label: "Agent socket (agent.sock)",
                    state: CheckState::Warn,
                    detail: format!("not listening at {}", path.display()),
                    hint: Some(
                        "Turn on Settings › Experimental › Let agents use Sedna.".to_string(),
                    ),
                }
            }
        }
    }
}

fn evaluate_mcp_clients_check(clients: &[ClientStatus]) -> CheckItem {
    let malformed: Vec<&str> = clients
        .iter()
        .filter(|c| c.error.is_some())
        .map(|c| c.client.label())
        .collect();
    if !malformed.is_empty() {
        return CheckItem {
            id: "mcp_clients",
            label: "MCP client configs",
            state: CheckState::Fail,
            detail: format!("malformed config in {}", malformed.join(", ")),
            hint: Some(
                "Fix the malformed JSON file(s) before running `sedna setup-mcp`.".to_string(),
            ),
        };
    }

    let configured: Vec<&str> = clients
        .iter()
        .filter(|c| c.configured)
        .map(|c| c.client.label())
        .collect();
    let unconfigured_detected: Vec<&str> = clients
        .iter()
        .filter(|c| c.detected && !c.configured)
        .map(|c| c.client.label())
        .collect();

    if !configured.is_empty() && unconfigured_detected.is_empty() {
        CheckItem {
            id: "mcp_clients",
            label: "MCP client configs",
            state: CheckState::Ok,
            detail: format!("configured for {}", configured.join(", ")),
            hint: None,
        }
    } else if !configured.is_empty() {
        CheckItem {
            id: "mcp_clients",
            label: "MCP client configs",
            state: CheckState::Warn,
            detail: format!(
                "configured: {}; unconfigured: {}",
                configured.join(", "),
                unconfigured_detected.join(", ")
            ),
            hint: Some(
                "Run `sedna setup-mcp` to configure remaining detected clients.".to_string(),
            ),
        }
    } else if !unconfigured_detected.is_empty() {
        CheckItem {
            id: "mcp_clients",
            label: "MCP client configs",
            state: CheckState::Warn,
            detail: format!(
                "detected {} without Sedna configured",
                unconfigured_detected.join(", ")
            ),
            hint: Some("Run `sedna setup-mcp`.".to_string()),
        }
    } else {
        CheckItem {
            id: "mcp_clients",
            label: "MCP client configs",
            state: CheckState::Warn,
            detail: "no MCP clients detected".to_string(),
            hint: Some("Run `sedna setup-mcp --client <name>` to configure one.".to_string()),
        }
    }
}

fn query_cli_status() -> Result<OrbitLiveStatus, String> {
    let Some(path) = protocol::cli_socket_path() else {
        return Err("HOME is not set".to_string());
    };
    let client = Client::connect(&path, "sedna doctor", env!("CARGO_PKG_VERSION"))
        .map_err(|err| err.message)?;
    let val = client
        .call("status", json!({}), Some(Duration::from_secs(3)))
        .map_err(|err| err.message)?;
    Ok(OrbitLiveStatus::from_rpc(&val))
}

#[cfg(unix)]
fn read_socket_mode(path: &Path) -> Option<u32> {
    fs::symlink_metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn read_socket_mode(_path: &Path) -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::McpClient;

    fn sample_cli_status(installed: bool, in_path: bool) -> CliInstallStatus {
        CliInstallStatus {
            installed,
            link_path: installed.then(|| PathBuf::from("/usr/local/bin/sedna")),
            target: installed
                .then(|| PathBuf::from("/Applications/Sedna.app/Contents/MacOS/sedna")),
            source: Some(PathBuf::from(
                "/Applications/Sedna.app/Contents/MacOS/sedna",
            )),
            in_path,
            points_to_source: installed,
        }
    }

    fn sample_live_status(version: &str, agents_enabled: bool) -> OrbitLiveStatus {
        OrbitLiveStatus {
            orbit_version: Some(version.to_string()),
            protocol: Some(1),
            agents_enabled,
            agents_quiet: true,
            agent_socket: Some(PathBuf::from("/tmp/orbit-test/agent.sock")),
            cli_socket: Some(PathBuf::from("/tmp/orbit-test/cli.sock")),
            windows: 2,
            active_agents: 1,
            active_tasks: 1,
        }
    }

    #[test]
    fn healthy_environment_passes_all_checks_and_serializes_json() {
        let version = env!("CARGO_PKG_VERSION").to_string();
        let report = evaluate_report(
            version.clone(),
            sample_cli_status(true, true),
            Ok(sample_live_status(&version, true)),
            Some(PathBuf::from("/tmp/orbit-test/agent.sock")),
            Some(0o600),
            vec![ClientStatus {
                client: McpClient::ClaudeCode,
                detected: true,
                configured: true,
                config_path: PathBuf::from("/tmp/.claude.json"),
                command: Some("/usr/local/bin/sedna".to_string()),
                error: None,
            }],
            #[cfg(feature = "script")]
            vec![],
        );

        assert!(!report.has_failures());
        assert!(report.checks.iter().all(|c| c.state == CheckState::Ok));
        let json = report.to_json();
        assert_eq!(json["ok"], json!(true));
        assert_eq!(json["orbit_running"], json!(true));
        assert_eq!(json["orbit_status"]["active_agents"], json!(1));
        assert_eq!(json["agent_socket"]["mode"], json!("0600"));
        assert!(report.format_doctor().contains("[OK]"));
        assert!(report.format_status().contains("Sedna: running"));
    }

    #[test]
    fn version_mismatch_and_unsafe_socket_mode_fail_with_hints() {
        let report = evaluate_report(
            env!("CARGO_PKG_VERSION").to_string(),
            sample_cli_status(false, false),
            Ok(sample_live_status("0.0.1-old", true)),
            Some(PathBuf::from("/tmp/orbit-test/agent.sock")),
            Some(0o644),
            vec![],
            #[cfg(feature = "script")]
            vec![],
        );

        assert!(report.has_failures());
        let rpc = report.checks.iter().find(|c| c.id == "orbit_rpc").unwrap();
        assert_eq!(rpc.state, CheckState::Fail);
        assert!(rpc.hint.is_some());

        let sock = report
            .checks
            .iter()
            .find(|c| c.id == "agent_socket")
            .unwrap();
        assert_eq!(sock.state, CheckState::Fail);
        assert!(sock.detail.contains("0644"));
    }
}
