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

#[cfg(unix)]
use std::time::Duration;
#[cfg(all(unix, feature = "script"))]
use std::{io::Read, sync::Arc};

#[cfg(all(unix, feature = "script"))]
use orbit_agent::script::{session_host, ScriptRequest, SessionManager, MAX_TIMEOUT_MS};
#[cfg(unix)]
use orbit_agent::{
    audit, client::Client, doctor, install, mcp, protocol, record, setup, skill, skills_store,
    tools,
};
#[cfg(unix)]
use serde_json::{json, Value};

const DEFAULT_CLI_TIMEOUT_MS: u64 = 60_000;
const MAX_CLI_TIMEOUT_MS: u64 = 600_000;

const USAGE: &str = "\
Command-line interface for Orbit Browser.

Usage:
  orbit import list [--data-path <dir>] [--json]
  orbit import --browser <browser> [--profile <dir> ...] [--data-path <dir>]
               [--only <items>] [--target <current|new-space|space:ID>] [--json]
  orbit mcp [--slim | --micro]
                             Serve MCP on stdin and stdout (--slim: 7-tool; --micro: 1-tool Code Mode).
                             Add to Claude Code: claude mcp add orbit -- \"<path to this>\" mcp --slim
  orbit run [-e <code> | <file>] [--session <id>] [--reset] [--timeout-ms <ms>] [--json]
                             Run a JavaScript workflow against Orbit (reads stdin if no -e or file)
  orbit session list [--json]
                             List active persistent script sessions
  orbit session close <id>   Close a persistent script session
  orbit call <tool> [json]   Call one agent tool, with its arguments as a JSON object
  orbit tools                List the agent tools
  orbit install-cli [--path <dest>] [--source <bin>] [--uninstall] [--json]
                             Install or remove the `orbit` symlink in PATH
  orbit setup-mcp [--client <name>] [--command <path>] [--slim | --micro | --full] [--dry-run] [--uninstall] [--json]
                             Configure Claude Code, Cursor, Antigravity, Codex, Gemini CLI, or Windsurf (defaults to --slim)
  orbit skill [--json]       Print the built-in Orbit Browser SKILL.md
  orbit skill <save|list|run|rm> ...
                             Manage and run compiled local skills (~/.orbit/skills)
  orbit record <name> [--url <url>] [--description <desc>] [--tab <id>] [--duration-ms <ms>] [--json]
                             Record GUI interactions in Orbit into a reusable local skill
  orbit install-skill [--dir <path>] [--client <claude|agents|codex|gemini|antigravity|all>] [--uninstall] [--json]
                             Install or remove the built-in Orbit Browser skill
  orbit doctor [--json]      Check Orbit CLI, sockets, sessions, and MCP client setup
  orbit status [--json]      Show live Orbit Browser & agent status
  orbit audit [--tail N] [--since <dur|iso|ms>] [--tool <name>] [--path <file>] [--json]
                             Inspect local agent tool call audit log
  orbit --version

For `orbit import`, Orbit Browser only needs to be running (Experimental Agents is not required).
For `orbit mcp` / `orbit run` / `orbit call`, turn on Settings › Experimental › Let agents use Orbit.";

const RUN_USAGE: &str = "\
orbit run - Run a JavaScript workflow in Orbit's embedded QuickJS-NG runtime

Usage:
  orbit run [-e <code> | <file>] [--session <id>] [--reset] [--timeout-ms <ms>] [--json]

Options:
  -e, --eval <code>          Inline JavaScript source to execute
  --session <id>             Persist top-level variables and Page handles across runs
  --reset                    Reset the named session before running
  --timeout-ms <ms>          Execution timeout in milliseconds (100-600000, default 60000)
  --json                     Print JSON { value, logs, duration_ms }

If neither -e nor <file> is provided, source code is read from stdin.";

const SESSION_USAGE: &str = "\
orbit session - Manage persistent script sessions

Usage:
  orbit session list [--json]
  orbit session close <id>";

const AUDIT_USAGE: &str = "\
orbit audit - Inspect the local JSONL agent tool call audit log

Usage:
  orbit audit [--tail N] [--since <dur|iso|ms>] [--tool <name>] [--path <file>] [--json]

Options:
  --tail <N>                 Show the last N matching entries (default 50)
  --since <dur|iso|ms>       Filter entries at or after 30s, 5m, 2h, 1d, UTC RFC3339, or epoch ms
  --tool <name>              Filter entries by tool name
  --path <file>              Read a specific audit log file instead of the profile default
  --json                     Print JSON { path, count, entries }";

const IMPORT_USAGE: &str = "\
orbit import - Import data from other browsers into the running Orbit Browser

Usage:
  orbit import list [--data-path <dir>] [--json]
  orbit import --browser <browser> [--profile <dir-name> ...] [--data-path <dir>]
               [--browser <browser> [--profile <dir-name> ...] [--data-path <dir>] ...]
               [--only <cookies,bookmarks,history,extensions>]
               [--target <current|new-space|space:ID>] [--json]

Options:
  --browser <key>            Browser key (e.g. chrome, arc, dia, edge, brave, firefox, zen)
  --profile <dir-or-name>... One or more profile directory names or display names for the
                             most recent --browser block (omit to import all its profiles)
  --data-path <dir>          Custom Chromium User Data folder for the most recent block
  --only <csv>               Comma-separated subset of: cookies, bookmarks, history, extensions
                             (defaults to all four; cookies run first)
  --target <placement>       current (default), new-space (one Space/profile per source),
                             or space:<id>
  --json                     Print raw JSON output

