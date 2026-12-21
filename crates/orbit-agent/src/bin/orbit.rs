//! `orbit`: command-line interface for the Orbit Browser open on this Mac.
//!
//!     orbit mcp                                  an MCP server on stdin and stdout
//!     orbit run [-e <code> | <file>] [options]   run a JavaScript workflow against Orbit
//!     orbit session <list | close <id>>          manage persistent script sessions
//!     orbit call <tool> [json]                   one agent tool call
//!     orbit tools                                list MCP agent tools
//!     orbit import list [--data-path <dir>]      list detected browsers and profiles
//!     orbit import --browser <name> [...]        import cookies, bookmarks, history, extensions

use std::process::ExitCode;

#[cfg(test)]
use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};

use std::time::Duration;
#[cfg(feature = "script")]
use std::{io::Read, sync::Arc};

#[cfg(feature = "script")]
use orbit_agent::script::{
    session_host, ScriptOutput, ScriptRequest, SessionManager, MAX_TIMEOUT_MS,
};
use orbit_agent::{
    audit, client::Client, doctor, install, mcp, protocol, record, setup, skill, skills_store,
    tools, webhook,
};
use serde_json::{json, Value};

const DEFAULT_CLI_TIMEOUT_MS: u64 = 60_000;
const MAX_CLI_TIMEOUT_MS: u64 = 600_000;

const IMPORT_USAGE: &str = "\
sedna import - Import data from other browsers into the running Sedna

Usage:
  sedna import list [--data-path <dir>] [--json]
  sedna import --browser <browser> [--profile <dir-name> ...] [--data-path <dir>]
               [--browser <browser> [--profile <dir-name> ...] [--data-path <dir>] ...]
               [--only <cookies,bookmarks,history,extensions>]
               [--target <current|new-space|space:ID>] [--json]";

#[derive(Debug, Clone, PartialEq, Eq)]
struct BrowserBlock {
    browser: String,
    profiles: Vec<String>,
    data_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ImportCommand {
    Help,
    List {
        data_path: Option<String>,
        json: bool,
    },
    Run {
        blocks: Vec<BrowserBlock>,
        cookies: bool,
        bookmarks: bool,
        history: bool,
        extensions: bool,
        placement: String,
        json: bool,
    },
}

fn parse_import_args(args: &[&str]) -> Result<ImportCommand, String> {
    if args.is_empty() || matches!(args, ["help" | "--help" | "-h"]) {
        return Ok(ImportCommand::Help);
    }

    if args[0] == "list" {
        let mut data_path = None;
        let mut json_out = false;
        let mut i = 1;
        while i < args.len() {
            match args[i] {
                "--json" => {
                    json_out = true;
                    i += 1;
                }
                "--data-path" => {
                    let val = args
                        .get(i + 1)
                        .ok_or_else(|| "--data-path requires a directory path".to_string())?;
                    if val.is_empty() {
                        return Err("--data-path cannot be empty".into());
                    }
                    data_path = Some((*val).to_string());
                    i += 2;
                }
                "--help" | "-h" => return Ok(ImportCommand::Help),
                other => return Err(format!("unknown option for `sedna import list`: {other}")),
            }
        }
        return Ok(ImportCommand::List {
            data_path,
            json: json_out,
        });
    }

    let mut blocks: Vec<BrowserBlock> = Vec::new();
    let mut only: Option<Vec<String>> = None;
    let mut placement = "current".to_string();
    let mut json_out = false;
    let mut i = 0;

    while i < args.len() {
        match args[i] {
            "--help" | "-h" => return Ok(ImportCommand::Help),
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--browser" => {
                let name = args
                    .get(i + 1)
                    .ok_or_else(|| "--browser requires a browser key".to_string())?;
                if name.starts_with('-') || name.is_empty() {
                    return Err("--browser requires a browser key".into());
                }
                blocks.push(BrowserBlock {
                    browser: (*name).to_string(),
                    profiles: Vec::new(),
                    data_path: None,
                });
                i += 2;
            }
            "--profile" => {
                let block = blocks
                    .last_mut()
                    .ok_or_else(|| "--profile must follow a --browser option".to_string())?;
                i += 1;
                let start = i;
                while i < args.len() && !args[i].starts_with("--") {
                    block.profiles.push(args[i].to_string());
                    i += 1;
                }
                if i == start {
                    return Err("--profile requires at least one profile name".into());
                }
            }
            "--data-path" => {
                let block = blocks
                    .last_mut()
                    .ok_or_else(|| "--data-path must follow a --browser option".to_string())?;
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "--data-path requires a directory path".to_string())?;
                if val.is_empty() {
                    return Err("--data-path cannot be empty".into());
                }
                block.data_path = Some((*val).to_string());
                i += 2;
            }
            "--only" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "--only requires a comma-separated list".to_string())?;
                let items: Vec<String> = val
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                if items.is_empty() {
                    return Err("--only cannot be empty".into());
                }
                for item in &items {
                    if !matches!(
                        item.as_str(),
                        "cookies" | "bookmarks" | "history" | "extensions"
                    ) {
                        return Err(format!(
                            "unknown --only item {item:?}; expected cookies, bookmarks, history, or extensions"
                        ));
                    }
                }
                only = Some(items);
                i += 2;
            }
            "--target" => {
                let val = args.get(i + 1).ok_or_else(|| {
                    "--target requires current, new-space, or space:<id>".to_string()
                })?;
                if *val != "current"
                    && *val != "new-space"
                    && val
                        .strip_prefix("space:")
                        .and_then(|id| id.parse::<u64>().ok())
                        .is_none()
                {
                    return Err(format!(
                        "invalid --target {val:?}; expected current, new-space, or space:<id>"
                    ));
                }
                placement = (*val).to_string();
                i += 2;
            }
            other => return Err(format!("unknown option: {other}")),
        }
    }

    if blocks.is_empty() {
        return Err("at least one --browser <key> is required (or run `sedna import list`)".into());
    }

    let (cookies, bookmarks, history, extensions) = match only {
        Some(items) => (
            items.iter().any(|s| s == "cookies"),
            items.iter().any(|s| s == "bookmarks"),
            items.iter().any(|s| s == "history"),
            items.iter().any(|s| s == "extensions"),
        ),
        None => (true, true, true, true),
    };

    Ok(ImportCommand::Run {
        blocks,
        cookies,
        bookmarks,
        history,
        extensions,
        placement,
        json: json_out,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RunSource {
    Eval(String),
    File(String),
    Stdin,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum RunCommand {
    Help,
    Exec {
        source: RunSource,
        session: Option<String>,
        space: Option<String>,
        task_id: Option<String>,
        reset: bool,
        timeout_ms: u64,
        json: bool,
    },
}

#[derive(Parser, Debug, Clone)]
#[command(
    name = "sedna run",
    about = "Run a JavaScript workflow in Sedna's embedded QuickJS-NG runtime"
)]
struct RunArgs {
    /// Inline JavaScript source to execute
    #[arg(
        short = 'e',
        long = "eval",
        value_name = "CODE",
        conflicts_with = "file"
    )]
    eval: Option<String>,
    /// Persist top-level variables and Page handles across runs (default: $SEDNA_SESSION)
    #[arg(long, value_name = "ID")]
    session: Option<String>,
    /// Target Space name or id to attach before running (default: $SEDNA_SPACE)
    #[arg(long, value_name = "NAME_OR_ID")]
    space: Option<String>,
    /// Target persistent task id to claim/attach before running (default: $SEDNA_TASK_ID)
    #[arg(long = "task-id", value_name = "ID")]
    task_id: Option<String>,
    /// Reset the named session before running
    #[arg(long)]
    reset: bool,
    /// Execution timeout in milliseconds (100-600000)
    #[arg(long, value_name = "MS", default_value_t = DEFAULT_CLI_TIMEOUT_MS)]
    timeout_ms: u64,
    /// Print JSON { value, logs, duration_ms }
    #[arg(long)]
    json: bool,
    /// JavaScript file to execute (reads stdin if omitted)
    file: Option<String>,
}

struct RunParts {
    source: RunSource,
    session: Option<String>,
    space: Option<String>,
    task_id: Option<String>,
    reset: bool,
    timeout_ms: u64,
    json: bool,
}

fn normalize_binding_arg(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
}

fn resolve_arg_with_env(cli: Option<String>, env: Option<String>) -> Option<String> {
    normalize_binding_arg(cli).or_else(|| normalize_binding_arg(env))
}

#[cfg(feature = "script")]
fn space_or_env(space: Option<String>) -> Option<String> {
    resolve_arg_with_env(space, std::env::var("SEDNA_SPACE").ok())
}

#[cfg(feature = "script")]
fn task_id_or_env(task_id: Option<String>) -> Option<String> {
    resolve_arg_with_env(task_id, std::env::var("SEDNA_TASK_ID").ok())
}

impl RunArgs {
    fn validate(&self) -> Result<(), String> {
        if self
            .session
            .as_deref()
            .is_some_and(|s| s.is_empty() || s.starts_with('-'))
        {
            return Err("--session requires a non-empty session id".into());
        }
        if self
            .space
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.trim().starts_with('-'))
        {
            return Err("--space requires a non-empty space name or id".into());
        }
        if self
            .task_id
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.trim().starts_with('-'))
        {
            return Err("--task-id requires a non-empty task id".into());
        }
        Ok(())
    }

    fn into_parts(self) -> RunParts {
        let source = match (self.eval, self.file) {
            (Some(code), _) => RunSource::Eval(code),
            (None, Some(path)) => RunSource::File(path),
            (None, None) => RunSource::Stdin,
        };
        RunParts {
            source,
            session: self.session,
            space: normalize_binding_arg(self.space),
            task_id: normalize_binding_arg(self.task_id),
            reset: self.reset,
            timeout_ms: self.timeout_ms.clamp(100, MAX_CLI_TIMEOUT_MS),
            json: self.json,
        }
    }
}

