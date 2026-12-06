//! Configure external MCP clients to launch `orbit mcp`.
//!
//! Supports Claude Code, Cursor, Antigravity, Codex, Gemini CLI, and Windsurf,
//! always creating a `.bak` backup before modifying an existing config file and
//! refusing to touch malformed JSON.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Map, Value};

use crate::{install, tools::McpMode};

/// Supported MCP client integrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpClient {
    ClaudeCode,
    Cursor,
    Antigravity,
    Codex,
    GeminiCli,
    Windsurf,
}

impl McpClient {
    /// All supported clients in display order.
    pub const ALL: &[Self] = &[
        Self::ClaudeCode,
        Self::Cursor,
        Self::Antigravity,
        Self::Codex,
        Self::GeminiCli,
        Self::Windsurf,
    ];

    /// Canonical CLI identifier for `--client`.
    pub fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Cursor => "cursor",
            Self::Antigravity => "antigravity",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::Windsurf => "windsurf",
        }
    }

    /// Human-readable client name.
    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Cursor => "Cursor",
            Self::Antigravity => "Antigravity",
            Self::Codex => "Codex",
            Self::GeminiCli => "Gemini CLI",
            Self::Windsurf => "Windsurf",
        }
    }

    /// Parses a client name (accepting canonical IDs and common short aliases).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" => Ok(Self::ClaudeCode),
            "cursor" => Ok(Self::Cursor),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "codex" => Ok(Self::Codex),
            "gemini-cli" | "gemini" => Ok(Self::GeminiCli),
            "windsurf" => Ok(Self::Windsurf),
            other => Err(format!(
                "Unknown MCP client {other:?}. Expected one of: claude-code, cursor, antigravity, codex, gemini-cli, windsurf, all"
            )),
        }
    }

    /// Path to the client's config file under `home`.
    pub fn config_path(self, home: &Path) -> PathBuf {
        match self {
            Self::ClaudeCode => home.join(".claude.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::Antigravity => home
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::GeminiCli => home.join(".gemini").join("settings.json"),
            Self::Windsurf => home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
        }
    }

    /// Whether the client appears installed under `home` (config file or app config dir exists).
    pub fn is_detected(self, home: &Path) -> bool {
        let cfg = self.config_path(home);
        if cfg.exists() {
            return true;
        }
        match self {
            Self::ClaudeCode => home.join(".claude").is_dir(),
            Self::Cursor => home.join(".cursor").is_dir(),
            Self::Antigravity => home.join(".gemini").join("antigravity").is_dir(),
            Self::Codex => home.join(".codex").is_dir(),
            Self::GeminiCli => home.join(".gemini").is_dir(),
            Self::Windsurf => home.join(".codeium").join("windsurf").is_dir(),
        }
    }

    fn is_toml(self) -> bool {
        matches!(self, Self::Codex)
    }
}

/// Detection and configuration status for one MCP client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientStatus {
    pub client: McpClient,
    pub detected: bool,
    pub configured: bool,
    pub config_path: PathBuf,
    pub command: Option<String>,
    pub error: Option<String>,
}

impl ClientStatus {
    /// Serializes the client status for JSON output.
    pub fn to_json(&self) -> Value {
        json!({
            "client": self.client.id(),
            "label": self.client.label(),
            "detected": self.detected,
            "configured": self.configured,
            "configPath": self.config_path.display().to_string(),
            "command": self.command,
            "error": self.error,
        })
    }
}

/// Result of applying (or dry-running) a setup or uninstall operation for one client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupOutcome {
    pub client: McpClient,
    pub config_path: PathBuf,
    pub action: &'static str,
    pub backup_path: Option<PathBuf>,
    pub dry_run: bool,
}

impl SetupOutcome {
    /// Serializes the outcome for JSON output.
    pub fn to_json(&self) -> Value {
        json!({
            "client": self.client.id(),
            "label": self.client.label(),
            "configPath": self.config_path.display().to_string(),
            "action": self.action,
            "backupPath": self.backup_path.as_ref().map(|p| p.display().to_string()),
            "dryRun": self.dry_run,
        })
    }
}