Examples:
  orbit import list
  orbit import --browser chrome --profile Default --only cookies
  orbit import --browser chrome --profile Default \"Profile 1\" --target new-space
  orbit import --browser arc --profile Default";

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
                other => return Err(format!("unknown option for `orbit import list`: {other}")),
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
        return Err("at least one --browser <key> is required (or run `orbit import list`)".into());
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum RunCommand {
    Help,
    Exec {
        source: RunSource,
        session: Option<String>,
        reset: bool,
        timeout_ms: u64,
        json: bool,
    },
}

fn parse_run_args(args: &[&str]) -> Result<RunCommand, String> {
    let mut source: Option<RunSource> = None;
    let mut session: Option<String> = None;
    let mut reset = false;
    let mut timeout_ms = DEFAULT_CLI_TIMEOUT_MS;
    let mut json_out = false;
    let mut i = 0;

    while i < args.len() {
        match args[i] {
            "-h" | "--help" => return Ok(RunCommand::Help),
            "-e" | "--eval" => {
                let code = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{} requires JavaScript code", args[i]))?;
                if source.is_some() {
                    return Err("cannot specify both -e/--eval and a script file".into());
                }
                source = Some(RunSource::Eval((*code).to_string()));
                i += 2;
            }
            "--session" => {
                let id = args
                    .get(i + 1)
                    .ok_or_else(|| "--session requires a session id".to_string())?;
                if id.is_empty() || id.starts_with('-') {
                    return Err("--session requires a non-empty session id".into());
                }
                session = Some((*id).to_string());
                i += 2;
            }
            "--reset" => {
                reset = true;
                i += 1;
            }
            "--timeout-ms" => {
                let raw = args.get(i + 1).ok_or_else(|| {
                    "--timeout-ms requires an integer in milliseconds".to_string()
                })?;
                let parsed = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout-ms value {raw:?}"))?;
                timeout_ms = parsed.clamp(100, MAX_CLI_TIMEOUT_MS);
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                let path = args
                    .get(i + 1)
                    .ok_or_else(|| "expected a script file path after `--`".to_string())?;
                if source.is_some() {
                    return Err("cannot specify multiple script sources".into());
                }
                if i + 2 < args.len() {
                    return Err(format!("unexpected extra argument: {}", args[i + 2]));
                }
                source = Some(RunSource::File((*path).to_string()));
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for `orbit run`: {other}"));
            }
            file => {
                if source.is_some() {
                    return Err(format!("unexpected extra argument: {file}"));
                }
                source = Some(RunSource::File((*file).to_string()));
                i += 1;
            }
        }
    }

    Ok(RunCommand::Exec {
        source: source.unwrap_or(RunSource::Stdin),
        session,
        reset,
        timeout_ms,
        json: json_out,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionCommand {
    Help,
    List { json: bool },
    Close { id: String },
}

fn parse_session_args(args: &[&str]) -> Result<SessionCommand, String> {
    match args {
        [] | ["help" | "--help" | "-h"] => Ok(SessionCommand::Help),
        ["list"] => Ok(SessionCommand::List { json: false }),
        ["list", "--json"] => Ok(SessionCommand::List { json: true }),
        ["list", "-h" | "--help"] => Ok(SessionCommand::Help),
        ["list", other, ..] => Err(format!("unknown option for `orbit session list`: {other}")),
        ["close", "-h" | "--help"] => Ok(SessionCommand::Help),
        ["close"] => Err("`orbit session close` requires a session id".into()),
        ["close", id] if !id.is_empty() && !id.starts_with('-') => {
            Ok(SessionCommand::Close { id: (*id).into() })
        }
        ["close", other, ..] => Err(format!(
            "invalid session id for `orbit session close`: {other}"
        )),
        [other, ..] => Err(format!("unknown subcommand `orbit session {other}`")),
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments.as_slice() {
        ["mcp"] => serve(mcp::McpMode::Full),
        ["mcp", "--slim"] => serve(mcp::McpMode::Slim),
        ["mcp", "--micro"] => serve(mcp::McpMode::Micro),
        ["mcp", "--help" | "-h"] => {
            println!("Usage: orbit mcp [--slim | --micro]\n\nServe MCP on stdin and stdout.\nPass --slim for the 7-tool Script-First surface, or --micro for 1-tool Code Mode.");
            ExitCode::SUCCESS
        }
        ["mcp", other, ..] => {
            eprintln!("orbit mcp: unknown option {other}\nUsage: orbit mcp [--slim | --micro]");
            ExitCode::from(2)
        }
        ["run", rest @ ..] => run_script_cli(rest),
        ["session", rest @ ..] => run_session_cli(rest),
        ["__session-host", id] => run_session_host(id),
        ["call", tool] => call(tool, "{}"),
        ["call", tool, json] => call(tool, json),
        ["tools"] => list(),
        ["install-cli", rest @ ..] => run_install_cli(rest),
        ["setup-mcp", rest @ ..] => run_setup_mcp(rest),
        ["skill", rest @ ..] => run_skill_cli(rest),
        ["record", rest @ ..] => run_record_cli(rest),
        ["install-skill", rest @ ..] => run_install_skill_cli(rest),
        ["doctor", rest @ ..] => run_doctor_cli(rest),
        ["status", rest @ ..] => run_status_cli(rest),
        ["audit", rest @ ..] => run_audit_cli(rest),
        ["import", rest @ ..] => run_import_cli(rest),
        ["--version" | "-V"] => {
            println!("orbit {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        ["help" | "--help" | "-h"] => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(unix)]
fn socket() -> Result<std::path::PathBuf, ExitCode> {
    protocol::socket_path().ok_or_else(|| {
        eprintln!("orbit: HOME isn't set, so Orbit's folder can't be found");
        ExitCode::FAILURE
    })
}

#[cfg(unix)]
fn cli_socket() -> Result<std::path::PathBuf, ExitCode> {
    protocol::cli_socket_path().ok_or_else(|| {
        eprintln!("orbit: HOME isn't set, so Orbit's folder can't be found");
        ExitCode::FAILURE
    })
}

#[cfg(unix)]
fn connect_cli() -> Result<Client, ExitCode> {
    let path = cli_socket()?;
    Client::connect(&path, "orbit import", env!("CARGO_PKG_VERSION")).map_err(|error| {
        eprintln!(
            "orbit import: could not reach Orbit Browser ({}). Make sure Orbit Browser is running.",
            error.message
        );
        ExitCode::FAILURE
    })
}

#[cfg(unix)]
fn run_import_cli(args: &[&str]) -> ExitCode {
    let command = match parse_import_args(args) {
        Ok(cmd) => cmd,
        Err(message) => {
            eprintln!("orbit import: {message}\n\n{IMPORT_USAGE}");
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
                    eprintln!("orbit import: {} ({})", error.message, error.code);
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
                    eprintln!("orbit import: {} ({})", error.message, error.code);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[cfg(unix)]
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
                "{:<14} {:<18} {:<20} macOS blocked access (grant Full Disk Access to Orbit Browser in System Settings)",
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

#[cfg(unix)]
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

#[cfg(unix)]
fn serve(mode: mcp::McpMode) -> ExitCode {
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    mcp::serve_mode(socket, std::io::stdin().lock(), std::io::stdout(), mode);
    ExitCode::SUCCESS
}

#[cfg(all(unix, feature = "script"))]
fn run_script_cli(args: &[&str]) -> ExitCode {
    let command = match parse_run_args(args) {
        Ok(cmd) => cmd,
        Err(message) => {
            eprintln!("orbit run: {message}\n\n{RUN_USAGE}");
            return ExitCode::from(2);
        }
    };
    let RunCommand::Exec {
        source,
        session,
        reset,
        timeout_ms,
        json: json_out,
    } = command
    else {
        println!("{RUN_USAGE}");
        return ExitCode::SUCCESS;
    };

    let code = match source {
        RunSource::Eval(code) => code,
        RunSource::File(path) => match std::fs::read_to_string(&path) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("orbit run: could not read {path:?}: {error}");
                return ExitCode::FAILURE;
            }
        },
        RunSource::Stdin => {
            let mut buf = String::new();
            if let Err(error) = std::io::stdin().read_to_string(&mut buf) {
                eprintln!("orbit run: could not read stdin: {error}");
                return ExitCode::FAILURE;
            }
            buf
        }
    };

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
    let outcome = match session {
        Some(id) => session_host::run_in_session(&socket, &id, req),
        None => Client::connect(&socket, "orbit run", env!("CARGO_PKG_VERSION"))
            .and_then(|client| SessionManager::new().run(Arc::new(client), req)),
    };
    match outcome {
        Ok(out) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "value": out.value,
                        "logs": out.logs,
                        "duration_ms": out.duration_ms,
                    }))
                    .unwrap_or_default()
                );
            } else {
                for line in &out.logs {
                    println!("{line}");
                }
                if !(out.value.is_null() && !out.logs.is_empty()) {
                    match &out.value {
                        Value::String(s) => println!("{s}"),
                        other => println!(
                            "{}",
                            serde_json::to_string_pretty(other).unwrap_or_default()
                        ),
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("orbit run: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(unix, feature = "script")))]
fn run_script_cli(args: &[&str]) -> ExitCode {
    if matches!(parse_run_args(args), Ok(RunCommand::Help)) {
        println!("{RUN_USAGE}");
        return ExitCode::SUCCESS;
    }
    eprintln!("orbit run: script support is not enabled in this build");
    ExitCode::FAILURE
}

#[cfg(all(unix, feature = "script"))]
fn run_session_cli(args: &[&str]) -> ExitCode {
    let command = match parse_session_args(args) {
        Ok(cmd) => cmd,
        Err(message) => {
            eprintln!("orbit session: {message}\n\n{SESSION_USAGE}");
            return ExitCode::from(2);
        }
    };
    match command {
        SessionCommand::Help => {
            println!("{SESSION_USAGE}");
            ExitCode::SUCCESS
        }
        SessionCommand::List { json: json_out } => {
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
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).unwrap_or_default()
                );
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
        SessionCommand::Close { id } => {
            let socket = match socket() {
                Ok(socket) => socket,
                Err(code) => return code,
            };
            match session_host::close_session(&socket, &id) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("orbit session close: {} ({})", error.message, error.code);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[cfg(not(all(unix, feature = "script")))]
fn run_session_cli(args: &[&str]) -> ExitCode {
    if matches!(parse_session_args(args), Ok(SessionCommand::Help)) {
        println!("{SESSION_USAGE}");
        return ExitCode::SUCCESS;
    }
    eprintln!("orbit session: script support is not enabled in this build");
    ExitCode::FAILURE
}

#[cfg(all(unix, feature = "script"))]
fn run_session_host(id: &str) -> ExitCode {
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    match session_host::serve_session(&socket, id, Duration::from_secs(1800)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("orbit __session-host: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(unix, feature = "script")))]
fn run_session_host(_id: &str) -> ExitCode {
    eprintln!("orbit __session-host: script support is not enabled in this build");
    ExitCode::FAILURE
}

fn next_flag_value<'a>(
    subcmd: &str,
    args: &[&'a str],
    index: &mut usize,
    flag: &str,
    missing_desc: &str,
) -> Result<&'a str, ExitCode> {
    let Some(val) = args.get(*index + 1) else {
        eprintln!("orbit {subcmd}: {flag} requires {missing_desc}");
        return Err(ExitCode::from(2));
    };
    *index += 2;
    Ok(*val)
}

fn push_unique<T: Copy + PartialEq>(out: &mut Vec<T>, item: T) {
    if !out.contains(&item) {
        out.push(item);
    }
}

fn parse_client_list<T: Copy + PartialEq>(
    subcmd: &str,
    raw: &str,
    all: &[T],
    parse_one: fn(&str) -> Result<T, String>,
    out: &mut Vec<T>,
) -> Result<(), ExitCode> {
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.eq_ignore_ascii_case("all") {
            for &c in all {
                push_unique(out, c);
            }
            continue;
        }
        match parse_one(part) {
            Ok(c) => push_unique(out, c),
            Err(err) => {
                eprintln!("orbit {subcmd}: {err}");
                return Err(ExitCode::from(2));
            }
        }
    }
    Ok(())
}

fn require_home(subcmd: &str) -> Result<std::path::PathBuf, ExitCode> {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            eprintln!("orbit {subcmd}: HOME is not set");
            ExitCode::FAILURE
        })
}

fn print_json_pretty(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

#[cfg(unix)]
struct InstallCliArgs {
    source: Option<std::path::PathBuf>,
    dest: Option<std::path::PathBuf>,
    uninstall: bool,
    json_out: bool,
}

#[cfg(unix)]
fn parse_install_cli_args(args: &[&str]) -> Result<Option<InstallCliArgs>, ExitCode> {
    let mut opts = InstallCliArgs {
        source: None,
        dest: None,
        uninstall: false,
        json_out: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--help" | "-h" => {
                println!(
                    "Usage: orbit install-cli [--path <dest>] [--source <bin>] [--uninstall] [--json]"
                );
                return Ok(None);
            }
            "--uninstall" => {
                opts.uninstall = true;
                i += 1;
            }
            "--json" => {
                opts.json_out = true;
                i += 1;
            }
            "--path" => {
                let val =
                    next_flag_value("install-cli", args, &mut i, "--path", "a destination path")?;
                opts.dest = Some(std::path::PathBuf::from(val));
            }
            "--source" => {
                let val =
                    next_flag_value("install-cli", args, &mut i, "--source", "a binary path")?;
                opts.source = Some(std::path::PathBuf::from(val));
            }
            other => {
                eprintln!("orbit install-cli: unknown option {other}");
                return Err(ExitCode::from(2));
            }
        }
    }
    Ok(Some(opts))
}

#[cfg(unix)]
fn run_install_cli(args: &[&str]) -> ExitCode {
    let opts = match parse_install_cli_args(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(code) => return code,
    };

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
            eprintln!("orbit install-cli: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
struct SetupMcpArgs {
    clients: Vec<setup::McpClient>,
    command: Option<String>,
    mode: mcp::McpMode,
    dry_run: bool,
    uninstall: bool,
    json_out: bool,
}

#[cfg(unix)]
fn parse_setup_mcp_args(args: &[&str]) -> Result<Option<SetupMcpArgs>, ExitCode> {
    let mut opts = SetupMcpArgs {
        clients: Vec::new(),
        command: None,
        mode: mcp::McpMode::Slim,
        dry_run: false,
        uninstall: false,
        json_out: false,
    };
    let mut i = 0;

    while i < args.len() {
        match args[i] {
            "--help" | "-h" => {
                println!(
                    "Usage: orbit setup-mcp [--client <name>] [--command <path>] [--slim | --micro | --full] [--dry-run] [--uninstall] [--json]"
                );
                return Ok(None);
            }
            "--slim" => {
                opts.mode = mcp::McpMode::Slim;
                i += 1;
            }
            "--micro" => {
                opts.mode = mcp::McpMode::Micro;
                i += 1;
            }
            "--full" => {
                opts.mode = mcp::McpMode::Full;
                i += 1;
            }
            "--dry-run" => {
                opts.dry_run = true;
                i += 1;
            }
            "--uninstall" => {
                opts.uninstall = true;
                i += 1;
            }
            "--json" => {
                opts.json_out = true;
                i += 1;
            }
            "--command" => {
                let val = next_flag_value("setup-mcp", args, &mut i, "--command", "a path")?;
                opts.command = Some(val.to_string());
            }
            "--client" => {
                let val = next_flag_value("setup-mcp", args, &mut i, "--client", "a client name")?;
                parse_client_list(
                    "setup-mcp",
                    val,
                    setup::McpClient::ALL,
                    setup::McpClient::parse,
                    &mut opts.clients,
                )?;
            }
            other => {
                eprintln!("orbit setup-mcp: unknown option {other}");
                return Err(ExitCode::from(2));
            }
        }
    }

    Ok(Some(opts))
}

#[cfg(unix)]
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

#[cfg(unix)]
fn run_setup_mcp(args: &[&str]) -> ExitCode {
    let opts = match parse_setup_mcp_args(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(code) => return code,
    };

    let Ok(home) = require_home("setup-mcp") else {
        return ExitCode::FAILURE;
    };

    let outcome = if opts.uninstall {
        setup::uninstall_clients(&home, &opts.clients, opts.dry_run)
    } else {
        let cmd = match opts.command {
            Some(c) => c,
            None => match setup::default_mcp_command() {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("orbit setup-mcp: {err}");
                    return ExitCode::FAILURE;
                }
            },
        };
        setup::setup_clients_with_mode(&home, &opts.clients, &cmd, opts.dry_run, opts.mode)
    };

    match outcome {
        Ok(items) => {
            print_setup_mcp_outcomes(&items, opts.json_out);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("orbit setup-mcp: {err}");
            ExitCode::FAILURE
        }
    }
}

const SKILL_USAGE: &str = "\
orbit skill - Print built-in SKILL.md or manage compiled local skills

Usage:
  orbit skill [--json]
  orbit skill save <name> (-e <code> | <file>) [--description <d>] [--domains <d1,d2>] [--json]
  orbit skill list [--json]
  orbit skill run <name> [--args <json>] [--session <id>] [--timeout-ms <ms>] [--json]
  orbit skill rm <name> [--json]";

fn run_skill_cli(args: &[&str]) -> ExitCode {
    match args.first().copied() {
        Some("save") => return run_skill_save_cli(&args[1..]),
        Some("list") => return run_skill_list_cli(&args[1..]),
        Some("run") => return run_skill_run_cli(&args[1..]),
        Some("rm") => return run_skill_rm_cli(&args[1..]),
        _ => {}
    }

    let mut json_out = false;
    for &arg in args {
        match arg {
            "--help" | "-h" => {
                println!("{SKILL_USAGE}");
                return ExitCode::SUCCESS;
            }
            "--json" => json_out = true,
            other => {
                eprintln!("orbit skill: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
    let md = skill::skill_markdown();
    if json_out {
        print_json_pretty(&serde_json::json!({
            "name": skill::SKILL_DIR_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "content": md,
        }));
    } else {
        print!("{md}");
    }
    ExitCode::SUCCESS
}

struct SkillSaveArgs {
    name: String,
    code: Option<String>,
    file: Option<String>,
    description: String,
    domains: Vec<String>,
    json_out: bool,
}

fn parse_skill_save_args(args: &[&str]) -> Result<Option<SkillSaveArgs>, ExitCode> {
    let mut name: Option<String> = None;
    let mut code: Option<String> = None;
    let mut file: Option<String> = None;
    let mut description = String::new();
    let mut domains: Vec<String> = Vec::new();
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--help" | "-h" => {
                println!("{SKILL_USAGE}");
                return Ok(None);
            }
            "-e" | "--eval" => {
                let flag = args[i];
                let val = next_flag_value("skill save", args, &mut i, flag, "JavaScript code")?;
                code = Some(val.to_string());
            }
            "--description" => {
                let val =
                    next_flag_value("skill save", args, &mut i, "--description", "a description")?;
                description = val.to_string();
            }
            "--domains" => {
                let val = next_flag_value(
                    "skill save",
                    args,
                    &mut i,
                    "--domains",
                    "comma-separated domains",
                )?;
                domains = val
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                eprintln!("orbit skill save: unknown option {other}");
                return Err(ExitCode::from(2));
            }
            pos => {
                if name.is_none() {
                    name = Some(pos.to_string());
                } else if file.is_none() {
                    file = Some(pos.to_string());
                } else {
                    eprintln!("orbit skill save: unexpected argument {pos}");
                    return Err(ExitCode::from(2));
                }
                i += 1;
            }
        }
    }
    let Some(name) = name else {
        eprintln!("orbit skill save: missing <name>");
        return Err(ExitCode::from(2));
    };
    if code.is_some() && file.is_some() {
        eprintln!("orbit skill save: pass either -e <code> or <file>, not both");
        return Err(ExitCode::from(2));
    }
    if code.is_none() && file.is_none() {
        eprintln!("orbit skill save: missing -e <code> or <file>");
        return Err(ExitCode::from(2));
    }
    Ok(Some(SkillSaveArgs {
        name,
        code,
        file,
        description,
        domains,
        json_out,
    }))
}

fn run_skill_save_cli(args: &[&str]) -> ExitCode {
    let opts = match parse_skill_save_args(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(code) => return code,
    };
    let source = if let Some(code) = opts.code {
        code
    } else if let Some(path) = opts.file {
        match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("orbit skill save: could not read {path:?}: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        unreachable!();
    };

    match skills_store::save_skill(&opts.name, &source, &opts.description, &opts.domains) {
        Ok(entry) => {
            if opts.json_out {
                print_json_pretty(&entry.to_json());
            } else {
                println!("Saved skill '{}'", entry.name);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("orbit skill save: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_skill_list_cli(args: &[&str]) -> ExitCode {
    let mut json_out = false;
    for &arg in args {
        match arg {
            "--help" | "-h" => {
                println!("{SKILL_USAGE}");
                return ExitCode::SUCCESS;
            }
            "--json" => json_out = true,
            other => {
                eprintln!("orbit skill list: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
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
            eprintln!("orbit skill list: {err}");
            ExitCode::FAILURE
        }
    }
}

struct SkillRunArgs {
    name: String,
    args_json: Value,
    session: Option<String>,
    timeout_ms: u64,
    json_out: bool,
}

fn parse_skill_run_args(args: &[&str]) -> Result<Option<SkillRunArgs>, ExitCode> {
    let mut name: Option<String> = None;
    let mut args_json = json!({});
    let mut session: Option<String> = None;
    let mut timeout_ms = DEFAULT_CLI_TIMEOUT_MS;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--help" | "-h" => {
                println!("{SKILL_USAGE}");
                return Ok(None);
            }
            "--args" => {
                let raw = next_flag_value("skill run", args, &mut i, "--args", "a JSON value")?;
                args_json = match serde_json::from_str(raw) {
                    Ok(v) => v,
                    Err(err) => {
                        eprintln!("orbit skill run: invalid --args JSON: {err}");
                        return Err(ExitCode::from(2));
                    }
                };
            }
            "--session" => {
                let val = next_flag_value("skill run", args, &mut i, "--session", "a session id")?;
                session = Some(val.to_string());
            }
            "--timeout-ms" => {
                let raw =
                    next_flag_value("skill run", args, &mut i, "--timeout-ms", "milliseconds")?;
                timeout_ms = match raw.parse::<u64>() {
                    Ok(v) => v,
                    Err(_) => {
                        eprintln!("orbit skill run: invalid --timeout-ms {raw:?}");
                        return Err(ExitCode::from(2));
                    }
                };
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                eprintln!("orbit skill run: unknown option {other}");
                return Err(ExitCode::from(2));
            }
            pos => {
                if name.is_none() {
                    name = Some(pos.to_string());
                    i += 1;
                } else {
                    eprintln!("orbit skill run: unexpected argument {pos}");
                    return Err(ExitCode::from(2));
                }
            }
        }
    }
    let Some(name) = name else {
        eprintln!("orbit skill run: missing <name>");
        return Err(ExitCode::from(2));
    };
    Ok(Some(SkillRunArgs {
        name,
        args_json,
        session,
        timeout_ms,
        json_out,
    }))
}

#[cfg(all(unix, feature = "script"))]
fn run_skill_run_cli(args: &[&str]) -> ExitCode {
    let opts = match parse_skill_run_args(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(code) => return code,
    };
    if let Err(err) = skills_store::load_skill(&opts.name) {
        eprintln!("orbit skill run: {err}");
        return ExitCode::FAILURE;
    }
    let code = format!(
        "return await orbit.skill({}, {});",
        serde_json::to_string(&opts.name).unwrap_or_default(),
        serde_json::to_string(&opts.args_json).unwrap_or_else(|_| "{}".to_string()),
    );
    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    let req = ScriptRequest {
        code,
        session: opts.session.clone(),
        reset: false,
        timeout_ms: opts.timeout_ms.clamp(100, MAX_TIMEOUT_MS),
        cancel: None,
    };
    let outcome = match opts.session {
        Some(id) => session_host::run_in_session(&socket, &id, req),
        None => Client::connect(&socket, "orbit skill run", env!("CARGO_PKG_VERSION"))
            .and_then(|client| SessionManager::new().run(Arc::new(client), req)),
    };
    match outcome {
        Ok(out) => {
            if opts.json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "value": out.value,
                        "logs": out.logs,
                        "duration_ms": out.duration_ms,
                    }))
                    .unwrap_or_default()
                );
            } else {
                for line in &out.logs {
                    println!("{line}");
                }
                if !(out.value.is_null() && !out.logs.is_empty()) {
                    match &out.value {
                        Value::String(s) => println!("{s}"),
                        other => println!(
                            "{}",
                            serde_json::to_string_pretty(other).unwrap_or_default()
                        ),
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("orbit skill run: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(unix, feature = "script")))]
fn run_skill_run_cli(args: &[&str]) -> ExitCode {
    if matches!(parse_skill_run_args(args), Ok(None)) {
        return ExitCode::SUCCESS;
    }
    eprintln!("orbit skill run: script support is not enabled in this build");
    ExitCode::FAILURE
}

fn run_skill_rm_cli(args: &[&str]) -> ExitCode {
    let mut name: Option<String> = None;
    let mut json_out = false;
    for &arg in args {
        match arg {
            "--help" | "-h" => {
                println!("{SKILL_USAGE}");
                return ExitCode::SUCCESS;
            }
            "--json" => json_out = true,
            other if other.starts_with('-') => {
                eprintln!("orbit skill rm: unknown option {other}");
                return ExitCode::from(2);
            }
            pos => {
                if name.is_none() {
                    name = Some(pos.to_string());
                } else {
                    eprintln!("orbit skill rm: unexpected argument {pos}");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some(name) = name else {
        eprintln!("orbit skill rm: missing <name>");
        return ExitCode::from(2);
    };
    match skills_store::remove_skill(&name) {
        Ok(removed) => {
            if json_out {
                print_json_pretty(&json!({ "name": name, "removed": removed }));
            } else if removed {
                println!("Removed skill '{name}'");
            } else {
                eprintln!("orbit skill rm: skill '{name}' not found");
            }
            if removed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("orbit skill rm: {err}");
            ExitCode::FAILURE
        }
    }
}

const RECORD_USAGE: &str = "\
orbit record - Record GUI browser interactions into a local QuickJS skill

Usage:
  orbit record <name> [--url <url>] [--description <desc>] [--tab <id>] [--duration-ms <ms>] [--json]

Options:
  --url <url>                Open this URL before recording
  --description <desc>       Skill description stored in metadata
  --tab <id>                 Attach to an existing tab id (e.g. w1-t1 or t1)
  --duration-ms <ms>         Record for a fixed duration instead of waiting for Enter
  --json                     Print JSON summary after saving";

struct RecordArgs {
    name: String,
    url: Option<String>,
    description: String,
    tab: Option<String>,
    duration_ms: Option<u64>,
    json_out: bool,
}

fn parse_record_args(args: &[&str]) -> Result<Option<RecordArgs>, ExitCode> {
    let mut name: Option<String> = None;
    let mut url: Option<String> = None;
    let mut description = String::new();
    let mut tab: Option<String> = None;
    let mut duration_ms: Option<u64> = None;
    let mut json_out = false;
    let mut i = 0;

    while i < args.len() {
        match args[i] {
            "--help" | "-h" => {
                println!("{RECORD_USAGE}");
                return Ok(None);
            }
            "--url" => {
                let val = next_flag_value("record", args, &mut i, "--url", "a URL")?;
                url = Some(val.to_string());
            }
            "--description" => {
                let val =
                    next_flag_value("record", args, &mut i, "--description", "a description")?;
                description = val.to_string();
            }
            "--tab" => {
                let val = next_flag_value("record", args, &mut i, "--tab", "a tab id")?;
                tab = Some(val.to_string());
            }
            "--duration-ms" => {
                let raw = next_flag_value("record", args, &mut i, "--duration-ms", "milliseconds")?;
                let parsed = raw.parse::<u64>().map_err(|_| {
                    eprintln!("orbit record: invalid --duration-ms {raw:?}");
                    ExitCode::from(2)
                })?;
                duration_ms = Some(parsed);
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                eprintln!("orbit record: unknown option {other}");
                return Err(ExitCode::from(2));
            }
            pos => {
                if name.is_none() {
                    name = Some(pos.to_string());
                    i += 1;
                } else {
                    eprintln!("orbit record: unexpected argument {pos}");
                    return Err(ExitCode::from(2));
                }
            }
        }
    }

    let Some(name) = name else {
        eprintln!("orbit record: missing <name>\n\n{RECORD_USAGE}");
        return Err(ExitCode::from(2));
    };
    if let Err(err) = skills_store::validate_skill_name(&name) {
        eprintln!("orbit record: {err}");
        return Err(ExitCode::from(2));
    }
    Ok(Some(RecordArgs {
        name,
        url,
        description,
        tab,
        duration_ms,
        json_out,
    }))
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
            .find(|t| t.get("active").and_then(Value::as_bool) == Some(true))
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

#[cfg(unix)]
fn run_record_cli(args: &[&str]) -> ExitCode {
    let opts = match parse_record_args(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(code) => return code,
    };

    let socket = match socket() {
        Ok(socket) => socket,
        Err(code) => return code,
    };
    let client = match Client::connect(&socket, "orbit record", env!("CARGO_PKG_VERSION")) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("orbit record: could not connect to Orbit: {}", err.message);
            return ExitCode::FAILURE;
        }
    };

    let timeout = Some(std::time::Duration::from_millis(DEFAULT_CLI_TIMEOUT_MS));
    let mut initial_url = opts.url.clone();

    let tab_id = if let Some(ref tab) = opts.tab {
        tab.clone()
    } else if let Some(ref url) = opts.url {
        let open_res = match client.call("open", json!({ "url": url }), timeout) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("orbit record: failed to open {url}: {}", err.message);
                return ExitCode::FAILURE;
            }
        };
        match extract_tab_id_from_value(&open_res) {
            Some(id) => id,
            None => {
                eprintln!("orbit record: open did not return a tab id");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let tabs_res = match client.call("tabs", json!({}), timeout) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("orbit record: failed to list tabs: {}", err.message);
                return ExitCode::FAILURE;
            }
        };
        let (id_opt, active_url) = extract_active_tab_and_url(&tabs_res);
        if initial_url.is_none() {
            initial_url = active_url;
        }
        match id_opt {
            Some(id) => id,
            None => {
                eprintln!("orbit record: no open tab found (pass --url <url> or --tab <id>)");
                return ExitCode::FAILURE;
            }
        }
    };

    if let Err(err) = client.call(
        "eval",
        json!({ "tab": tab_id, "expression": record::RECORDER_INJECT_JS }),
        timeout,
    ) {
        eprintln!(
            "orbit record: failed to inject recorder into tab {tab_id}: {}",
            err.message
        );
        return ExitCode::FAILURE;
    }

    if !opts.json_out {
        eprintln!(
            "Recording on tab {tab_id}. Interact in Orbit, then press Enter to stop and save '{}'...",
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
            eprintln!(
                "orbit record: failed to collect recorded steps: {}",
                err.message
            );
            return ExitCode::FAILURE;
        }
    };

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
            eprintln!("orbit record: failed to save skill: {err}");
            return ExitCode::FAILURE;
        }
    };
    let saved_path = skills_store::skills_dir()
        .map(|d| d.join(format!("{}.js", entry.name)).display().to_string())
        .unwrap_or_else(|_| format!("~/.orbit/skills/{}.js", entry.name));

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

struct InstallSkillArgs {
    dir: Option<std::path::PathBuf>,
    clients: Vec<skill::SkillClient>,
    uninstall: bool,
    json_out: bool,
}

fn parse_install_skill_args(args: &[&str]) -> Result<Option<InstallSkillArgs>, ExitCode> {
    let mut opts = InstallSkillArgs {
        dir: None,
        clients: Vec::new(),
        uninstall: false,
        json_out: false,
    };
    let mut i = 0;

    while i < args.len() {
        match args[i] {
            "--help" | "-h" => {
                println!(
                    "Usage: orbit install-skill [--dir <path>] [--client <claude|agents|codex|gemini|antigravity|all>] [--uninstall] [--json]"
                );
                return Ok(None);
            }
            "--uninstall" => {
                opts.uninstall = true;
                i += 1;
            }
            "--json" => {
                opts.json_out = true;
                i += 1;
            }
            "--dir" => {
                let val =
                    next_flag_value("install-skill", args, &mut i, "--dir", "a directory path")?;
                opts.dir = Some(std::path::PathBuf::from(val));
            }
            "--client" => {
                let val =
                    next_flag_value("install-skill", args, &mut i, "--client", "a client name")?;
                parse_client_list(
                    "install-skill",
                    val,
                    skill::SkillClient::ALL,
                    skill::SkillClient::parse,
                    &mut opts.clients,
                )?;
            }
            other => {
                eprintln!("orbit install-skill: unknown option {other}");
                return Err(ExitCode::from(2));
            }
        }
    }

    Ok(Some(opts))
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

fn run_install_skill_cli(args: &[&str]) -> ExitCode {
    let opts = match parse_install_skill_args(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(code) => return code,
    };

    let Ok(home) = require_home("install-skill") else {
        return ExitCode::FAILURE;
    };

    let outcome = if opts.uninstall {
        skill::uninstall_skill(&home, opts.dir.as_deref(), &opts.clients)
    } else {
        skill::install_skill(&home, opts.dir.as_deref(), &opts.clients)
    };

    match outcome {
        Ok(items) => {
            print_install_skill_outcomes(&items, opts.json_out);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("orbit install-skill: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn run_doctor_cli(args: &[&str]) -> ExitCode {
    let mut json_out = false;
    for &arg in args {
        match arg {
            "--help" | "-h" => {
                println!("Usage: orbit doctor [--json]");
                return ExitCode::SUCCESS;
            }
            "--json" => json_out = true,
            other => {
                eprintln!("orbit doctor: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
    let report = doctor::collect_report();
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report.to_json()).unwrap_or_default()
        );
    } else {
        println!("{}", report.format_doctor());
    }
    if report.has_failures() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(unix)]
fn run_status_cli(args: &[&str]) -> ExitCode {
    let mut json_out = false;
    for &arg in args {
        match arg {
            "--help" | "-h" => {
                println!("Usage: orbit status [--json]");
                return ExitCode::SUCCESS;
            }
            "--json" => json_out = true,
            other => {
                eprintln!("orbit status: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
    let report = doctor::collect_report();
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report.to_json()).unwrap_or_default()
        );
    } else {
        println!("{}", report.format_status());
    }
    ExitCode::SUCCESS
}

enum AuditCommand {
    Help,
    Query(audit::AuditQuery),
}

fn parse_audit_args(args: &[&str]) -> Result<AuditCommand, String> {
    let mut query = audit::AuditQuery::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--help" | "-h" => return Ok(AuditCommand::Help),
            "--json" => {
                query.json = true;
                i += 1;
            }
            "--tail" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--tail requires a non-negative integer".to_string())?;
                query.tail = raw.parse::<usize>().map_err(|_| {
                    format!("invalid --tail {raw:?}; expected a non-negative integer")
                })?;
                i += 2;
            }
            "--since" => {
                let raw = args.get(i + 1).ok_or_else(|| {
                    "--since requires a duration, UTC RFC3339 timestamp, or epoch ms".to_string()
                })?;
                query.since_ms = Some(audit::parse_since(raw, audit::now_epoch_ms())?);
                i += 2;
            }
            "--tool" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--tool requires a tool name".to_string())?;
                if raw.is_empty() {
                    return Err("--tool cannot be empty".to_string());
                }
                query.tool = Some((*raw).to_string());
                i += 2;
            }
            "--path" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--path requires a file path".to_string())?;
                if raw.is_empty() {
                    return Err("--path cannot be empty".to_string());
                }
                query.path = Some(std::path::PathBuf::from(raw));
                i += 2;
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(AuditCommand::Query(query))
}

fn run_audit_cli(args: &[&str]) -> ExitCode {
    let query = match parse_audit_args(args) {
        Ok(AuditCommand::Help) => {
            println!("{AUDIT_USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(AuditCommand::Query(query)) => query,
        Err(message) => {
            eprintln!("orbit audit: {message}\n\n{AUDIT_USAGE}");
            return ExitCode::from(2);
        }
    };

    let path = match query.path.clone().or_else(protocol::audit_log_path) {
        Some(path) => path,
        None => {
            eprintln!("orbit audit: HOME isn't set and --path was not provided");
            return ExitCode::FAILURE;
        }
    };

    match audit::read_entries(&path, &query) {
        Ok(report) => {
            if query.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report.to_json()).unwrap_or_default()
                );
            } else {
                println!("{}", report.format_text());
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("orbit audit: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn call(tool: &str, json: &str) -> ExitCode {
    let Some(found) = tools::find(tool) else {
        eprintln!("orbit: there is no tool called {tool:?}; `orbit tools` lists them");
        return ExitCode::from(2);
    };
    let arguments: serde_json::Value = match serde_json::from_str(json) {
        Ok(arguments @ serde_json::Value::Object(_)) => arguments,
        _ => {
            eprintln!("orbit: the arguments must be a JSON object, such as '{{\"url\": \"https://example.com\"}}'");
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
        Client::connect(&socket, "orbit call", env!("CARGO_PKG_VERSION"))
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
            eprintln!("orbit: {} ({})", error.message, error.code);
            ExitCode::FAILURE
        }
    }
}

#[cfg(all(unix, feature = "script"))]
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
                "orbit call",
                env!("CARGO_PKG_VERSION"),
            )?);
            SessionManager::new().run(client, req)?
        }
    };
    Ok(out.to_tool_value())
}

#[cfg(all(unix, not(feature = "script")))]
fn call_script_local(
    _socket: &std::path::Path,
    _arguments: &Value,
) -> Result<Value, protocol::Error> {
    Err(protocol::Error::new(
        protocol::code::NOT_YET,
        "script support is not enabled in this build",
    ))
}

#[cfg(unix)]
fn list() -> ExitCode {
    for tool in tools::TOOLS {
        println!("{:<13} {}", tool.name, tool.description);
    }
    ExitCode::SUCCESS
}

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
                "--reset",
                "--timeout-ms",
                "5000",
                "--json"
            ]),
            Ok(RunCommand::Exec {
                source: RunSource::Eval("1 + 2".into()),
                session: Some("work".into()),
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
                reset: false,
                timeout_ms: DEFAULT_CLI_TIMEOUT_MS,
                json: false,
            })
        );
        assert_eq!(parse_run_args(&["--help"]), Ok(RunCommand::Help));
        assert!(parse_run_args(&["-e", "1", "file.js"]).is_err());
        assert!(parse_run_args(&["--timeout-ms", "nope"]).is_err());
        assert!(parse_run_args(&["--session"]).is_err());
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
}
