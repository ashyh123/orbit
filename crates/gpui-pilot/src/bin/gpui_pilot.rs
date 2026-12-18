//! Native CLI and stdio MCP server for `gpui-pilot`.

#[cfg(unix)]
mod unix_cli {
    use gpui_pilot::client::{LazySession, Session, SocketClient};
    use gpui_pilot::mcp;
    use serde_json::{json, Value};
    use std::io::{self, BufRead, Write};
    use std::path::PathBuf;
    use std::process::ExitCode;

    struct Config {
        follow: bool,
        window: Option<u64>,
        socket: Option<PathBuf>,
        method: String,
        out_dir: PathBuf,
        mcp_mode: bool,
        batch: bool,
        help: bool,
    }

    fn print_help() {
        println!(
            "Usage: gpui-pilot --socket <path> [--method <name>] [--out <dir>] [--mcp | --batch] [--help]\n\
             \n\
             --follow [--window <id>]   Stream JSONL to stdout and a new timeline in --out\n\
             Options:\n\
             \t--socket <path>   Unix socket exposed by the target GPUI app\n\
             \t--method <name>   JSON-RPC method name (default: dev_verify_ui)\n\
             \t--out <dir>       Output directory for report.md, steps.json, and PNGs\n\
             \t--mcp             Run as a stdio MCP JSON-RPC 2.0 server\n\
             \t--batch           Stop on the first failure. Require a successful assertion.\n\
             \t--help            Show this help message"
        );
    }

    fn parse_args() -> Result<Config, String> {
        let mut cfg = Config {
            follow: false,
            window: None,
            socket: None,
            method: "dev_verify_ui".to_owned(),
            out_dir: PathBuf::from("target/gpui-pilot"),
            mcp_mode: false,
            batch: false,
            help: false,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--help" | "-h" => cfg.help = true,
                "--mcp" => cfg.mcp_mode = true,
                "--follow" => cfg.follow = true,
                "--batch" => cfg.batch = true,
                "--window" => {
                    cfg.window = Some(
                        args.next()
                            .ok_or("missing window ID")?
                            .parse()
                            .map_err(|_| "invalid window ID")?,
                    )
                }
                "--socket" => {
                    let val = args.next().ok_or("missing value for --socket")?;
                    cfg.socket = Some(PathBuf::from(val));
                }
                "--method" => {
                    cfg.method = args.next().ok_or("missing value for --method")?;
                }
                "--out" => {
                    let val = args.next().ok_or("missing value for --out")?;
                    cfg.out_dir = PathBuf::from(val);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        if cfg.follow && (cfg.mcp_mode || cfg.batch) || cfg.window.is_some() && !cfg.follow {
            return Err("Use --follow [--window <id>] without --mcp or --batch".into());
        }
        if cfg.batch && cfg.mcp_mode {
            return Err("--mcp and --batch are mutually exclusive".into());
        }
        Ok(cfg)
    }

    fn emit(value: &Value) {
        if let Ok(line) = serde_json::to_string(value) {
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    }

    fn run_mcp(mut lazy: LazySession) -> ExitCode {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                emit(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": "Parse error" }
                }));
                continue;
            };
            if let Some(reply) = mcp::handle_message_lazy(msg, &mut lazy) {
                emit(&reply);
            }
        }
        ExitCode::SUCCESS
    }

    fn run_shell(mut session: Session, batch: bool) -> ExitCode {
        let mut verified = false;
        let mut failed = false;
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                failed = true;
                break;
            };
            if line.trim().is_empty() {
                continue;
            }
            let command: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    emit(&json!({ "ok": false, "error": e.to_string() }));
                    if batch {
                        failed = true;
                        break;
                    }
                    continue;
                }
            };
            if command == json!({ "op": "quit" }) {
                break;
            }
            let result = session.request(command);
            emit(&result);
            if batch {
                if result["ok"] != true {
                    failed = true;
                    break;
                }
                if result.get("dispatched").is_some() {
                    verified = false;
                }
                verified |= result.get("verified").is_some() || result.get("waited").is_some();
            }
        }
        let report = session.report_path();
        if batch && !failed && !verified {
            emit(&json!({"ok":false,"error":"Batch requires an assertion after the last input"}));
            failed = true;
        }
        emit(&json!({ "report": report.display().to_string() }));
        if failed {
            return ExitCode::FAILURE;
        }
        ExitCode::SUCCESS
    }

    pub(super) fn main() -> ExitCode {
        let cfg = match parse_args() {
            Ok(c) => c,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(2);
            }
        };
        if cfg.help {
            print_help();
            return ExitCode::SUCCESS;
        }
        let Some(socket) = cfg.socket else {
            eprintln!("error: --socket <path> is required (try --help)");
            return ExitCode::from(2);
        };
        if cfg.follow {
            return match gpui_pilot::client::follow::follow(
                &socket,
                cfg.method,
                cfg.window,
                &cfg.out_dir,
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("Pilot timeline: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        if cfg.mcp_mode {
            let lazy = LazySession::new(socket, cfg.method, cfg.out_dir);
            return run_mcp(lazy);
        }
        let mut client = match SocketClient::connect(&socket, cfg.method) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(2);
            }
        };
        if let Err(e) = client.hello() {
            eprintln!("error: hello failed: {e}");
            return ExitCode::from(2);
        }
        let session = match Session::new(client, cfg.out_dir) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(2);
            }
        };
        run_shell(session, cfg.batch)
    }
}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix_cli::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("error: gpui-pilot CLI requires Unix domain sockets (macOS/Linux)");
    std::process::ExitCode::from(2)
}