/// Resolves the default `orbit` command path to write into MCP configs.
///
/// Prefers the installed `orbit` PATH symlink if present, otherwise falls back
/// to the resolved current `orbit` binary.
pub fn default_mcp_command() -> Result<String, String> {
    let status = install::cli_install_status();
    if status.installed {
        if let Some(link) = status.link_path {
            return Ok(link.display().to_string());
        }
    }
    install::resolve_orbit_binary(None).map(|p| p.display().to_string())
}

/// Inspects all supported MCP clients under `home`.
pub fn detect_clients(home: &Path) -> Vec<ClientStatus> {
    McpClient::ALL
        .iter()
        .map(|&client| inspect_client(client, home))
        .collect()
}

/// Inspects a single MCP client under `home`.
pub fn inspect_client(client: McpClient, home: &Path) -> ClientStatus {
    let config_path = client.config_path(home);
    let detected = client.is_detected(home);
    if !config_path.is_file() {
        return ClientStatus {
            client,
            detected,
            configured: false,
            config_path,
            command: None,
            error: None,
        };
    }

    let raw = match fs::read_to_string(&config_path) {
        Ok(s) => s,
        Err(err) => {
            return ClientStatus {
                client,
                detected,
                configured: false,
                config_path,
                command: None,
                error: Some(format!("Failed to read config: {err}")),
            };
        }
    };

    if client.is_toml() {
        let cmd = read_codex_orbit_command(&raw);
        return ClientStatus {
            client,
            detected,
            configured: cmd.is_some(),
            config_path,
            command: cmd,
            error: None,
        };
    }

    match serde_json::from_str::<Value>(&raw) {
        Ok(val) => {
            let cmd = val
                .get("mcpServers")
                .and_then(|s| s.get("orbit"))
                .and_then(|o| o.get("command"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            ClientStatus {
                client,
                detected,
                configured: val.get("mcpServers").and_then(|s| s.get("orbit")).is_some(),
                config_path,
                command: cmd,
                error: None,
            }
        }
        Err(err) => ClientStatus {
            client,
            detected,
            configured: false,
            config_path,
            command: None,
            error: Some(format!("Malformed JSON: {err}")),
        },
    }
}

/// Configures `clients` (or all auto-detected clients if `clients` is empty)
/// under `home` to run `command` with `["mcp", "--slim"]` by default.
pub fn setup_clients(
    home: &Path,
    clients: &[McpClient],
    command: &str,
    dry_run: bool,
) -> Result<Vec<SetupOutcome>, String> {
    setup_clients_with_mode(home, clients, command, dry_run, McpMode::Slim)
}

/// Configures `clients` under `home` with either slim (`["mcp", "--slim"]`)
/// or full (`["mcp"]`) MCP args.
pub fn setup_clients_with_options(
    home: &Path,
    clients: &[McpClient],
    command: &str,
    dry_run: bool,
    slim: bool,
) -> Result<Vec<SetupOutcome>, String> {
    let mode = if slim { McpMode::Slim } else { McpMode::Full };
    setup_clients_with_mode(home, clients, command, dry_run, mode)
}

/// Configures `clients` under `home` with the requested [`McpMode`]
/// (`["mcp"]`, `["mcp", "--slim"]`, or `["mcp", "--micro"]`).
pub fn setup_clients_with_mode(
    home: &Path,
    clients: &[McpClient],
    command: &str,
    dry_run: bool,
    mode: McpMode,
) -> Result<Vec<SetupOutcome>, String> {
    let targets = resolve_targets(home, clients);
    let mut outcomes = Vec::with_capacity(targets.len());
    for client in targets {
        outcomes.push(setup_one(home, client, command, dry_run, mode)?);
    }
    Ok(outcomes)
}

/// Removes Orbit's MCP entry from `clients` (or all detected/configured clients
/// if `clients` is empty) under `home`.
pub fn uninstall_clients(
    home: &Path,
    clients: &[McpClient],
    dry_run: bool,
) -> Result<Vec<SetupOutcome>, String> {
    let targets = resolve_targets(home, clients);
    let mut outcomes = Vec::with_capacity(targets.len());
    for client in targets {
        outcomes.push(uninstall_one(home, client, dry_run)?);
    }
    Ok(outcomes)
}

fn resolve_targets(home: &Path, clients: &[McpClient]) -> Vec<McpClient> {
    if !clients.is_empty() {
        return clients.to_vec();
    }
    McpClient::ALL
        .iter()
        .copied()
        .filter(|c| c.is_detected(home))
        .collect()
}

fn setup_one(
    home: &Path,
    client: McpClient,
    command: &str,
    dry_run: bool,
    mode: McpMode,
) -> Result<SetupOutcome, String> {
    let path = client.config_path(home);
    let existed = path.is_file();
    let existing = if existed {
        Some(
            fs::read_to_string(&path)
                .map_err(|err| format!("Failed to read {}: {err}", path.display()))?,
        )
    } else {
        None
    };

    let (next_content, changed) = if client.is_toml() {
        update_codex_toml(existing.as_deref(), command, mode)
    } else {
        update_json_mcp(existing.as_deref(), &path, command, mode)?
    };

    let action = if !existed {
        "created"
    } else if changed {
        "updated"
    } else {
        "already_configured"
    };

    let backup_path = if changed && !dry_run {
        write_with_backup(&path, &next_content, existed)?
    } else {
        None
    };

    Ok(SetupOutcome {
        client,
        config_path: path,
        action,
        backup_path,
        dry_run,
    })
}

fn uninstall_one(home: &Path, client: McpClient, dry_run: bool) -> Result<SetupOutcome, String> {
    let path = client.config_path(home);
    if !path.is_file() {
        return Ok(SetupOutcome {
            client,
            config_path: path,
            action: "not_configured",
            backup_path: None,
            dry_run,
        });
    }

    let existing = fs::read_to_string(&path)
        .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;

    let (next_content, changed) = if client.is_toml() {
        remove_codex_toml(&existing)
    } else {
        remove_json_mcp(&existing, &path)?
    };

    if !changed {
        return Ok(SetupOutcome {
            client,
            config_path: path,
            action: "not_configured",
            backup_path: None,
            dry_run,
        });
    }

    let backup_path = if !dry_run {
        write_with_backup(&path, &next_content, true)?
    } else {
        None
    };

    Ok(SetupOutcome {
        client,
        config_path: path,
        action: "removed",
        backup_path,
        dry_run,
    })
}

fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

pub(crate) fn write_with_backup(
    path: &Path,
    content: &str,
    existed: bool,
) -> Result<Option<PathBuf>, String> {
    let backup = if existed {
        let bak = backup_path_for(path);
        fs::copy(path, &bak)
            .map_err(|err| format!("Failed to create backup {}: {err}", bak.display()))?;
        Some(bak)
    } else {
        None
    };

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create directory {}: {err}", parent.display()))?;
    }

    fs::write(path, content).map_err(|err| format!("Failed to write {}: {err}", path.display()))?;
    Ok(backup)
}

fn mcp_args(mode: McpMode) -> &'static [&'static str] {
    match mode {
        McpMode::Full => &["mcp"],
        McpMode::Slim => &["mcp", "--slim"],
        McpMode::Micro => &["mcp", "--micro"],
    }
}