#[cfg(test)]
fn parse_run_args(args: &[&str]) -> Result<RunCommand, String> {
    match RunArgs::try_parse_from(std::iter::once("run").chain(args.iter().copied())) {
        Ok(a) => {
            a.validate()?;
            let parts = a.into_parts();
            Ok(RunCommand::Exec {
                source: parts.source,
                session: parts.session,
                space: parts.space,
                task_id: parts.task_id,
                reset: parts.reset,
                timeout_ms: parts.timeout_ms,
                json: parts.json,
            })
        }
        Err(e) if e.kind() == ErrorKind::DisplayHelp => Ok(RunCommand::Help),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
enum SessionSub {
    /// List active persistent script sessions
    List {
        #[arg(long)]
        json: bool,
    },
    /// Close a persistent script session
    Close {
        #[arg(value_name = "ID")]
        id: String,
    },
}

#[derive(Parser, Debug, Clone)]
struct SessionArgs {
    #[command(subcommand)]
    sub: Option<SessionSub>,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionCommand {
    Help,
    List { json: bool },
    Close { id: String },
}

#[cfg(test)]
fn parse_session_args(args: &[&str]) -> Result<SessionCommand, String> {
    match SessionArgs::try_parse_from(std::iter::once("session").chain(args.iter().copied())) {
        Ok(a) => match a.sub {
            None => Ok(SessionCommand::Help),
            Some(SessionSub::List { json }) => Ok(SessionCommand::List { json }),
            Some(SessionSub::Close { id }) => Ok(SessionCommand::Close { id }),
        },
        Err(e) if e.kind() == ErrorKind::DisplayHelp => Ok(SessionCommand::Help),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Parser)]
#[command(
    name = "sedna",
    version,
    about = "Command-line interface for Sedna.",
    after_help = "For `sedna import`, Sedna only needs to be running (Experimental Agents is not required).\nFor `sedna mcp` / `sedna run` / `sedna call`, turn on Settings › Experimental › Let agents use Sedna."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve MCP over stdio (Slim exposes script, hand_off and wait_for_control)
    Mcp {
        /// The default; kept so configurations written as `mcp --slim` still work
        #[arg(long, hide = true, conflicts_with_all = ["micro", "full"])]
        slim: bool,
        /// Expose only the `script` tool
        #[arg(long, conflicts_with_all = ["slim", "full"])]
        micro: bool,
        /// Expose every tool
        #[arg(long, conflicts_with_all = ["slim", "micro"])]
        full: bool,
    },
    /// Run a JavaScript workflow in Sedna's embedded QuickJS-NG runtime
    Run(RunArgs),
    /// Manage persistent script sessions
    Session(SessionArgs),
    #[command(name = "__session-host", hide = true)]
    SessionHost { id: String },
    /// Call one agent tool, with its arguments as a JSON object
    Call {
        tool: String,
        #[arg(default_value = "{}")]
        json: String,
    },
    /// List the agent tools
    Tools,
    /// Install or remove the `sedna` symlink in PATH
    #[command(name = "install-cli")]
    InstallCli(InstallCliArgs),
    /// Configure MCP clients (defaults to --slim)
    #[command(name = "setup-mcp")]
    SetupMcp(SetupMcpArgs),
    /// Print built-in SKILL.md or manage compiled local skills
    Skill(SkillCliArgs),
    /// Record GUI browser interactions into a local QuickJS skill
    Record(RecordArgs),
    /// Install or remove the built-in Sedna skill
    #[command(name = "install-skill")]
    InstallSkill(InstallSkillArgs),
    /// Check Sedna CLI, sockets, sessions, and MCP client setup
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Show live Sedna & agent status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Inspect the local JSONL agent tool call audit log
    Audit(AuditArgs),
    /// Inspect available Spaces, profiles, cookie domains, and vault credentials
    Context(ContextArgs),
    /// Collect authenticated page/API data from one or more URLs
    Collect(CollectArgs),
    /// Manage profile-scoped vault authentication without exposing plaintext secrets
    Auth(AuthArgs),
    /// Watch a URL for selector, text, or network conditions and optionally emit a webhook
    Watch(WatchArgs),
    /// Import data from other browsers into the running Sedna
    #[command(disable_help_flag = true)]
    Import {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = if err.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
            let _ = err.print();
            return code;
        }
    };
    match cli.command {
        Command::Mcp { micro, full, .. } => serve(if micro {
            mcp::McpMode::Micro
        } else if full {
            mcp::McpMode::Full
        } else {
            mcp::McpMode::Slim
        }),
        Command::Run(args) => run_script_cli(args),
        Command::Session(args) => run_session_cli(args),
        Command::SessionHost { id } => run_session_host(&id),
        Command::Call { tool, json } => call(&tool, &json),
        Command::Tools => list(),
        Command::InstallCli(opts) => run_install_cli(opts),
        Command::SetupMcp(opts) => run_setup_mcp(opts),
        Command::Skill(args) => run_skill_cli(args),
        Command::Record(opts) => run_record_cli(opts),
        Command::InstallSkill(opts) => run_install_skill_cli(opts),
        Command::Doctor { json } => run_health_cli(json, true),
        Command::Status { json } => run_health_cli(json, false),
        Command::Audit(args) => run_audit_cli(args),
        Command::Context(args) => run_context_cli(args),
        Command::Collect(args) => run_collect_cli(args),
        Command::Auth(args) => run_auth_cli(args),
        Command::Watch(args) => run_watch_cli(args),
        Command::Import { args } => {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            run_import_cli(&refs)
        }
    }
}

fn socket() -> Result<std::path::PathBuf, ExitCode> {
    protocol::socket_path().ok_or_else(|| {
        eprintln!("sedna: HOME isn't set, so Sedna's folder can't be found");
        ExitCode::FAILURE
    })
}

fn cli_socket() -> Result<std::path::PathBuf, ExitCode> {
    protocol::cli_socket_path().ok_or_else(|| {
        eprintln!("sedna: HOME isn't set, so Sedna's folder can't be found");
        ExitCode::FAILURE
    })
}

fn connect_cli() -> Result<Client, ExitCode> {
    let path = cli_socket()?;
    Client::connect(&path, "sedna import", env!("CARGO_PKG_VERSION")).map_err(|error| {
        eprintln!(
            "sedna import: could not reach Sedna ({}). Make sure Sedna is running.",
            error.message
        );
        ExitCode::FAILURE
    })
}

fn run_import_cli(args: &[&str]) -> ExitCode {
    let command = match parse_import_args(args) {
        Ok(cmd) => cmd,
        Err(message) => {
            eprintln!("sedna import: {message}\n\n{IMPORT_USAGE}");
            return ExitCode::from(2);
        }
    };
    match command {
        ImportCommand::Help => {
            println!("{IMPORT_USAGE}");
            ExitCode::SUCCESS
        }
        ImportCommand::List { data_path, json } => {
            let client = match connect_cli() {
                Ok(client) => client,
                Err(code) => return code,
            };
            let params = json!({ "dataPath": data_path });
            match client.call("import_list", params, Some(Duration::from_secs(30))) {
                Ok(answer) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&answer).unwrap_or_default()
                        );
                    } else {
                        print_import_list(&answer);
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("sedna import: {} ({})", error.message, error.code);
                    ExitCode::FAILURE
                }
            }
        }
        ImportCommand::Run {
            blocks,
            cookies,
            bookmarks,
            history,
            extensions,
            placement,
            json,
        } => {
            let client = match connect_cli() {
                Ok(client) => client,
                Err(code) => return code,
            };
            let blocks_json: Vec<Value> = blocks
                .iter()
                .map(|b| {
                    json!({
                        "browser": b.browser,
                        "profiles": b.profiles,
                        "dataPath": b.data_path,
                    })
                })
                .collect();
            let params = json!({
                "blocks": blocks_json,
                "cookies": cookies,
                "bookmarks": bookmarks,
                "history": history,
                "extensions": extensions,
                "placement": placement,
            });
            match client.call("import_run", params, Some(Duration::from_secs(180))) {
                Ok(answer) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&answer).unwrap_or_default()
                        );
                    } else {
                        print_import_result(&answer);
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("sedna import: {} ({})", error.message, error.code);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn print_import_list(answer: &Value) {
    let sources = answer["sources"].as_array().map_or(&[][..], Vec::as_slice);
    if sources.is_empty() {
        println!("No importable browsers found on this Mac.");
        return;
    }
    println!(
        "{:<14} {:<18} {:<20} DATA",
        "BROWSER", "PROFILE DIR", "NAME"
    );
    for src in sources {
        if src["guided"].as_bool().unwrap_or(false) {
            continue;
        }
        let key = src["key"].as_str().unwrap_or("-");
        if src["permissionDenied"].as_bool().unwrap_or(false) {
            println!(
                "{:<14} {:<18} {:<20} macOS blocked access (grant Full Disk Access to Sedna in System Settings)",
                key, "-", "Permission needed"
            );
            continue;
        }
        let id = src["id"].as_str().unwrap_or("");
        let dir = id.rsplit_once(':').map_or(id, |(_, d)| d);
        let name = src["profile"].as_str().unwrap_or("-");
        let mut parts = Vec::new();
        if src["cookies"].as_bool().unwrap_or(false) {
            parts.push("cookies".to_string());
        }
        if let Some(s) = src["spaces"].as_u64().filter(|&n| n > 0) {
            parts.push(format!("{s} spaces"));
        }
        if let Some(b) = src["bookmarks"].as_u64().filter(|&n| n > 0) {
            parts.push(format!("{b} bookmarks"));
        }
        if src["history"].as_bool().unwrap_or(false) {
            parts.push("history".to_string());
        }
        if let Some(e) = src["extensions"].as_u64().filter(|&n| n > 0) {
            parts.push(format!("{e} ext"));
        }
        println!("{:<14} {:<18} {:<20} {}", key, dir, name, parts.join(", "));
    }
}

fn print_import_result(answer: &Value) {
    let cookies = answer["cookies"].as_u64().unwrap_or(0);
    let cookies_skipped = answer["cookiesSkipped"].as_u64().unwrap_or(0);
    let spaces = answer["spaces"].as_u64().unwrap_or(0);
    let bookmarks = answer["bookmarks"].as_u64().unwrap_or(0);
    let history = answer["history"].as_u64().unwrap_or(0);
    let extensions = answer["extensions"].as_u64().unwrap_or(0);

    println!("Import complete:");
    if cookies > 0 || cookies_skipped > 0 {
        println!("  cookies:    {cookies} imported ({cookies_skipped} skipped)");
    }
    if spaces > 0 {
        println!("  spaces:     {spaces} created");
    }
    if bookmarks > 0 {
        println!("  bookmarks:  {bookmarks} added");
    }
    if history > 0 {
        println!("  history:    {history} visits indexed");
    }
    if extensions > 0 {
        println!("  extensions: {extensions} installed");
    }
    if let Some(warnings) = answer["warnings"].as_array().filter(|w| !w.is_empty()) {
        println!("Warnings:");
        for warning in warnings {
            if let Some(text) = warning.as_str() {
                println!("  - {text}");
            }
        }
    }
}

fn serve(mode: mcp::McpMode) -> ExitCode {
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    mcp::serve_mode(socket, std::io::stdin().lock(), std::io::stdout(), mode);
    ExitCode::SUCCESS
}

#[cfg(feature = "script")]
fn format_run_json(out: &ScriptOutput) -> Value {
    let mut payload = json!({
        "value": out.value,
        "logs": out.logs,
        "duration_ms": out.duration_ms,
    });
    if let Some(ref image) = out.image {
        payload["image"] = image.clone();
    }
    payload
}

#[cfg(feature = "script")]
fn value_with_image(out: &ScriptOutput) -> Value {
    let Some(ref image) = out.image else {
        return out.value.clone();
    };
    match &out.value {
        Value::Object(map) => {
            let mut merged = map.clone();
            merged.insert("image".to_string(), image.clone());
            Value::Object(merged)
        }
        Value::Null => json!({ "image": image }),
        other => json!({ "value": other, "image": image }),
    }
}

#[cfg(feature = "script")]
fn attach_client_binding(
    client: &Client,
    reason: &str,
    space: Option<&str>,
    task_id: Option<&str>,
) -> Result<(), orbit_agent::protocol::Error> {
    let timeout = Some(Duration::from_secs(10));
    if let Some(tid) = task_id {
        match client.call(
            "task",
            json!({ "action": "claim", "task_id": tid }),
            timeout,
        ) {
            Ok(_) => Ok(()),
            Err(err)
                if {
                    let msg = err.message.to_ascii_lowercase();
                    msg.contains("no persistent task") || msg.contains("no longer open")
                } =>
            {
                // The script itself may create the task via `orbit.open(url, { task_id })`.
                Ok(())
            }
            Err(err) => Err(err),
        }
    } else if let Some(s) = space {
        client
            .call(
                "switch_space",
                json!({ "space": s, "reason": reason }),
                timeout,
            )
            .map(|_| ())
    } else {
        Ok(())
    }
}

#[cfg(feature = "script")]
#[derive(Default)]
struct ScriptBinding {
    space: Option<String>,
    task_id: Option<String>,
}

#[cfg(feature = "script")]
fn exec_script_request(
    subcmd: &str,
    code: String,
    session: Option<String>,
    binding: ScriptBinding,
    reset: bool,
    timeout_ms: u64,
    json_out: bool,
) -> ExitCode {
    let ScriptBinding { space, task_id } = binding;
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    let req = ScriptRequest {
        code,
        session: session.clone(),
        reset,
        timeout_ms: timeout_ms.clamp(100, MAX_TIMEOUT_MS),
        cancel: None,
    };
    let stateless = session.is_none();
    let outcome = match session {
        Some(id) => session_host::run_in_session_with_binding(
            &socket,
            &id,
            req,
            space.as_deref(),
            task_id.as_deref(),
        ),
        None => Client::connect(&socket, subcmd, env!("CARGO_PKG_VERSION")).and_then(|client| {
            attach_client_binding(&client, subcmd, space.as_deref(), task_id.as_deref())?;
            SessionManager::new().run(Arc::new(client), req)
        }),
    };
    match outcome {
        Ok(out) => {
            if json_out {
                print_json_pretty(&format_run_json(&out));
            } else {
                for line in &out.logs {
                    println!("{line}");
                }
                if out.image.is_some() || !(out.value.is_null() && !out.logs.is_empty()) {
                    let display_val = value_with_image(&out);
                    match &display_val {
                        Value::String(s) => println!("{s}"),
                        other => print_json_pretty(other),
                    }
                }
            }
            for note in run_notes(&out, stateless) {
                eprintln!("{subcmd}: {note}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{subcmd}: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

/// What an agent running scripts one call at a time would otherwise find out a call later.
#[cfg(feature = "script")]
fn run_notes(out: &ScriptOutput, stateless: bool) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if out.value.is_null() && out.logs.is_empty() && out.image.is_none() {
        notes.push(
            "the script returned nothing and logged nothing. End it with the expression you want back, or console.log it.",
        );
    }
    if stateless && out.left_tabs_open {
        notes.push(
            "this run had no --session, so its Page handles and variables are gone and the tabs it opened close with it. \
             Pass --session <id> (or set SEDNA_SESSION) to keep them for the next run, or call orbit.release() when done.",
        );
    }
    notes
}

/// `--session`, else `SEDNA_SESSION`, so an agent can set its session once for every run.
#[cfg(feature = "script")]
fn session_or_env(session: Option<String>) -> Option<String> {
    session.or_else(|| {
        std::env::var("SEDNA_SESSION")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
    })
}

#[cfg(feature = "script")]
fn run_script_cli(args: RunArgs) -> ExitCode {
    if let Err(msg) = args.validate() {
        eprintln!("sedna run: {msg}");
        return ExitCode::from(2);
    }
    let parts = args.into_parts();
    let code = match parts.source {
        RunSource::Eval(code) => code,
        RunSource::File(path) => match std::fs::read_to_string(&path) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("sedna run: could not read {path:?}: {error}");
                return ExitCode::FAILURE;
            }
        },
        RunSource::Stdin => {
            let mut buf = String::new();
            if let Err(error) = std::io::stdin().read_to_string(&mut buf) {
                eprintln!("sedna run: could not read stdin: {error}");
                return ExitCode::FAILURE;
            }
            buf
        }
    };
    exec_script_request(
        "sedna run",
        code,
        session_or_env(parts.session),
        ScriptBinding {
            space: space_or_env(parts.space),
            task_id: task_id_or_env(parts.task_id),
        },
        parts.reset,
        parts.timeout_ms,
        parts.json,
    )
}

#[cfg(not(feature = "script"))]
fn run_script_cli(_args: RunArgs) -> ExitCode {
    eprintln!("sedna run: script support is not enabled in this build");
    ExitCode::FAILURE
}

#[cfg(feature = "script")]
fn run_session_cli(args: SessionArgs) -> ExitCode {
    match args.sub {
        None => {
            let mut cmd = Cli::command();
            if let Some(sub) = cmd.find_subcommand_mut("session") {
                let _ = sub.print_help();
            }
            ExitCode::SUCCESS
        }
        Some(SessionSub::List { json: json_out }) => {
            let socket = match socket() {
                Ok(socket) => socket,
                Err(code) => return code,
            };
            let sessions = session_host::list_sessions(&socket);
            if json_out {
                let items: Vec<Value> = sessions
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
                print_json_pretty(&Value::Array(items));
            } else if sessions.is_empty() {
                println!("No active script sessions.");
            } else {
                println!("{:<20} {:<8} SOCKET", "SESSION", "PID");
                for s in sessions {
                    println!("{:<20} {:<8} {}", s.id, s.pid, s.socket.display());
                }
            }
            ExitCode::SUCCESS
        }
        Some(SessionSub::Close { id }) => {
            let socket = match socket() {
                Ok(socket) => socket,
                Err(code) => return code,
            };
            match session_host::close_session(&socket, &id) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("sedna session close: {} ({})", error.message, error.code);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[cfg(not(feature = "script"))]
fn run_session_cli(_args: SessionArgs) -> ExitCode {
    eprintln!("sedna session: script support is not enabled in this build");
    ExitCode::FAILURE
}

#[cfg(feature = "script")]
fn run_session_host(id: &str) -> ExitCode {
    session_host::close_inherited_fds();
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    match session_host::serve_session_with_ready(
        &socket,
        id,
        orbit_agent::script::runtime::DEFAULT_SESSION_IDLE_TTL,
        std::io::stdout(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sedna __session-host: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(feature = "script"))]
fn run_session_host(_id: &str) -> ExitCode {
    eprintln!("sedna __session-host: script support is not enabled in this build");
    ExitCode::FAILURE
}

fn resolve_clients<T: Copy + PartialEq>(
    subcmd: &str,
    raw: &[String],
    all: &[T],
    parse_one: fn(&str) -> Result<T, String>,
) -> Result<Vec<T>, ExitCode> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<T>, item: T| {
        if !out.contains(&item) {
            out.push(item);
        }
    };
    for part in raw
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if part.eq_ignore_ascii_case("all") {
            for &c in all {
                push(&mut out, c);
            }
        } else {
            match parse_one(part) {
                Ok(c) => push(&mut out, c),
                Err(err) => {
                    eprintln!("sedna {subcmd}: {err}");
                    return Err(ExitCode::from(2));
                }
            }
        }
    }
    Ok(out)
}

fn require_home(subcmd: &str) -> Result<std::path::PathBuf, ExitCode> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            eprintln!("sedna {subcmd}: HOME is not set");
            ExitCode::FAILURE
        })
}

fn print_json_pretty(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

#[derive(Args, Debug, Clone)]
struct InstallCliArgs {
    #[arg(long)]
    source: Option<std::path::PathBuf>,
    #[arg(long = "path")]
    dest: Option<std::path::PathBuf>,
    #[arg(long)]
    uninstall: bool,
    #[arg(long = "json")]
    json_out: bool,
}

fn run_install_cli(opts: InstallCliArgs) -> ExitCode {
    let result = if opts.uninstall {
        install::uninstall_cli(opts.dest.as_deref())
    } else {
        install::install_cli(opts.source.as_deref(), opts.dest.as_deref())
    };
    match result {
        Ok(res) => {
            if opts.json_out {
                print_json_pretty(&res.to_json());
            } else {
                println!("{}: {}", res.action, res.link_path.display());
                if !opts.uninstall && !res.in_path {
                    if let Some(dir) = res.link_path.parent() {
                        println!(
                            "Note: {} is not in PATH. Add `export PATH=\"{}:$PATH\"` to your shell profile.",
                            dir.display(),
                            dir.display()
                        );
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sedna install-cli: {err}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Args, Debug, Clone)]
struct SetupMcpArgs {
    #[arg(long = "client", value_delimiter = ',')]
    clients: Vec<String>,
    #[arg(long)]
    command: Option<String>,
    #[arg(long, conflicts_with_all = ["micro", "full"])]
    slim: bool,
    #[arg(long, conflicts_with_all = ["slim", "full"])]
    micro: bool,
    #[arg(long, conflicts_with_all = ["slim", "micro"])]
    full: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    uninstall: bool,
    #[arg(long = "json")]
    json_out: bool,
}

fn print_setup_mcp_outcomes(items: &[setup::SetupOutcome], json_out: bool) {
    if json_out {
        let arr: Vec<Value> = items.iter().map(setup::SetupOutcome::to_json).collect();
        print_json_pretty(&Value::Array(arr));
    } else if items.is_empty() {
        println!("No supported MCP clients detected. Pass `--client <name>` or `--client all`.");
    } else {
        for item in items {
            let prefix = if item.dry_run { "[dry-run] " } else { "" };
            println!(
                "{prefix}{:<12} {:<18} {}",
                item.client.id(),
                item.action,
                item.config_path.display()
            );
        }
    }
}

fn run_setup_mcp(opts: SetupMcpArgs) -> ExitCode {
    let Ok(clients) = resolve_clients(
        "setup-mcp",
        &opts.clients,
        setup::McpClient::ALL,
        setup::McpClient::parse,
    ) else {
        return ExitCode::from(2);
    };
    let mode = if opts.micro {
        mcp::McpMode::Micro
    } else if opts.full {
        mcp::McpMode::Full
    } else {
        mcp::McpMode::Slim
    };
    let Ok(home) = require_home("setup-mcp") else {
        return ExitCode::FAILURE;
    };

    let outcome = if opts.uninstall {
        setup::uninstall_clients(&home, &clients, opts.dry_run)
    } else {
        let cmd = match opts.command {
            Some(c) => c,
            None => match setup::default_mcp_command() {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("sedna setup-mcp: {err}");
                    return ExitCode::FAILURE;
                }
            },
        };
        setup::setup_clients_with_mode(&home, &clients, &cmd, opts.dry_run, mode)
    };

    match outcome {
        Ok(items) => {
            print_setup_mcp_outcomes(&items, opts.json_out);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sedna setup-mcp: {err}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Args, Debug, Clone)]
struct SkillCliArgs {
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    sub: Option<SkillSub>,
}

#[derive(Subcommand, Debug, Clone)]
enum SkillSub {
    /// Save a compiled local skill
    Save(SkillSaveCliArgs),
    /// Initialize a zero-plaintext recipe from a starter template
    Init(SkillInitCliArgs),
    /// List saved local skills
    List {
        #[arg(long = "json")]
        json_out: bool,
    },
    /// Run a saved local skill
    Run(SkillRunCliArgs),
    /// Poll a saved local skill in a persistent QuickJS session and fire a webhook on change
    Poll(SkillPollCliArgs),
    /// Remove a saved local skill
    Rm {
        name: String,
        #[arg(long = "json")]
        json_out: bool,
    },
}

#[derive(Parser, Debug, Clone)]
struct SkillSaveCliArgs {
    name: String,
    #[arg(
        short = 'e',
        long = "eval",
        value_name = "CODE",
        conflicts_with = "file"
    )]
    code: Option<String>,
    file: Option<String>,
    #[arg(long, default_value = "")]
    description: String,
    #[arg(long = "domains", value_delimiter = ',')]
    domains: Vec<String>,
    #[arg(long, default_value = "general")]
    kind: String,
    #[arg(long = "json")]
    json_out: bool,
}

#[derive(Parser, Debug, Clone)]
struct SkillInitCliArgs {
    name: String,
    #[arg(long)]
    kind: String,
    #[arg(long)]
    domain: Option<String>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    credential: Option<String>,
    #[arg(long, default_value = "")]
    description: String,
    #[arg(long = "json")]
    json_out: bool,
}

#[derive(Parser, Debug, Clone)]
struct SkillRunCliArgs {
    name: String,
    #[arg(long = "args", default_value = "{}")]
    args_raw: String,
    #[arg(long)]
    session: Option<String>,
    #[arg(long, default_value_t = DEFAULT_CLI_TIMEOUT_MS)]
    timeout_ms: u64,
    #[arg(long = "json")]
    json_out: bool,
}

#[derive(Parser, Debug, Clone)]
struct SkillPollCliArgs {
    name: String,
    /// Persist session binding and Page handles across polls (default: $SEDNA_SESSION)
    #[arg(long, value_name = "ID")]
    session: Option<String>,
    /// Target Space name or id to attach before polling (default: $SEDNA_SPACE)
    #[arg(long, value_name = "NAME_OR_ID")]
    space: Option<String>,
    /// Target persistent task id to claim/attach before polling (default: $SEDNA_TASK_ID)
    #[arg(long = "task-id", value_name = "ID")]
    task_id: Option<String>,
    #[arg(long, default_value_t = 30_000)]
    interval_ms: u64,
    #[arg(long)]
    webhook: Option<String>,
    #[arg(long = "webhook-header")]
    webhook_headers: Vec<String>,
    #[arg(long)]
    webhook_secret: Option<String>,
    #[arg(long)]
    state_file: Option<std::path::PathBuf>,
    #[arg(long)]
    once: bool,
    #[arg(long)]
    emit_initial: bool,
    #[arg(long, default_value = "{}")]
    params: String,
    #[arg(long = "json")]
    json_out: bool,
}

#[cfg(test)]
struct SkillRunArgs {
    name: String,
    args_json: Value,
    session: Option<String>,
    timeout_ms: u64,
    json_out: bool,
}

#[cfg(test)]
fn parse_skill_save_args(args: &[&str]) -> Result<Option<SkillSaveCliArgs>, ExitCode> {
    match SkillSaveCliArgs::try_parse_from(std::iter::once("save").chain(args.iter().copied())) {
        Ok(mut a) => {
            if a.code.is_none() && a.file.is_none() {
                return Err(ExitCode::from(2));
            }
            a.domains = a
                .domains
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            Ok(Some(a))
        }
        Err(e) if e.kind() == ErrorKind::DisplayHelp => Ok(None),
        Err(_) => Err(ExitCode::from(2)),
    }
}

#[cfg(test)]
fn parse_skill_run_args(args: &[&str]) -> Result<Option<SkillRunArgs>, ExitCode> {
    match SkillRunCliArgs::try_parse_from(std::iter::once("run").chain(args.iter().copied())) {
        Ok(a) => {
            let args_json = serde_json::from_str(&a.args_raw).map_err(|_| ExitCode::from(2))?;
            Ok(Some(SkillRunArgs {
                name: a.name,
                args_json,
                session: a.session,
                timeout_ms: a.timeout_ms,
                json_out: a.json_out,
            }))
        }
        Err(e) if e.kind() == ErrorKind::DisplayHelp => Ok(None),
        Err(_) => Err(ExitCode::from(2)),
    }
}

fn run_skill_cli(args: SkillCliArgs) -> ExitCode {
    match args.sub {
        Some(SkillSub::Save(opts)) => run_skill_save_cli(opts),
        Some(SkillSub::Init(opts)) => run_skill_init_cli(opts),
        Some(SkillSub::List { json_out }) => run_skill_list_cli(json_out),
        Some(SkillSub::Run(opts)) => run_skill_run_cli(opts),
        Some(SkillSub::Poll(opts)) => run_skill_poll_cli(opts),
        Some(SkillSub::Rm { name, json_out }) => run_skill_rm_cli(&name, json_out),
        None => {
            let md = skill::skill_markdown();
            if args.json {
                print_json_pretty(&json!({
                    "name": skill::SKILL_DIR_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                    "prompt_revision": skill::prompt_revision(),
                    "content": md,
                }));
            } else {
                print!("{md}");
            }
            ExitCode::SUCCESS
        }
    }
}

fn run_skill_save_cli(opts: SkillSaveCliArgs) -> ExitCode {
    let source = match (opts.code, opts.file) {
        (Some(code), _) => code,
        (None, Some(path)) => match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("sedna skill save: could not read {path:?}: {err}");
                return ExitCode::FAILURE;
            }
        },
        (None, None) => {
            eprintln!("sedna skill save: missing -e <code> or <file>");
            return ExitCode::from(2);
        }
    };
    let domains: Vec<String> = opts
        .domains
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let kind = match skills_store::SkillKind::parse(&opts.kind) {
        Ok(k) => k,
        Err(err) => {
            eprintln!("sedna skill save: {err}");
            return ExitCode::from(2);
        }
    };

    match skills_store::save_skill_with_kind(&opts.name, &source, &opts.description, &domains, kind)
    {
        Ok(entry) => {
            if opts.json_out {
                print_json_pretty(&entry.to_json());
            } else {
                println!("Saved {} skill '{}'", entry.kind.as_str(), entry.name);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sedna skill save: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_skill_init_cli(opts: SkillInitCliArgs) -> ExitCode {
    let kind = match skills_store::SkillKind::parse(&opts.kind) {
        Ok(k) => k,
        Err(err) => {
            eprintln!("sedna skill init: {err}");
            return ExitCode::from(2);
        }
    };
    let code = skills_store::recipe_template(
        kind,
        opts.domain.as_deref(),
        opts.url.as_deref(),
        opts.credential.as_deref(),
    );
    let domains: Vec<String> = opts
        .domain
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    match skills_store::save_skill_with_kind(&opts.name, &code, &opts.description, &domains, kind) {
        Ok(entry) => {
            if opts.json_out {
                print_json_pretty(&entry.to_json());
            } else {
                println!("Initialized {} skill '{}'", entry.kind.as_str(), entry.name);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sedna skill init: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_skill_list_cli(json_out: bool) -> ExitCode {
    match skills_store::list_skills() {
        Ok(entries) => {
            if json_out {
                let arr: Vec<Value> = entries
                    .iter()
                    .map(skills_store::SkillEntry::to_json)
                    .collect();
                print_json_pretty(&Value::Array(arr));
            } else if entries.is_empty() {
                println!("No saved skills.");
            } else {
                println!("{:<24} {:<24} DESCRIPTION", "NAME", "DOMAINS");
                for entry in entries {
                    let domains = if entry.domains.is_empty() {
                        "-".to_string()
                    } else {
                        entry.domains.join(",")
                    };
                    println!("{:<24} {:<24} {}", entry.name, domains, entry.description);
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sedna skill list: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "script")]
fn run_skill_run_cli(opts: SkillRunCliArgs) -> ExitCode {
    let args_json: Value = match serde_json::from_str(&opts.args_raw) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("sedna skill run: invalid --args JSON: {err}");
            return ExitCode::from(2);
        }
    };
    if let Err(err) = skills_store::load_skill(&opts.name) {
        eprintln!("sedna skill run: {err}");
        return ExitCode::FAILURE;
    }
    let code = format!(
        "return await orbit.skill({}, {});",
        serde_json::to_string(&opts.name).unwrap_or_default(),
        serde_json::to_string(&args_json).unwrap_or_else(|_| "{}".to_string()),
    );
    exec_script_request(
        "sedna skill run",
        code,
        opts.session,
        ScriptBinding::default(),
        false,
        opts.timeout_ms,
        opts.json_out,
    )
}

#[cfg(not(feature = "script"))]
fn run_skill_run_cli(_opts: SkillRunCliArgs) -> ExitCode {
    eprintln!("sedna skill run: script support is not enabled in this build");
    ExitCode::FAILURE
}

fn canonical_result_hash(value: &Value) -> String {
    let canonical = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
    let mut hex = String::with_capacity(digest.as_ref().len() * 2);
    for b in digest.as_ref() {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn load_poll_state_hash(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Failed to read state file {}: {e}", path.display())),
    }
}

fn save_poll_state_hash(path: &std::path::Path, hash: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create state file directory {}: {e}",
                    parent.display()
                )
            })?;
        }
    }
    std::fs::write(path, format!("{hash}\n"))
        .map_err(|e| format!("Failed to write state file {}: {e}", path.display()))
}

fn evaluate_poll_change(
    prior_hash: Option<&str>,
    current_hash: &str,
    is_first_tick: bool,
    emit_initial: bool,
) -> bool {
    match prior_hash {
        None => true,
        Some(prev) => prev != current_hash || (is_first_tick && emit_initial),
    }
}

#[cfg(feature = "script")]
fn run_skill_poll_cli(opts: SkillPollCliArgs) -> ExitCode {
    let params_json: Value = match serde_json::from_str(&opts.params) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("sedna skill poll: invalid --params JSON: {err}");
            return ExitCode::from(2);
        }
    };
    let headers = match parse_webhook_headers(&opts.webhook_headers) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("sedna skill poll: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(hook) = &opts.webhook {
        if let Err(e) = webhook::validate_webhook_url(hook) {
            eprintln!("sedna skill poll: {e}");
            return ExitCode::from(2);
        }
    }
    if let Err(err) = skills_store::load_skill(&opts.name) {
        eprintln!("sedna skill poll: {err}");
        return ExitCode::FAILURE;
    }

    let mut prior_hash = match opts.state_file.as_deref() {
        Some(path) => match load_poll_state_hash(path) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("sedna skill poll: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let socket = match socket() {
        Ok(s) => s,
        Err(code) => return code,
    };
    let session_name =
        session_or_env(opts.session).unwrap_or_else(|| format!("skill-poll-{}", opts.name));
    let space = space_or_env(opts.space);
    let task_id = task_id_or_env(opts.task_id);
    let code = format!(
        "return await orbit.skill({}, {});",
        serde_json::to_string(&opts.name).unwrap_or_default(),
        serde_json::to_string(&params_json).unwrap_or_else(|_| "{}".to_string()),
    );

    let mut is_first_tick = true;
    loop {
        let req = ScriptRequest {
            code: code.clone(),
            session: Some(session_name.clone()),
            reset: false,
            timeout_ms: DEFAULT_CLI_TIMEOUT_MS,
            cancel: None,
        };
        match session_host::run_in_session_with_binding(
            &socket,
            &session_name,
            req,
            space.as_deref(),
            task_id.as_deref(),
        ) {
            Ok(out) => {
                let current_hash = canonical_result_hash(&out.value);
                let changed = evaluate_poll_change(
                    prior_hash.as_deref(),
                    &current_hash,
                    is_first_tick,
                    opts.emit_initial,
                );
                if changed {
                    prior_hash = Some(current_hash.clone());
                    if let Some(path) = opts.state_file.as_deref() {
                        if let Err(e) = save_poll_state_hash(path, &current_hash) {
                            eprintln!("sedna skill poll: {e}");
                        }
                    }
                    let mut payload = json!({
                        "changed": true,
                        "skill": opts.name,
                        "hash": current_hash,
                        "result": out.value,
                    });
                    if let Some(hook) = &opts.webhook {
                        match webhook::deliver_webhook(&webhook::WebhookRequest {
                            url: hook.clone(),
                            payload: payload.clone(),
                            headers: headers.clone(),
                            secret: opts.webhook_secret.clone(),
                            timeout_ms: webhook::DEFAULT_TIMEOUT_MS,
                            max_retries: webhook::DEFAULT_MAX_RETRIES,
                        }) {
                            Ok(receipt) => {
                                payload["delivered"] =
                                    serde_json::to_value(receipt).unwrap_or(Value::Null);
                            }
                            Err(e) => {
                                eprintln!("sedna skill poll webhook error: {e}");
                            }
                        }
                    }
                    if opts.json_out {
                        print_json_pretty(&payload);
                    } else {
                        let short = &current_hash[..12.min(current_hash.len())];
                        println!("[{}] changed hash={short}", opts.name);
                    }
                } else {
                    let payload = json!({
                        "changed": false,
                        "skill": opts.name,
                        "hash": current_hash,
                    });
                    if opts.json_out {
                        print_json_pretty(&payload);
                    } else {
                        let short = &current_hash[..12.min(current_hash.len())];
                        println!("[{}] unchanged hash={short}", opts.name);
                    }
                }
                if opts.once {
                    return ExitCode::SUCCESS;
                }
            }
            Err(e) => {
                eprintln!("sedna skill poll: {e}");
                if opts.once {
                    return ExitCode::FAILURE;
                }
            }
        }
        is_first_tick = false;
        std::thread::sleep(Duration::from_millis(opts.interval_ms.max(250)));
    }
}

#[cfg(not(feature = "script"))]
fn run_skill_poll_cli(_opts: SkillPollCliArgs) -> ExitCode {
    eprintln!("sedna skill poll: script support is not enabled in this build");
    ExitCode::FAILURE
}

fn run_skill_rm_cli(name: &str, json_out: bool) -> ExitCode {
    match skills_store::remove_skill(name) {
        Ok(removed) => {
            if json_out {
                print_json_pretty(&json!({ "name": name, "removed": removed }));
            } else if removed {
                println!("Removed skill '{name}'");
            } else {
                eprintln!("sedna skill rm: skill '{name}' not found");
            }
            if removed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("sedna skill rm: {err}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Args, Debug, Clone)]
struct RecordArgs {
    name: String,
    #[arg(long)]
    url: Option<String>,
    #[arg(long, default_value = "")]
    description: String,
    #[arg(long)]
    tab: Option<String>,
    #[arg(long)]
    duration_ms: Option<u64>,
    #[arg(long = "json")]
    json_out: bool,
}

fn extract_tab_id_from_value(res: &Value) -> Option<String> {
    if let Some(tab) = res.get("tab").and_then(Value::as_str) {
        return Some(tab.to_string());
    }
    if let Some(id) = res.get("id").and_then(Value::as_str) {
        return Some(id.to_string());
    }
    if let Some(text) = res.get("text").and_then(Value::as_str) {
        for word in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
            if let Some((w, t)) = word.split_once('-') {
                if w.starts_with('w')
                    && w[1..].chars().all(|c| c.is_ascii_digit())
                    && t.starts_with('t')
                    && !t[1..].is_empty()
                    && t[1..].chars().all(|c| c.is_ascii_digit())
                {
                    return Some(word.to_string());
                }
            } else if word.starts_with('t')
                && word.len() > 1
                && word[1..].chars().all(|c| c.is_ascii_digit())
            {
                return Some(word.to_string());
            }
        }
    }
    None
}

fn extract_active_tab_and_url(res: &Value) -> (Option<String>, Option<String>) {
    if let Some(tabs) = res.get("tabs").and_then(Value::as_array) {
        let chosen = tabs
            .iter()
            .find(|t| {
                t.get("showing").and_then(Value::as_bool) == Some(true)
                    || t.get("active").and_then(Value::as_bool) == Some(true)
            })
            .or_else(|| tabs.first());
        if let Some(t) = chosen {
            let id = t
                .get("tab")
                .or_else(|| t.get("id"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let url = t
                .get("url")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            return (id, url);
        }
    }
    (extract_tab_id_from_value(res), None)
}

fn extract_tab_url_by_id(res: &Value, tab_id: &str) -> Option<String> {
    res.get("tabs")?
        .as_array()?
        .iter()
        .find(|t| t.get("tab").or_else(|| t.get("id")).and_then(Value::as_str) == Some(tab_id))
        .and_then(|t| t.get("url"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn extract_eval_value(res: &Value) -> Value {
    if let Some(v) = res.get("value") {
        return v.clone();
    }
    if let Some(text) = res.get("text").and_then(Value::as_str) {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            return parsed;
        }
    }
    res.clone()
}

fn run_record_cli(opts: RecordArgs) -> ExitCode {
    if let Err(err) = skills_store::validate_skill_name(&opts.name) {
        eprintln!("sedna record: {err}");
        return ExitCode::from(2);
    }

    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    let client = match Client::connect(&socket, "sedna record", env!("CARGO_PKG_VERSION")) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("sedna record: could not connect to Sedna: {}", err.message);
            return ExitCode::FAILURE;
        }
    };

    let timeout = Some(std::time::Duration::from_millis(DEFAULT_CLI_TIMEOUT_MS));
    let mut initial_url = opts.url.clone();
    let mut took_over = false;

    let tab_id = if let Some(ref tab) = opts.tab {
        let take_over_res = match client.call(
            "take_over",
            json!({
                "reason": format!("Record workflow '{}'", opts.name),
                "tab_id": tab,
            }),
            timeout,
        ) {
            Ok(v) => v,
            Err(err) => {
                eprintln!(
                    "sedna record: failed to attach to tab {tab}: {}",
                    err.message
                );
                return ExitCode::FAILURE;
            }
        };
        took_over = true;
        if initial_url.is_none() {
            initial_url = extract_tab_url_by_id(&take_over_res, tab);
        }
        tab.clone()
    } else if let Some(ref url) = opts.url {
        let open_res = match client.call("open", json!({ "url": url }), timeout) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("sedna record: failed to open {url}: {}", err.message);
                return ExitCode::FAILURE;
            }
        };
        match extract_tab_id_from_value(&open_res) {
            Some(id) => id,
            None => {
                eprintln!("sedna record: open did not return a tab id");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let take_over_res = match client.call(
            "take_over",
            json!({ "reason": format!("Record workflow '{}'", opts.name) }),
            timeout,
        ) {
            Ok(v) => v,
            Err(err) => {
                eprintln!(
                    "sedna record: failed to attach to an open window: {}",
                    err.message
                );
                return ExitCode::FAILURE;
            }
        };
        took_over = true;
        let (mut id_opt, mut active_url) = extract_active_tab_and_url(&take_over_res);
        if id_opt.is_none() {
            let tabs_res = match client.call("tabs", json!({}), timeout) {
                Ok(v) => v,
                Err(err) => {
                    let _ = client.call("release", json!({}), timeout);
                    eprintln!("sedna record: failed to list tabs: {}", err.message);
                    return ExitCode::FAILURE;
                }
            };
            let (fallback_id, fallback_url) = extract_active_tab_and_url(&tabs_res);
            id_opt = fallback_id;
            if active_url.is_none() {
                active_url = fallback_url;
            }
        }
        if initial_url.is_none() {
            initial_url = active_url;
        }
        match id_opt {
            Some(id) => id,
            None => {
                let _ = client.call("release", json!({}), timeout);
                eprintln!("sedna record: no open tab found (pass --url <url> or --tab <id>)");
                return ExitCode::FAILURE;
            }
        }
    };

    if let Err(err) = client.call(
        "eval",
        json!({ "tab": tab_id, "expression": record::RECORDER_INJECT_JS }),
        timeout,
    ) {
        if took_over {
            let _ = client.call("release", json!({}), timeout);
        }
        eprintln!(
            "sedna record: failed to inject recorder into tab {tab_id}: {}",
            err.message
        );
        return ExitCode::FAILURE;
    }

    if !opts.json_out {
        eprintln!(
            "Recording on tab {tab_id}. Interact in Sedna, then press Enter to stop and save '{}'...",
            opts.name
        );
    }

    if let Some(ms) = opts.duration_ms {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    } else {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }

    let raw_steps = match client.call(
        "eval",
        json!({ "tab": tab_id, "expression": record::RECORDER_CLEANUP_JS }),
        timeout,
    ) {
        Ok(res) => extract_eval_value(&res),
        Err(err) => {
            if took_over {
                let _ = client.call("release", json!({}), timeout);
            }
            eprintln!(
                "sedna record: failed to collect recorded steps: {}",
                err.message
            );
            return ExitCode::FAILURE;
        }
    };

    if took_over {
        let _ = client.call(
            "release",
            json!({ "summary": format!("Finished recording '{}'", opts.name) }),
            timeout,
        );
    }

    let mut steps = Vec::new();
    if let Some(url) = initial_url {
        if !url.trim().is_empty() && !url.starts_with("about:") {
            steps.push(record::RecordedStep::Navigate { url });
        }
    }
    steps.extend(record::parse_recorded_steps(&raw_steps));

    let (code, domains) =
        record::compile_recorded_steps_to_skill(&opts.name, &opts.description, &steps);
    let entry = match skills_store::save_skill(&opts.name, &code, &opts.description, &domains) {
        Ok(entry) => entry,
        Err(err) => {
            eprintln!("sedna record: failed to save skill: {err}");
            return ExitCode::FAILURE;
        }
    };
    let saved_path = skills_store::skills_dir()
        .map(|d| d.join(format!("{}.js", entry.name)).display().to_string())
        .unwrap_or_else(|_| format!("~/.sedna/skills/{}.js", entry.name));

    if opts.json_out {
        print_json_pretty(&json!({
            "name": entry.name,
            "path": saved_path,
            "description": entry.description,
            "domains": entry.domains,
            "step_count": steps.len(),
        }));
    } else {
        println!(
            "Saved recorded skill '{}' ({} steps, domains: {}) -> {}",
            entry.name,
            steps.len(),
            if entry.domains.is_empty() {
                "-".to_string()
            } else {
                entry.domains.join(",")
            },
            saved_path
        );
    }
    ExitCode::SUCCESS
}

#[derive(Parser, Debug, Clone)]
struct InstallSkillCliArgs {
    #[arg(long)]
    dir: Option<std::path::PathBuf>,
    #[arg(long = "client", value_delimiter = ',')]
    clients: Vec<String>,
    #[arg(long)]
    uninstall: bool,
    #[arg(long = "json")]
    json_out: bool,
}

type InstallSkillArgs = InstallSkillCliArgs;

#[cfg(test)]
struct ParsedInstallSkillArgs {
    clients: Vec<skill::SkillClient>,
    json_out: bool,
}

#[cfg(test)]
fn parse_install_skill_args(args: &[&str]) -> Result<Option<ParsedInstallSkillArgs>, ExitCode> {
    match InstallSkillCliArgs::try_parse_from(
        std::iter::once("install-skill").chain(args.iter().copied()),
    ) {
        Ok(a) => {
            let clients = resolve_clients(
                "install-skill",
                &a.clients,
                skill::SkillClient::ALL,
                skill::SkillClient::parse,
            )?;
            Ok(Some(ParsedInstallSkillArgs {
                clients,
                json_out: a.json_out,
            }))
        }
        Err(e) if e.kind() == ErrorKind::DisplayHelp => Ok(None),
        Err(_) => Err(ExitCode::from(2)),
    }
}

fn print_install_skill_outcomes(items: &[skill::SkillOutcome], json_out: bool) {
    if json_out {
        let arr: Vec<Value> = items.iter().map(skill::SkillOutcome::to_json).collect();
        print_json_pretty(&Value::Array(arr));
    } else {
        for item in items {
            println!(
                "{:<10} {:<18} {}",
                item.target,
                item.action,
                item.path.display()
            );
        }
    }
}

fn run_install_skill_cli(opts: InstallSkillCliArgs) -> ExitCode {
    let Ok(clients) = resolve_clients(
        "install-skill",
        &opts.clients,
        skill::SkillClient::ALL,
        skill::SkillClient::parse,
    ) else {
        return ExitCode::from(2);
    };
    let Ok(home) = require_home("install-skill") else {
        return ExitCode::FAILURE;
    };
    let outcome = if opts.uninstall {
        skill::uninstall_skill(&home, opts.dir.as_deref(), &clients)
    } else {
        skill::install_skill(&home, opts.dir.as_deref(), &clients)
    };
    match outcome {
        Ok(items) => {
            print_install_skill_outcomes(&items, opts.json_out);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("sedna install-skill: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_health_cli(json_out: bool, is_doctor: bool) -> ExitCode {
    let report = doctor::collect_report();
    if json_out {
        print_json_pretty(&report.to_json());
    } else if is_doctor {
        println!("{}", report.format_doctor());
    } else {
        println!("{}", report.format_status());
    }
    if is_doctor && report.has_failures() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[derive(Args, Debug, Clone)]
struct AuditArgs {
    #[arg(long, default_value_t = 50)]
    tail: usize,
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    tool: Option<String>,
    #[arg(long)]
    path: Option<std::path::PathBuf>,
    #[arg(long)]
    json: bool,
}

fn run_audit_cli(args: AuditArgs) -> ExitCode {
    let since_ms = match args.since.as_deref() {
        Some(raw) => match audit::parse_since(raw, audit::now_epoch_ms()) {
            Ok(ms) => Some(ms),
            Err(err) => {
                eprintln!("sedna audit: {err}");
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    if args.tool.as_deref().is_some_and(str::is_empty) {
        eprintln!("sedna audit: --tool cannot be empty");
        return ExitCode::from(2);
    }
    if args
        .path
        .as_deref()
        .is_some_and(|p| p.as_os_str().is_empty())
    {
        eprintln!("sedna audit: --path cannot be empty");
        return ExitCode::from(2);
    }
    let query = audit::AuditQuery {
        tail: args.tail,
        since_ms,
        tool: args.tool,
        path: args.path,
        json: args.json,
    };

    let path = match query.path.clone().or_else(protocol::audit_log_path) {
        Some(path) => path,
        None => {
            eprintln!("sedna audit: HOME isn't set and --path was not provided");
            return ExitCode::FAILURE;
        }
    };

    match audit::read_entries(&path, &query) {
        Ok(report) => {
            if query.json {
                print_json_pretty(&report.to_json());
            } else {
                println!("{}", report.format_text());
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("sedna audit: {message}");
            ExitCode::FAILURE
        }
    }
}

fn call(tool: &str, json: &str) -> ExitCode {
    let Some(found) = tools::find(tool) else {
        eprintln!("sedna: there is no tool called {tool:?}; `sedna tools` lists them");
        return ExitCode::from(2);
    };
    let arguments: serde_json::Value = match serde_json::from_str(json) {
        Ok(arguments @ serde_json::Value::Object(_)) => arguments,
        _ => {
            eprintln!("sedna: the arguments must be a JSON object, such as '{{\"url\": \"https://example.com\"}}'");
            return ExitCode::from(2);
        }
    };
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    let outcome = if found.name == "script" {
        call_script_local(&socket, &arguments)
    } else {
        Client::connect(&socket, "sedna call", env!("CARGO_PKG_VERSION"))
            .and_then(|client| client.call(found.name, arguments, found.timeout()))
    };
    match outcome {
        Ok(answer) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&answer).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sedna: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "script")]
fn call_script_local(
    socket: &std::path::Path,
    arguments: &Value,
) -> Result<Value, protocol::Error> {
    let req = ScriptRequest::from_args(arguments)?;
    let out = match req.session.clone() {
        Some(id) => session_host::run_in_session(socket, &id, req)?,
        None => {
            let client = Arc::new(Client::connect(
                socket,
                "sedna call",
                env!("CARGO_PKG_VERSION"),
            )?);
            SessionManager::new().run(client, req)?
        }
    };
    Ok(out.to_tool_value())
}

#[cfg(not(feature = "script"))]
fn call_script_local(
    _socket: &std::path::Path,
    _arguments: &Value,
) -> Result<Value, protocol::Error> {
    Err(protocol::Error::new(
        protocol::code::NOT_YET,
        "script support is not enabled in this build",
    ))
}

fn list() -> ExitCode {
    for tool in tools::TOOLS {
        println!("{:<13} {}", tool.name, tool.description);
    }
    ExitCode::SUCCESS
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
struct ContextArgs {
    #[arg(long)]
    profile: Option<String>,
    #[arg(long)]
    domain: Option<String>,
    #[arg(long)]
    limit: Option<u32>,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
struct CollectArgs {
    #[arg(required = true)]
    urls: Vec<String>,
    #[arg(long, default_value = "auto", value_parser = ["auto", "page", "apis", "fetch"])]
    mode: String,
    #[arg(long)]
    profile: Option<String>,
    #[arg(long, default_value = "detect", value_parser = ["detect", "handoff"])]
    auth: String,
    #[arg(long)]
    webhook: Option<String>,
    #[arg(long = "webhook-header")]
    webhook_headers: Vec<String>,
    #[arg(long)]
    webhook_secret: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
struct AuthArgs {
    #[command(subcommand)]
    sub: AuthSub,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
enum AuthSub {
    /// List sanitized credential handles in the active vault scope
    List {
        #[arg(long)]
        domain: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show vault availability and backend status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Fill credentials and submit login on a tab
    Login {
        id: String,
        #[arg(long)]
        tab: Option<String>,
        #[arg(long)]
        timeout_ms: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// Fill a single credential field (username, password, or totp)
    Fill {
        id: String,
        #[arg(long, value_parser = ["username", "password", "totp"])]
        field: String,
        #[arg(long)]
        tab: Option<String>,
        #[arg(long)]
        selector: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
struct WatchArgs {
    url: String,
    /// Persist session binding and Page handles across watch polls (default: $SEDNA_SESSION)
    #[arg(long, value_name = "ID")]
    session: Option<String>,
    /// Target Space name or id to open/reuse (default: $SEDNA_SPACE)
    #[arg(long, value_name = "NAME_OR_ID")]
    space: Option<String>,
    /// Target persistent task id to claim/reuse (default: $SEDNA_TASK_ID)
    #[arg(long = "task-id", value_name = "ID")]
    task_id: Option<String>,
    #[arg(long)]
    selector: Option<String>,
    #[arg(long)]
    text: Option<String>,
    #[arg(long)]
    network: Option<String>,
    #[arg(long, default_value_t = 5_000)]
    interval_ms: u64,
    #[arg(long)]
    once: bool,
    #[arg(long)]
    webhook: Option<String>,
    #[arg(long = "webhook-header")]
    webhook_headers: Vec<String>,
    #[arg(long)]
    webhook_secret: Option<String>,
    #[arg(long)]
    json: bool,
}

fn parse_webhook_headers(raw: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Some((k, v)) = item.split_once(':') else {
            return Err(format!(
                "invalid --webhook-header {item:?}; expected \"Key: Value\""
            ));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(format!("empty header name in --webhook-header {item:?}"));
        }
        out.push((key.to_string(), v.trim().to_string()));
    }
    Ok(out)
}

fn connect_cli_client(who: &str) -> Result<Client, String> {
    let socket =
        protocol::socket_path().ok_or_else(|| "Sedna profile socket path not found".to_string())?;
    Client::connect(&socket, who, env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())
}

fn run_context_cli(args: ContextArgs) -> ExitCode {
    let client = match connect_cli_client("sedna context") {
        Ok(c) => c,
        Err(e) => {
            eprintln!("sedna context: {e}");
            return ExitCode::FAILURE;
        }
    };
    let timeout = Some(Duration::from_millis(DEFAULT_CLI_TIMEOUT_MS));
    let spaces_val = client
        .call("spaces", json!({}), timeout)
        .unwrap_or_else(|_| json!({}));
    let mut cookie_args = json!({ "action": "domains" });
    if let Some(p) = &args.profile {
        cookie_args["profile"] = json!(p);
    }
    if let Some(d) = &args.domain {
        cookie_args["domain"] = json!(d);
    }
    if let Some(l) = args.limit {
        cookie_args["limit"] = json!(l);
    }
    let domains_val = client
        .call("cookies", cookie_args, timeout)
        .unwrap_or_else(|_| json!({}));
    let mut auth_args = json!({ "action": "list" });
    if let Some(d) = &args.domain {
        auth_args["domain"] = json!(d);
    }
    let vault_val = client
        .call("auth", auth_args, timeout)
        .unwrap_or_else(|_| json!({}));

    let spaces = spaces_val
        .get("spaces")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let domains = domains_val
        .get("domains")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let out = json!({
        "spaces": spaces,
        "domains": domains,
        "vault": vault_val,
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string())
        );
    } else {
        let sc = out["spaces"].as_array().map_or(0, Vec::len);
        let dc = out["domains"].as_array().map_or(0, Vec::len);
        let cc = out["vault"]["credentials"].as_array().map_or(0, Vec::len);
        println!("Spaces: {sc}  Cookie domains: {dc}  Vault credentials: {cc}");
    }
    ExitCode::SUCCESS
}

fn run_auth_cli(args: AuthArgs) -> ExitCode {
    let (tool_args, json_out) = match args.sub {
        AuthSub::List { domain, json } => {
            let mut v = json!({ "action": "list" });
            if let Some(d) = domain {
                v["domain"] = json!(d);
            }
            (v, json)
        }
        AuthSub::Status { json } => (json!({ "action": "status" }), json),
        AuthSub::Login {
            id,
            tab,
            timeout_ms,
            json,
        } => {
            let mut v = json!({ "action": "login", "id": id });
            if let Some(t) = tab {
                v["tab"] = json!(t);
            }
            if let Some(ms) = timeout_ms {
                v["timeout_ms"] = json!(ms);
            }
            (v, json)
        }
        AuthSub::Fill {
            id,
            field,
            tab,
            selector,
            json,
        } => {
            let mut v = json!({ "action": "fill", "id": id, "field": field });
            if let Some(t) = tab {
                v["tab"] = json!(t);
            }
            if let Some(s) = selector {
                v["selector"] = json!(s);
            }
            (v, json)
        }
    };
    let client = match connect_cli_client("sedna auth") {
        Ok(c) => c,
        Err(e) => {
            eprintln!("sedna auth: {e}");
            return ExitCode::FAILURE;
        }
    };
    match client.call("auth", tool_args, None) {
        Ok(val) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                );
            } else if let Some(text) = val.get("text").and_then(Value::as_str) {
                println!("{text}");
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("sedna auth: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "script")]
fn run_collect_cli(args: CollectArgs) -> ExitCode {
    let headers = match parse_webhook_headers(&args.webhook_headers) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("sedna collect: {e}");
            return ExitCode::from(2);
        }
    };
    let mut opts = json!({
        "mode": args.mode,
        "auth": args.auth,
    });
    if let Some(p) = &args.profile {
        opts["profile"] = json!(p);
    }
    if let Some(url) = &args.webhook {
        let mut del = json!({ "url": url, "headers": headers });
        if let Some(sec) = &args.webhook_secret {
            del["secret"] = json!(sec);
        }
        opts["deliver"] = del;
    }
    let code = format!(
        "return await orbit.collect({}, {});",
        serde_json::to_string(&args.urls).unwrap_or_else(|_| "[]".into()),
        opts
    );
    let client = match connect_cli_client("sedna collect") {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("sedna collect: {e}");
            return ExitCode::FAILURE;
        }
    };
    let req = ScriptRequest {
        code,
        session: None,
        reset: false,
        timeout_ms: DEFAULT_CLI_TIMEOUT_MS,
        cancel: None,
    };
    match SessionManager::new().run(client, req) {
        Ok(out) => {
            let val = out.value;
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                );
            } else {
                println!("Collected {} item(s)", val["count"].as_u64().unwrap_or(0));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("sedna collect: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(feature = "script"))]
fn run_collect_cli(_args: CollectArgs) -> ExitCode {
    eprintln!("sedna collect requires the `script` feature");
    ExitCode::FAILURE
}

#[cfg(any(feature = "script", test))]
fn build_watch_script(
    url: &str,
    conditions: &[Value],
    timeout_ms: u64,
    space: Option<&str>,
    task_id: Option<&str>,
    close_tab: bool,
) -> String {
    let url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".into());
    let cond_json = serde_json::to_string(conditions).unwrap_or_else(|_| "[]".into());
    let mut open_opts = serde_json::Map::new();
    if let Some(s) = space.map(str::trim).filter(|s| !s.is_empty()) {
        open_opts.insert("space".into(), Value::String(s.to_string()));
    }
    if let Some(t) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
        open_opts.insert("task_id".into(), Value::String(t.to_string()));
    }
    let open_call = if open_opts.is_empty() {
        format!("await orbit.open({url_json})")
    } else {
        format!("await orbit.open({url_json}, {})", Value::Object(open_opts))
    };
    if close_tab {
        format!(
            "const p = {open_call}; try {{ return await p.watch({cond_json}, {{ timeout_ms: {timeout_ms} }}); }} finally {{ await p.close().catch(() => {{}}); }}"
        )
    } else {
        format!("const p = {open_call}; return await p.watch({cond_json}, {{ timeout_ms: {timeout_ms} }});")
    }
}

#[cfg(feature = "script")]
fn run_watch_cli(args: WatchArgs) -> ExitCode {
    let headers = match parse_webhook_headers(&args.webhook_headers) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("sedna watch: {e}");
            return ExitCode::from(2);
        }
    };
    let mut conditions = Vec::new();
    if let Some(s) = &args.selector {
        conditions.push(json!({ "kind": "selector", "value": s, "state": "visible" }));
    }
    if let Some(t) = &args.text {
        conditions.push(json!({ "kind": "text", "value": t }));
    }
    if let Some(n) = &args.network {
        conditions.push(json!({ "kind": "network", "value": n }));
    }
    if conditions.is_empty() {
        eprintln!("sedna watch: specify at least one of --selector, --text, or --network");
        return ExitCode::from(2);
    }

    let session = session_or_env(args.session);
    let space = space_or_env(args.space);
    let task_id = task_id_or_env(args.task_id);
    let close_tab = args.once && session.is_none() && space.is_none() && task_id.is_none();
    let code = build_watch_script(
        &args.url,
        &conditions,
        args.interval_ms.clamp(500, MAX_TIMEOUT_MS_CLI),
        space.as_deref(),
        task_id.as_deref(),
        close_tab,
    );

    let (sock_path, direct) = if session.is_some() {
        let sock = match socket() {
            Ok(s) => s,
            Err(code) => return code,
        };
        (Some(sock), None)
    } else {
        let client = match connect_cli_client("sedna watch") {
            Ok(c) => Arc::new(c),
            Err(e) => {
                eprintln!("sedna watch: {e}");
                return ExitCode::FAILURE;
            }
        };
        (None, Some((client, SessionManager::new())))
    };

    loop {
        let req = ScriptRequest {
            code: code.clone(),
            session: session.clone(),
            reset: false,
            timeout_ms: DEFAULT_CLI_TIMEOUT_MS,
            cancel: None,
        };
        let outcome = match (&session, &sock_path, &direct) {
            (Some(id), Some(sock), _) => session_host::run_in_session_with_binding(
                sock,
                id,
                req,
                space.as_deref(),
                task_id.as_deref(),
            ),
            (_, _, Some((client, sessions))) => sessions.run(client.clone(), req),
            _ => unreachable!(),
        };
        match outcome {
            Ok(out) => {
                let mut val = out.value;
                if let Some(hook) = &args.webhook {
                    match webhook::deliver_webhook(&webhook::WebhookRequest {
                        url: hook.clone(),
                        payload: val.clone(),
                        headers: headers.clone(),
                        secret: args.webhook_secret.clone(),
                        timeout_ms: webhook::DEFAULT_TIMEOUT_MS,
                        max_retries: webhook::DEFAULT_MAX_RETRIES,
                    }) {
                        Ok(receipt) => {
                            val["delivery"] = serde_json::to_value(receipt).unwrap_or(Value::Null);
                        }
                        Err(e) => {
                            eprintln!("sedna watch webhook error: {e}");
                        }
                    }
                }
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                    );
                } else {
                    println!("Watch matched on {}", args.url);
                }
                if args.once {
                    return ExitCode::SUCCESS;
                }
            }
            Err(e) => {
                eprintln!("sedna watch: {e}");
                if args.once {
                    return ExitCode::FAILURE;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(args.interval_ms.max(250)));
    }
}

#[cfg(not(feature = "script"))]
fn run_watch_cli(_args: WatchArgs) -> ExitCode {
    eprintln!("sedna watch requires the `script` feature");
    ExitCode::FAILURE
}

const MAX_TIMEOUT_MS_CLI: u64 = 600_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_import_list_flags() {
        assert_eq!(
            parse_import_args(&["list"]),
            Ok(ImportCommand::List {
                data_path: None,
                json: false,
            })
        );
        assert_eq!(
            parse_import_args(&["list", "--data-path", "/tmp/chrome", "--json"]),
            Ok(ImportCommand::List {
                data_path: Some("/tmp/chrome".into()),
                json: true,
            })
        );
    }

    #[test]
    fn parses_multi_browser_blocks_only_and_target() {
        let cmd = parse_import_args(&[
            "--browser",
            "chrome",
            "--profile",
            "Default",
            "Profile 1",
            "--browser",
            "edge",
            "--data-path",
            "/tmp/edge",
            "--only",
            "cookies,bookmarks",
            "--target",
            "new-space",
            "--json",
        ])
        .unwrap();

        assert_eq!(
            cmd,
            ImportCommand::Run {
                blocks: vec![
                    BrowserBlock {
                        browser: "chrome".into(),
                        profiles: vec!["Default".into(), "Profile 1".into()],
                        data_path: None,
                    },
                    BrowserBlock {
                        browser: "edge".into(),
                        profiles: Vec::new(),
                        data_path: Some("/tmp/edge".into()),
                    },
                ],
                cookies: true,
                bookmarks: true,
                history: false,
                extensions: false,
                placement: "new-space".into(),
                json: true,
            }
        );
    }

    #[test]
    fn rejects_invalid_import_flags() {
        assert!(parse_import_args(&["--profile", "Default"]).is_err());
        assert!(parse_import_args(&["--browser", "chrome", "--only", "passwords"]).is_err());
        assert!(parse_import_args(&["--browser", "chrome", "--target", "space:abc"]).is_err());
    }

    #[test]
    fn parses_run_flags_and_sources() {
        assert_eq!(
            parse_run_args(&[]),
            Ok(RunCommand::Exec {
                source: RunSource::Stdin,
                session: None,
                space: None,
                task_id: None,
                reset: false,
                timeout_ms: DEFAULT_CLI_TIMEOUT_MS,
                json: false,
            })
        );
        assert_eq!(
            parse_run_args(&[
                "-e",
                "1 + 2",
                "--session",
                "work",
                "--space",
                "Work",
                "--task-id",
                "tk-9",
                "--reset",
                "--timeout-ms",
                "5000",
                "--json"
            ]),
            Ok(RunCommand::Exec {
                source: RunSource::Eval("1 + 2".into()),
                session: Some("work".into()),
                space: Some("Work".into()),
                task_id: Some("tk-9".into()),
                reset: true,
                timeout_ms: 5000,
                json: true,
            })
        );
        assert_eq!(
            parse_run_args(&["workflow.js"]),
            Ok(RunCommand::Exec {
                source: RunSource::File("workflow.js".into()),
                session: None,
                space: None,
                task_id: None,
                reset: false,
                timeout_ms: DEFAULT_CLI_TIMEOUT_MS,
                json: false,
            })
        );
        assert_eq!(parse_run_args(&["--help"]), Ok(RunCommand::Help));
        assert!(parse_run_args(&["-e", "1", "file.js"]).is_err());
        assert!(parse_run_args(&["--timeout-ms", "nope"]).is_err());
        assert!(parse_run_args(&["--session"]).is_err());
        assert!(parse_run_args(&["--space", ""]).is_err());
        assert!(parse_run_args(&["--task-id", ""]).is_err());
    }

    #[test]
    fn parses_session_subcommands() {
        assert_eq!(parse_session_args(&[]), Ok(SessionCommand::Help));
        assert_eq!(
            parse_session_args(&["list"]),
            Ok(SessionCommand::List { json: false })
        );
        assert_eq!(
            parse_session_args(&["list", "--json"]),
            Ok(SessionCommand::List { json: true })
        );
        assert_eq!(
            parse_session_args(&["close", "s1"]),
            Ok(SessionCommand::Close { id: "s1".into() })
        );
        assert!(parse_session_args(&["close"]).is_err());
        assert!(parse_session_args(&["bogus"]).is_err());
    }

    #[test]
    fn parses_install_skill_gemini_and_antigravity_clients() {
        let gemini = parse_install_skill_args(&["--client", "gemini", "--json"])
            .unwrap()
            .unwrap();
        assert_eq!(gemini.clients, vec![skill::SkillClient::Gemini]);
        assert!(gemini.json_out);

        let agy = parse_install_skill_args(&["--client", "antigravity"])
            .unwrap()
            .unwrap();
        assert_eq!(agy.clients, vec![skill::SkillClient::Gemini]);

        let all = parse_install_skill_args(&["--client", "all"])
            .unwrap()
            .unwrap();
        assert!(all.clients.contains(&skill::SkillClient::Gemini));
    }

    #[test]
    fn parses_skill_save_and_run_args() {
        let save = parse_skill_save_args(&[
            "hn-top",
            "-e",
            "return 42;",
            "--description",
            "Fetch HN",
            "--domains",
            "news.ycombinator.com, example.com",
            "--json",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(save.name, "hn-top");
        assert_eq!(save.code.as_deref(), Some("return 42;"));
        assert_eq!(save.description, "Fetch HN");
        assert_eq!(save.domains, vec!["news.ycombinator.com", "example.com"]);
        assert!(save.json_out);

        let run = parse_skill_run_args(&[
            "hn-top",
            "--args",
            r#"{"limit":10}"#,
            "--session",
            "s1",
            "--timeout-ms",
            "5000",
            "--json",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(run.name, "hn-top");
        assert_eq!(run.args_json, json!({ "limit": 10 }));
        assert_eq!(run.session.as_deref(), Some("s1"));
        assert_eq!(run.timeout_ms, 5000);
        assert!(run.json_out);
    }

    #[test]
    fn extract_active_tab_prefers_showing_over_first() {
        let payload = json!({
            "tabs": [
                { "id": "t1", "url": "https://first.example", "showing": false },
                { "id": "t2", "url": "https://shown.example", "showing": true },
            ]
        });
        assert_eq!(
            extract_active_tab_and_url(&payload),
            (Some("t2".into()), Some("https://shown.example".into()))
        );
        assert_eq!(
            extract_tab_url_by_id(&payload, "t1"),
            Some("https://first.example".into())
        );
    }

    #[cfg(feature = "script")]
    #[test]
    fn run_notes_flag_silent_runs_and_tabs_lost_without_a_session() {
        let out = |value: Value, logs: Vec<String>, left_tabs_open: bool| ScriptOutput {
            value,
            image: None,
            logs,
            duration_ms: 1,
            left_tabs_open,
        };
        let silent = run_notes(&out(Value::Null, vec![], false), false);
        assert_eq!(silent.len(), 1);
        assert!(silent[0].contains("returned nothing"));
        assert!(run_notes(&out(json!(2), vec![], false), true).is_empty());
        assert!(run_notes(&out(Value::Null, vec!["hi".into()], false), true).is_empty());

        let lost = run_notes(&out(json!("t1"), vec![], true), true);
        assert_eq!(lost.len(), 1);
        assert!(lost[0].contains("--session"));
        assert!(run_notes(&out(json!("t1"), vec![], true), false).is_empty());
    }

    #[cfg(feature = "script")]
    #[test]
    fn format_run_output_preserves_extracted_image() {
        let out = ScriptOutput {
            value: json!({}),
            image: Some(json!({ "data": "iVBOR", "mime": "image/png" })),
            logs: vec![],
            duration_ms: 12,
            left_tabs_open: false,
        };
        let as_json = format_run_json(&out);
        assert_eq!(as_json["image"]["data"], json!("iVBOR"));
        assert_eq!(as_json["image"]["mime"], json!("image/png"));

        let merged = value_with_image(&out);
        assert_eq!(
            merged,
            json!({ "image": { "data": "iVBOR", "mime": "image/png" } })
        );
    }

    #[test]
    fn parses_pa_context_collect_auth_and_watch_subcommands() {
        let ctx = Cli::try_parse_from([
            "sedna",
            "context",
            "--profile",
            "Work",
            "--domain",
            "github.com",
            "--limit",
            "50",
            "--json",
        ])
        .unwrap();
        match ctx.command {
            Command::Context(a) => {
                assert_eq!(a.profile.as_deref(), Some("Work"));
                assert_eq!(a.domain.as_deref(), Some("github.com"));
                assert_eq!(a.limit, Some(50));
                assert!(a.json);
            }
            _ => panic!("expected Context"),
        }

        let col = Cli::try_parse_from([
            "sedna",
            "collect",
            "https://a.example",
            "https://b.example",
            "--mode",
            "apis",
            "--profile",
            "Main",
            "--auth",
            "handoff",
            "--webhook",
            "https://hook.example/in",
            "--webhook-header",
            "Authorization: Bearer tok",
            "--webhook-secret",
            "s3cr3t",
            "--json",
        ])
        .unwrap();
        match col.command {
            Command::Collect(a) => {
                assert_eq!(a.urls, vec!["https://a.example", "https://b.example"]);
                assert_eq!(a.mode, "apis");
                assert_eq!(a.profile.as_deref(), Some("Main"));
                assert_eq!(a.auth, "handoff");
                assert_eq!(a.webhook.as_deref(), Some("https://hook.example/in"));
                assert_eq!(a.webhook_headers, vec!["Authorization: Bearer tok"]);
                assert_eq!(a.webhook_secret.as_deref(), Some("s3cr3t"));
                assert!(a.json);
            }
            _ => panic!("expected Collect"),
        }

        let auth_fill = Cli::try_parse_from([
            "sedna",
            "auth",
            "fill",
            "cred_1",
            "--field",
            "totp",
            "--tab",
            "t3",
            "--selector",
            "input[name=otp]",
            "--json",
        ])
        .unwrap();
        match auth_fill.command {
            Command::Auth(AuthArgs {
                sub:
                    AuthSub::Fill {
                        id,
                        field,
                        tab,
                        selector,
                        json,
                    },
            }) => {
                assert_eq!(id, "cred_1");
                assert_eq!(field, "totp");
                assert_eq!(tab.as_deref(), Some("t3"));
                assert_eq!(selector.as_deref(), Some("input[name=otp]"));
                assert!(json);
            }
            _ => panic!("expected Auth Fill"),
        }

        assert!(Cli::try_parse_from(["sedna", "auth", "status", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["sedna", "auth", "list", "--domain", "x.com"]).is_ok());
        assert!(Cli::try_parse_from([
            "sedna",
            "auth",
            "login",
            "cred_1",
            "--tab",
            "t1",
            "--timeout-ms",
            "15000"
        ])
        .is_ok());

        let watch = Cli::try_parse_from([
            "sedna",
            "watch",
            "https://status.example",
            "--session",
            "watch-s1",
            "--space",
            "Ops",
            "--task-id",
            "ops-watch",
            "--selector",
            ".ready",
            "--text",
            "Deployed",
            "--network",
            "/api/status",
            "--interval-ms",
            "2000",
            "--once",
            "--webhook",
            "https://hook.example/w",
            "--webhook-secret",
            "sec",
            "--json",
        ])
        .unwrap();
        match watch.command {
            Command::Watch(a) => {
                assert_eq!(a.url, "https://status.example");
                assert_eq!(a.session.as_deref(), Some("watch-s1"));
                assert_eq!(a.space.as_deref(), Some("Ops"));
                assert_eq!(a.task_id.as_deref(), Some("ops-watch"));
                assert_eq!(a.selector.as_deref(), Some(".ready"));
                assert_eq!(a.text.as_deref(), Some("Deployed"));
                assert_eq!(a.network.as_deref(), Some("/api/status"));
                assert_eq!(a.interval_ms, 2000);
                assert!(a.once);
                assert_eq!(a.webhook.as_deref(), Some("https://hook.example/w"));
                assert_eq!(a.webhook_secret.as_deref(), Some("sec"));
                assert!(a.json);
            }
            _ => panic!("expected Watch"),
        }

        let save_kind = Cli::try_parse_from([
            "sedna",
            "skill",
            "save",
            "my-api",
            "-e",
            "return 1;",
            "--kind",
            "api",
            "--json",
        ])
        .unwrap();
        match save_kind.command {
            Command::Skill(SkillCliArgs {
                sub: Some(SkillSub::Save(a)),
                ..
            }) => {
                assert_eq!(a.name, "my-api");
                assert_eq!(a.kind, "api");
                assert!(a.json_out);
            }
            _ => panic!("expected Skill Save"),
        }

        let init_cmd = Cli::try_parse_from([
            "sedna",
            "skill",
            "init",
            "gh-login",
            "--kind",
            "login",
            "--domain",
            "github.com",
            "--url",
            "https://github.com/login",
            "--credential",
            "cred_gh",
            "--description",
            "GitHub login",
            "--json",
        ])
        .unwrap();
        match init_cmd.command {
            Command::Skill(SkillCliArgs {
                sub: Some(SkillSub::Init(a)),
                ..
            }) => {
                assert_eq!(a.name, "gh-login");
                assert_eq!(a.kind, "login");
                assert_eq!(a.domain.as_deref(), Some("github.com"));
                assert_eq!(a.url.as_deref(), Some("https://github.com/login"));
                assert_eq!(a.credential.as_deref(), Some("cred_gh"));
                assert_eq!(a.description, "GitHub login");
                assert!(a.json_out);
            }
            _ => panic!("expected Skill Init"),
        }

        let poll_cmd = Cli::try_parse_from([
            "sedna",
            "skill",
            "poll",
            "hn-poll",
            "--session",
            "poll-s1",
            "--space",
            "Research",
            "--task-id",
            "hn-task",
            "--interval-ms",
            "1500",
            "--webhook",
            "https://hook.example/poll",
            "--webhook-header",
            "X-Test: 1",
            "--webhook-secret",
            "sec",
            "--state-file",
            "/tmp/hn.sha256",
            "--once",
            "--emit-initial",
            "--params",
            "{\"limit\":5}",
            "--json",
        ])
        .unwrap();
        match poll_cmd.command {
            Command::Skill(SkillCliArgs {
                sub: Some(SkillSub::Poll(a)),
                ..
            }) => {
                assert_eq!(a.name, "hn-poll");
                assert_eq!(a.session.as_deref(), Some("poll-s1"));
                assert_eq!(a.space.as_deref(), Some("Research"));
                assert_eq!(a.task_id.as_deref(), Some("hn-task"));
                assert_eq!(a.interval_ms, 1500);
                assert_eq!(a.webhook.as_deref(), Some("https://hook.example/poll"));
                assert_eq!(a.webhook_headers, vec!["X-Test: 1"]);
                assert_eq!(a.webhook_secret.as_deref(), Some("sec"));
                assert_eq!(
                    a.state_file.as_deref(),
                    Some(std::path::Path::new("/tmp/hn.sha256"))
                );
                assert!(a.once);
                assert!(a.emit_initial);
                assert_eq!(a.params, "{\"limit\":5}");
                assert!(a.json_out);
            }
            _ => panic!("expected Skill Poll"),
        }
    }

    #[test]
    fn space_and_task_id_flags_and_env_fallback_work() {
        let cmd = Cli::command();
        for (path, label) in [
            (vec!["run"], "run"),
            (vec!["watch"], "watch"),
            (vec!["skill", "poll"], "skill poll"),
        ] {
            let mut sub = &cmd;
            for name in path {
                sub = sub
                    .find_subcommand(name)
                    .unwrap_or_else(|| panic!("missing subcommand {name}"));
            }
            assert!(
                sub.get_arguments().any(|a| a.get_id() == "space"),
                "{label} missing --space"
            );
            assert!(
                sub.get_arguments().any(|a| a.get_id() == "task_id"),
                "{label} missing --task-id"
            );
            assert!(
                sub.get_arguments().any(|a| a.get_id() == "session"),
                "{label} missing --session"
            );
        }

        // CLI overrides env; empty/hyphenated values are ignored.
        assert_eq!(
            resolve_arg_with_env(Some(" Work ".into()), Some("Home".into())).as_deref(),
            Some("Work")
        );
        assert_eq!(
            resolve_arg_with_env(None, Some(" Home ".into())).as_deref(),
            Some("Home")
        );
        assert_eq!(
            resolve_arg_with_env(Some("   ".into()), Some("tk-env".into())).as_deref(),
            Some("tk-env")
        );
        assert_eq!(resolve_arg_with_env(None, Some("-bad".into())), None);
    }

    #[test]
    fn build_watch_script_omits_new_tab_and_passes_binding_options() {
        let conds = vec![json!({ "kind": "selector", "value": ".ready", "state": "visible" })];
        let bare = build_watch_script("https://example.com", &conds, 5000, None, None, false);
        assert!(bare.contains("await orbit.open(\"https://example.com\")"));
        assert!(!bare.contains("new_tab"));
        assert!(!bare.contains("p.close()"));

        let bound = build_watch_script(
            "https://example.com",
            &conds,
            5000,
            Some("Work"),
            Some("tk-1"),
            false,
        );
        assert!(bound.contains("await orbit.open(\"https://example.com\", "));
        assert!(bound.contains("\"space\":\"Work\""));
        assert!(bound.contains("\"task_id\":\"tk-1\""));
        assert!(!bound.contains("new_tab"));
        assert!(!bound.contains("p.close()"));

        let oneshot = build_watch_script("https://example.com", &conds, 5000, None, None, true);
        assert!(oneshot.contains("p.close()"));
        assert!(!oneshot.contains("new_tab"));
    }

    #[test]
    fn skill_poll_state_hash_and_change_detection() {
        let h1 = canonical_result_hash(&json!({ "a": 1, "b": "x" }));
        let h2 = canonical_result_hash(&json!({ "a": 1, "b": "x" }));
        let h3 = canonical_result_hash(&json!({ "a": 2, "b": "x" }));
        assert_eq!(h1.len(), 64);
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);

        // No prior state -> always changed.
        assert!(evaluate_poll_change(None, &h1, true, false));
        // Same hash, prior state exists, no emit_initial -> unchanged.
        assert!(!evaluate_poll_change(Some(&h1), &h1, true, false));
        // Same hash, prior state exists, emit_initial on first tick -> changed.
        assert!(evaluate_poll_change(Some(&h1), &h1, true, true));
        // Same hash, prior state exists, emit_initial on subsequent tick -> unchanged.
        assert!(!evaluate_poll_change(Some(&h1), &h1, false, true));
        // Different hash -> changed.
        assert!(evaluate_poll_change(Some(&h1), &h3, false, false));

        let tmp = std::env::temp_dir().join(format!(
            "sedna-poll-state-test-{}.sha256",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(load_poll_state_hash(&tmp).unwrap(), None);
        save_poll_state_hash(&tmp, &h1).unwrap();
        assert_eq!(
            load_poll_state_hash(&tmp).unwrap().as_deref(),
            Some(h1.as_str())
        );
        let _ = std::fs::remove_file(&tmp);
    }
}