fn update_json_mcp(
    existing: Option<&str>,
    path: &Path,
    command: &str,
    mode: McpMode,
) -> Result<(String, bool), String> {
    let mut root: Value = match existing {
        None => Value::Object(Map::new()),
        Some(raw) if raw.trim().is_empty() => Value::Object(Map::new()),
        Some(raw) => serde_json::from_str(raw).map_err(|err| {
            format!(
                "Refusing to modify malformed JSON in {}: {err}",
                path.display()
            )
        })?,
    };

    let root_obj = root.as_object_mut().ok_or_else(|| {
        format!(
            "Refusing to modify {}: top-level JSON value must be an object",
            path.display()
        )
    })?;

    let desired = json!({
        "command": command,
        "args": mcp_args(mode),
    });

    if let Some(existing_servers) = root_obj.get("mcpServers") {
        if !existing_servers.is_object() {
            return Err(format!(
                "Refusing to modify {}: `mcpServers` must be a JSON object",
                path.display()
            ));
        }
    }

    let servers = root_obj
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| format!("`mcpServers` in {} is not an object", path.display()))?;

    let unchanged = servers.get("orbit").is_some_and(|v| v == &desired);
    if unchanged {
        return Ok((existing.unwrap_or_default().to_string(), false));
    }

    servers.insert("orbit".to_string(), desired);
    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|err| format!("Failed to serialize JSON for {}: {err}", path.display()))?;
    rendered.push('\n');
    Ok((rendered, true))
}

fn remove_json_mcp(existing: &str, path: &Path) -> Result<(String, bool), String> {
    if existing.trim().is_empty() {
        return Ok((existing.to_string(), false));
    }
    let mut root: Value = serde_json::from_str(existing).map_err(|err| {
        format!(
            "Refusing to modify malformed JSON in {}: {err}",
            path.display()
        )
    })?;
    let Some(root_obj) = root.as_object_mut() else {
        return Err(format!(
            "Refusing to modify {}: top-level JSON value must be an object",
            path.display()
        ));
    };
    let Some(servers) = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
    else {
        return Ok((existing.to_string(), false));
    };
    if servers.remove("orbit").is_none() {
        return Ok((existing.to_string(), false));
    }
    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|err| format!("Failed to serialize JSON for {}: {err}", path.display()))?;
    rendered.push('\n');
    Ok((rendered, true))
}

fn toml_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn codex_orbit_section(command: &str, mode: McpMode) -> Vec<String> {
    let args = match mode {
        McpMode::Full => "[\"mcp\"]",
        McpMode::Slim => "[\"mcp\", \"--slim\"]",
        McpMode::Micro => "[\"mcp\", \"--micro\"]",
    };
    vec![
        "[mcp_servers.orbit]".to_string(),
        format!("command = \"{}\"", toml_escape_string(command)),
        format!("args = {args}"),
    ]
}

fn is_toml_section_header(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('[') && !trimmed.starts_with("[[") && trimmed.ends_with(']') {
        Some(trimmed[1..trimmed.len() - 1].trim())
    } else {
        None
    }
}

fn find_toml_section_bounds(lines: &[&str], section: &str) -> Option<(usize, usize)> {
    let start = lines
        .iter()
        .position(|line| is_toml_section_header(line) == Some(section))?;
    let mut end = start + 1;
    while end < lines.len() {
        let trimmed = lines[end].trim();
        if (trimmed.starts_with('[') && trimmed.ends_with(']')) || trimmed.starts_with("[[") {
            break;
        }
        end += 1;
    }
    Some((start, end))
}

fn read_codex_orbit_command(raw: &str) -> Option<String> {
    let lines: Vec<&str> = raw.lines().collect();
    let (start, end) = find_toml_section_bounds(&lines, "mcp_servers.orbit")?;
    for line in &lines[start + 1..end] {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("command") {
            let rest = rest.trim_start();
            if let Some(rhs) = rest.strip_prefix('=') {
                let rhs = rhs.trim();
                if let Some(inner) = rhs.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    return Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"));
                }
            }
        }
    }
    None
}

fn update_codex_toml(existing: Option<&str>, command: &str, mode: McpMode) -> (String, bool) {
    let section_lines = codex_orbit_section(command, mode);
    let Some(raw) = existing else {
        let mut rendered = section_lines.join("\n");
        rendered.push('\n');
        return (rendered, true);
    };
    if raw.trim().is_empty() {
        let mut rendered = section_lines.join("\n");
        rendered.push('\n');
        let changed = raw != rendered;
        return (rendered, changed);
    }

    let lines: Vec<&str> = raw.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 4);
    if let Some((start, end)) = find_toml_section_bounds(&lines, "mcp_servers.orbit") {
        for line in &lines[..start] {
            out.push((*line).to_string());
        }
        out.extend(section_lines);
        if end < lines.len() {
            out.push(String::new());
            for line in &lines[end..] {
                out.push((*line).to_string());
            }
        }
    } else {
        for line in &lines {
            out.push((*line).to_string());
        }
        if !out.last().is_some_and(|l| l.trim().is_empty()) {
            out.push(String::new());
        }
        out.extend(section_lines);
    }

    let mut rendered = out.join("\n");
    rendered.push('\n');
    let changed = rendered != raw;
    (rendered, changed)
}

fn remove_codex_toml(raw: &str) -> (String, bool) {
    let lines: Vec<&str> = raw.lines().collect();
    let Some((start, end)) = find_toml_section_bounds(&lines, "mcp_servers.orbit") else {
        return (raw.to_string(), false);
    };

    let mut out: Vec<String> = Vec::new();
    let prefix_end = if start > 0 && lines[start - 1].trim().is_empty() && end == lines.len() {
        start - 1
    } else {
        start
    };
    for line in &lines[..prefix_end] {
        out.push((*line).to_string());
    }
    for line in &lines[end..] {
        out.push((*line).to_string());
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let mut rendered = out.join("\n");
    if !rendered.is_empty() {
        rendered.push('\n');
    }
    (rendered, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::socket::tests::Folder;

    #[test]
    fn json_clients_create_merge_idempotent_backup_dry_run_and_uninstall() {
        let home = Folder::new("mcp-json");
        let cmd = "/usr/local/bin/orbit";

        for client in [
            McpClient::ClaudeCode,
            McpClient::Cursor,
            McpClient::Antigravity,
            McpClient::GeminiCli,
            McpClient::Windsurf,
        ] {
            let cfg = client.config_path(&home.0);

            // Dry-run on missing file leaves disk untouched.
            let dry = setup_clients(&home.0, &[client], cmd, true).unwrap();
            assert_eq!(dry[0].action, "created");
            assert!(!cfg.exists());

            // Fresh create.
            let created = setup_clients(&home.0, &[client], cmd, false).unwrap();
            assert_eq!(created[0].action, "created");
            assert!(created[0].backup_path.is_none());
            assert!(cfg.exists());

            // Idempotent re-run does not modify or create backup.
            let again = setup_clients(&home.0, &[client], cmd, false).unwrap();
            assert_eq!(again[0].action, "already_configured");
            assert!(again[0].backup_path.is_none());

            // Merge with existing unrelated servers and verify backup is created.
            fs::write(
                &cfg,
                serde_json::to_string_pretty(&json!({
                    "theme": "dark",
                    "mcpServers": {
                        "other": { "command": "npx", "args": ["other"] }
                    }
                }))
                .unwrap(),
            )
            .unwrap();

            let merged = setup_clients(&home.0, &[client], cmd, false).unwrap();
            assert_eq!(merged[0].action, "updated");
            let bak = merged[0].backup_path.as_ref().unwrap();
            assert!(bak.exists());

            let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
            assert_eq!(parsed["theme"], json!("dark"));
            assert_eq!(parsed["mcpServers"]["other"]["command"], json!("npx"));
            assert_eq!(parsed["mcpServers"]["orbit"]["command"], json!(cmd));
            assert_eq!(
                parsed["mcpServers"]["orbit"]["args"],
                json!(["mcp", "--slim"])
            );

            // --full switches to full 43-tool args.
            let full = setup_clients_with_options(&home.0, &[client], cmd, false, false).unwrap();
            assert_eq!(full[0].action, "updated");
            let parsed_full: Value =
                serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
            assert_eq!(parsed_full["mcpServers"]["orbit"]["args"], json!(["mcp"]));

            // --micro switches to 1-tool Code Mode args.
            let micro =
                setup_clients_with_mode(&home.0, &[client], cmd, false, McpMode::Micro).unwrap();
            assert_eq!(micro[0].action, "updated");
            let parsed_micro: Value =
                serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
            assert_eq!(
                parsed_micro["mcpServers"]["orbit"]["args"],
                json!(["mcp", "--micro"])
            );

            // Uninstall removes only `orbit`.
            let removed = uninstall_clients(&home.0, &[client], false).unwrap();
            assert_eq!(removed[0].action, "removed");
            let after: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
            assert_eq!(after["mcpServers"]["other"]["command"], json!("npx"));
            assert!(after["mcpServers"].get("orbit").is_none());
        }
    }

    #[test]
    fn malformed_json_is_refused_without_modifying_file() {
        let home = Folder::new("mcp-bad-json");
        let cfg = McpClient::Cursor.config_path(&home.0);
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        fs::write(&cfg, "{ not valid json ").unwrap();

        let err = setup_clients(&home.0, &[McpClient::Cursor], "/usr/local/bin/orbit", false)
            .unwrap_err();
        assert!(err.contains("malformed JSON"), "{err}");
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "{ not valid json ");

        let statuses = detect_clients(&home.0);
        let cursor = statuses
            .iter()
            .find(|s| s.client == McpClient::Cursor)
            .unwrap();
        assert!(cursor.error.is_some());
        assert!(!cursor.configured);
    }

    #[test]
    fn codex_toml_preserves_comments_other_sections_and_uninstalls_cleanly() {
        let home = Folder::new("mcp-codex");
        let cfg = McpClient::Codex.config_path(&home.0);
        let cmd = "/Applications/Orbit Browser.app/Contents/MacOS/orbit";

        // Fresh create.
        let res = setup_clients(&home.0, &[McpClient::Codex], cmd, false).unwrap();
        assert_eq!(res[0].action, "created");
        let first_text = fs::read_to_string(&cfg).unwrap();
        assert!(first_text.contains("[mcp_servers.orbit]"));
        assert!(first_text.contains("args = [\"mcp\", \"--slim\"]"));

        // Idempotent.
        let again = setup_clients(&home.0, &[McpClient::Codex], cmd, false).unwrap();
        assert_eq!(again[0].action, "already_configured");

        // Merge with existing comments & sections.
        let existing = "\
# Codex config
model = \"o3\"

[mcp_servers.other]
command = \"other-mcp\"
args = [\"serve\"]
";
        fs::write(&cfg, existing).unwrap();
        let merged = setup_clients(&home.0, &[McpClient::Codex], cmd, false).unwrap();
        assert_eq!(merged[0].action, "updated");
        assert!(merged[0].backup_path.as_ref().unwrap().exists());

        let updated_text = fs::read_to_string(&cfg).unwrap();
        assert!(updated_text.contains("# Codex config"));
        assert!(updated_text.contains("[mcp_servers.other]"));
        assert!(updated_text.contains("[mcp_servers.orbit]"));

        // Uninstall removes only [mcp_servers.orbit].
        let removed = uninstall_clients(&home.0, &[McpClient::Codex], false).unwrap();
        assert_eq!(removed[0].action, "removed");
        let final_text = fs::read_to_string(&cfg).unwrap();
        assert!(final_text.contains("# Codex config"));
        assert!(final_text.contains("[mcp_servers.other]"));
        assert!(!final_text.contains("[mcp_servers.orbit]"));

        // --micro writes ["mcp", "--micro"] to Codex TOML.
        let micro =
            setup_clients_with_mode(&home.0, &[McpClient::Codex], cmd, false, McpMode::Micro)
                .unwrap();
        assert_eq!(micro[0].action, "updated");
        let micro_text = fs::read_to_string(&cfg).unwrap();
        assert!(micro_text.contains("args = [\"mcp\", \"--micro\"]"));
    }
}
