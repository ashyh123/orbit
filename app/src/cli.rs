//! Local CLI control socket (`cli.sock`) for `orbit import`.
//!
//! Kept completely separate from `agent.sock` (MCP):
//! - Runs unconditionally while Orbit is open (does not require turning on
//!   Settings › Experimental › Let agents use Orbit).
//! - Same-UID peer credential checked by `orbit_agent::socket::Listener`.
//! - Import, status and gated local development checks only. No MCP clients.

mod ui_review;

use std::{collections::HashMap, path::PathBuf};

use futures::{channel::mpsc, StreamExt};
use gpui::{App, Global};
use orbit_agent::protocol::{self, code, Error, Reply, Request, PROTOCOL};
use serde_json::{json, Value};

use crate::{
    agent::server::{self, Inbound, Replies, Serving},
    browser::{normal_browser_window, shared::SharedSpaces, BrowserWindow},
    browser_import::{self, Choice, ImportPlacement, Source},
};

fn dev_verify_enabled() -> bool {
    crate::dev::var_os("ORBIT_DEV_VERIFY").is_some()
}

pub(crate) fn background_ui_review() -> bool {
    dev_verify_enabled()
        && ui_review::available()
        && crate::dev::var("ORBIT_DEV_UI_VISIBLE").as_deref() != Ok("1")
}

struct CliServer {
    _serving: Option<Serving>,
    connections: HashMap<u64, Replies>,
}

impl Global for CliServer {}

fn socket_path() -> Option<PathBuf> {
    socket_path_from(
        crate::dev::var_os(protocol::CLI_SOCKET_OVERRIDE),
        crate::prefs::profile_dir(),
    )
}

fn socket_path_from(
    override_path: Option<std::ffi::OsString>,
    profile_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(path) = override_path.filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    Some(protocol::cli_socket_for_profile(&profile_dir?))
}

/// Starts listening on `cli.sock` for local `orbit import` commands.
pub fn init(cx: &mut App) {
    let (inbound, mut received) = mpsc::unbounded();
    let serving = socket_path().and_then(|path| match server::serve(&path, inbound) {
        Ok(serving) => {
            log::info!("cli socket: listening on {}", path.display());
            Some(serving)
        }
        Err(error) => {
            log::warn!(
                "cli socket: could not listen on {}: {error}",
                path.display()
            );
            None
        }
    });
    cx.set_global(CliServer {
        _serving: serving,
        connections: HashMap::new(),
    });
    cx.spawn(async move |cx| {
        while let Some(message) = received.next().await {
            cx.update(|cx| receive(message, cx));
        }
    })
    .detach();
}

fn send_reply(replies: &Replies, reply: Reply) {
    replies.send(reply.to_line()).ok();
}

fn receive(message: Inbound, cx: &mut App) {
    match message {
        Inbound::Opened {
            connection,
            replies,
            ..
        } => {
            if cx.has_global::<CliServer>() {
                cx.global_mut::<CliServer>()
                    .connections
                    .insert(connection, replies);
            }
        }
        Inbound::Closed { connection } => {
            gpui_pilot::timeline::disconnect(connection, cx);
            if cx.has_global::<CliServer>() {
                cx.global_mut::<CliServer>().connections.remove(&connection);
            }
        }
        Inbound::Request {
            connection,
            request,
        } => {
            let Some(replies) = cx
                .try_global::<CliServer>()
                .and_then(|s| s.connections.get(&connection).cloned())
            else {
                return;
            };
            handle_request(connection, request, replies, cx);
        }
    }
}

fn immediate_reply(request: &Request) -> Option<Reply> {
    immediate_reply_with_verify(request, dev_verify_enabled())
}

fn immediate_reply_with_verify(request: &Request, verify_enabled: bool) -> Option<Reply> {
    match request.method.as_str() {
        "hello" => {
            let version = request.params["protocol"].as_u64();
            if version != Some(PROTOCOL) {
                Some(Reply::error(
                    request.id,
                    Error::new(code::BAD_REQUEST, format!("Expected protocol {PROTOCOL}.")),
                ))
            } else {
                Some(Reply::ok(
                    request.id,
                    json!({
                        "protocol": PROTOCOL,
                        "orbit": env!("CARGO_PKG_VERSION"),
                        "channel": "cli",
                    }),
                ))
            }
        }
        "import_list" | "import_run" | "status" => None,
        "dev_verify_ui" if verify_enabled && ui_review::available() => None,
        "dev_verify_state"
        | "dev_verify_open_in_normal"
        | "dev_verify_toggle_overview"
        | "dev_verify_toggle_hub"
        | "dev_verify_resume_handoff"
        | "dev_verify_memory_pressure"
            if verify_enabled =>
        {
            None
        }
        other => Some(Reply::error(
            request.id,
            Error::new(
                code::UNKNOWN_METHOD,
                format!("Unknown CLI method {other:?}."),
            ),
        )),
    }
}

fn handle_request(connection: u64, request: Request, replies: Replies, cx: &mut App) {
    if let Some(reply) = immediate_reply(&request) {
        send_reply(&replies, reply);
        return;
    }
    match request.method.as_str() {
        "import_list" => handle_import_list(request, replies, cx),
        "import_run" => handle_import_run(request, replies, cx),
        "status" => send_reply(&replies, handle_status(&request, cx)),
        "dev_verify_ui" if dev_verify_enabled() && ui_review::available() => {
            ui_review::handle(connection, request, replies, cx)
        }
        "dev_verify_state" if dev_verify_enabled() => {
            send_reply(&replies, handle_dev_verify_state(&request, cx))
        }
        "dev_verify_open_in_normal" if dev_verify_enabled() => {
            send_reply(&replies, handle_dev_verify_open_in_normal(&request, cx))
        }
        "dev_verify_toggle_overview" if dev_verify_enabled() => {
            send_reply(&replies, handle_dev_verify_toggle_overview(&request, cx))
        }
        "dev_verify_toggle_hub" if dev_verify_enabled() => {
            send_reply(&replies, handle_dev_verify_toggle_hub(&request, cx))
        }
        "dev_verify_resume_handoff" if dev_verify_enabled() => {
            send_reply(&replies, handle_dev_verify_resume_handoff(&request, cx))
        }
        "dev_verify_memory_pressure" if dev_verify_enabled() => {
            send_reply(&replies, handle_dev_verify_memory_pressure(&request, cx))
        }
        _ => {}
    }
}

fn handle_status(request: &Request, cx: &App) -> Reply {
    let settings = crate::settings::current();
    let windows = cx.windows();
    let mut active_agents = 0usize;
    let mut active_tasks = 0usize;
    for window in &windows {
        if let Some(browser) = window.downcast::<BrowserWindow>() {
            if let Ok(this) = browser.read(cx) {
                for (_, _, ownership, _, created_for_task) in this.all_spaces_info() {
                    if ownership.as_str() != "user" {
                        active_agents += 1;
                        if created_for_task {
                            active_tasks += 1;
                        }
                    }
                }
            }
        }
    }
    Reply::ok(
        request.id,
        status_payload(
            &settings,
            crate::agent::socket_path(),
            socket_path(),
            windows.len(),
            active_agents,
            active_tasks,
        ),
    )
}

fn status_payload(
    settings: &crate::settings::Settings,
    agent_socket: Option<PathBuf>,
    cli_socket: Option<PathBuf>,
    windows: usize,
    active_agents: usize,
    active_tasks: usize,
) -> Value {
    json!({
        "orbit": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL,
        "agents_enabled": settings.agents,
        "agents_quiet": settings.agents_quiet,
        "agent_security_mode": settings.agent_security_mode.as_str(),
        "agent_socket": agent_socket.map(|p| p.display().to_string()),
        "cli_socket": cli_socket.map(|p| p.display().to_string()),
        "windows": windows,
        "active_agents": active_agents,
        "active_tasks": active_tasks,
    })
}

fn optional_bool(request: &Request, key: &str) -> Result<Option<bool>, Reply> {
    match request.params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(val)) => Ok(Some(*val)),
        Some(_) => Err(Reply::error(
            request.id,
            Error::new(
                code::BAD_REQUEST,
                format!("`{key}` must be a boolean if provided."),
            ),
        )),
    }
}

fn with_normal_window<R>(
    id: u64,
    cx: &mut App,
    f: impl FnOnce(&mut BrowserWindow, &mut gpui::Window, &mut gpui::Context<BrowserWindow>) -> R,
) -> Result<R, Reply> {
    let Some(handle) = normal_browser_window(cx) else {
        return Err(Reply::error(
            id,
            Error::new(code::FAILED, "No open Orbit browser window found."),
        ));
    };
    handle
        .update(cx, f)
        .map_err(|_| Reply::error(id, Error::new(code::FAILED, "The Orbit window closed.")))
}

fn handle_dev_verify_state(request: &Request, cx: &App) -> Reply {
    let normal_windows: Vec<Value> = crate::browser::browser_windows_front_first(cx)
        .filter_map(|window| {
            window
                .read(cx)
                .ok()
                .filter(|this| this.is_normal_window())
                .map(|this| this.verify_window_snapshot(cx))
        })
        .collect();
    let agent_windows = crate::agent::agent_windows_verify_snapshot(cx);
    Reply::ok(
        request.id,
        json!({
            "pid": std::process::id(),
            "app_active": cx.active_window().is_some(),
            "normal_windows": normal_windows,
            "agent_windows": agent_windows,
        }),
    )
}

fn handle_dev_verify_open_in_normal(request: &Request, cx: &mut App) -> Reply {
    let url = request.params["url"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default();
    if url.is_empty() {
        return Reply::error(
            request.id,
            Error::new(code::BAD_REQUEST, "`url` must be a non-empty string."),
        );
    }
    match with_normal_window(request.id, cx, |this, window, cx| {
        this.dev_verify_open_tab(url.to_string(), window, cx)
    }) {
        Ok(()) => Reply::ok(request.id, json!({ "ok": true })),
        Err(reply) => reply,
    }
}

fn handle_dev_verify_toggle_overview(request: &Request, cx: &mut App) -> Reply {
    let open = match optional_bool(request, "open") {
        Ok(open) => open,
        Err(reply) => return reply,
    };
    match with_normal_window(request.id, cx, |this, window, cx| {
        this.dev_verify_toggle_overview(open, window, cx)
    }) {
        Ok((spaces_overview, overview_opening)) => Reply::ok(
            request.id,
            json!({
                "spaces_overview": spaces_overview,
                "overview_opening": overview_opening,
            }),
        ),
        Err(reply) => reply,
    }
}

fn handle_dev_verify_toggle_hub(request: &Request, cx: &mut App) -> Reply {
    let open = match optional_bool(request, "open") {
        Ok(open) => open,
        Err(reply) => return reply,
    };
    match with_normal_window(request.id, cx, |this, window, cx| {
        this.dev_verify_toggle_hub(open, window, cx)
    }) {
        Ok(hub_open) => Reply::ok(request.id, json!({ "hub_open": hub_open })),
        Err(reply) => reply,
    }
}

/// Delivers a memory-pressure level to every browser window as macOS would,
/// since raising real pressure needs root.
fn handle_dev_verify_memory_pressure(request: &Request, cx: &mut App) -> Reply {
    use crate::memory_pressure::Level;
    let level = match request.params["level"].as_str() {
        Some("warning") => Level::Warning,
        Some("critical") => Level::Critical,
        _ => {
            return Reply::error(
                request.id,
                Error::new(
                    code::BAD_REQUEST,
                    "`level` must be \"warning\" or \"critical\".",
                ),
            );
        }
    };
    let mut windows = 0usize;
    for window in cx.windows() {
        if let Some(handle) = window.downcast::<BrowserWindow>() {
            if handle
                .update(cx, |this, _, cx| this.on_memory_pressure(level, cx))
                .is_ok()
            {
                windows += 1;
            }
        }
    }
    Reply::ok(request.id, json!({ "windows": windows }))
}

fn handle_dev_verify_resume_handoff(request: &Request, cx: &mut App) -> Reply {
    let space_id = match request.params.get("space_id") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        Some(_) => {
            return Reply::error(
                request.id,
                Error::new(
                    code::BAD_REQUEST,
                    "`space_id` must be an integer or numeric string.",
                ),
            );
        }
    };
    for window in cx.windows() {
        if let Some(handle) = window.downcast::<BrowserWindow>() {
            if let Ok(Some(resumed_sid)) = handle.update(cx, |this, _, cx| {
                this.dev_verify_resume_handoff(space_id, cx)
            }) {
                return Reply::ok(
                    request.id,
                    json!({
                        "resumed": true,
                        "space_id": resumed_sid,
                    }),
                );
            }
        }
    }
    Reply::ok(
        request.id,
        json!({
            "resumed": false,
            "space_id": Value::Null,
        }),
    )
}

fn handle_import_list(request: Request, replies: Replies, cx: &mut App) {
    let data_path = request.params["dataPath"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let spaces: Vec<Value> = SharedSpaces::names(cx)
        .into_iter()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect();
    cx.spawn(async move |cx| {
        let sources = cx
            .background_executor()
            .spawn(async move {
                let mut list = browser_import::scan();
                if let Some(dir) = data_path {
                    list.extend(browser_import::scan_custom_chromium(&dir, None));
                }
                list
            })
            .await;
        let rows: Vec<Value> = sources.iter().map(Source::to_json).collect();
        send_reply(
            &replies,
            Reply::ok(
                request.id,
                json!({
                    "sources": rows,
                    "spaces": spaces,
                }),
            ),
        );
    })
    .detach();
}

/// Resolves CLI `--browser` / `--profile` / `--data-path` blocks into concrete
/// `Source::id` values and custom directories.
fn resolve_cli_choice(params: &Value, scanned: &[Source]) -> Result<Choice, Error> {
    let cookies = params["cookies"].as_bool().unwrap_or(true);
    let bookmarks = params["bookmarks"].as_bool().unwrap_or(true);
    let history = params["history"].as_bool().unwrap_or(true);
    let extensions = params["extensions"].as_bool().unwrap_or(true);
    let placement = ImportPlacement::parse(params["placement"].as_str());

    let mut source_ids: Vec<String> = params["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let mut custom_dirs: Vec<(PathBuf, Option<String>)> = Vec::new();

    if let Some(blocks) = params["blocks"].as_array() {
        for block in blocks {
            let browser_key = block["browser"].as_str().unwrap_or_default().trim();
            let wanted_profiles: Vec<String> = block["profiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            let data_path = block["dataPath"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);

            let candidates: Vec<Source> = if let Some(dir) = data_path {
                let known = browser_import::BROWSERS
                    .iter()
                    .find(|b| b.key.eq_ignore_ascii_case(browser_key))
                    .copied();
                if !custom_dirs.iter().any(|(existing, _)| *existing == dir) {
                    custom_dirs.push((dir.clone(), known.map(|b| b.key.to_string())));
                }
                browser_import::scan_custom_chromium(&dir, known)
            } else {
                scanned
                    .iter()
                    .filter(|s| !s.is_guided() && s.browser.key.eq_ignore_ascii_case(browser_key))
                    .cloned()
                    .collect()
            };

            if candidates.is_empty() {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "No importable profiles found for browser {browser_key:?}. Run `sedna import list` to see available browsers."
                    ),
                ));
            }

            if wanted_profiles.is_empty() {
                for src in candidates {
                    if !source_ids.contains(&src.id) {
                        source_ids.push(src.id);
                    }
                }
            } else {
                for wanted in &wanted_profiles {
                    let matched = candidates.iter().find(|src| {
                        let dir_name = src.id.rsplit_once(':').map_or(src.id.as_str(), |(_, d)| d);
                        dir_name.eq_ignore_ascii_case(wanted)
                            || src.profile.eq_ignore_ascii_case(wanted)
                    });
                    match matched {
                        Some(src) => {
                            if !source_ids.contains(&src.id) {
                                source_ids.push(src.id.clone());
                            }
                        }
                        None => {
                            return Err(Error::new(
                                code::BAD_REQUEST,
                                format!(
                                    "Profile {wanted:?} not found for browser {browser_key:?}. Run `sedna import list` to see available profiles."
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }

    if source_ids.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "No browser profiles selected to import. Run `sedna import list` to see available browsers.",
        ));
    }

    Ok(Choice {
        sources: source_ids,
        bookmarks,
        history,
        cookies,
        extensions,
        placement,
        custom_dirs,
    })
}

fn handle_import_run(request: Request, replies: Replies, cx: &mut App) {
    let params = request.params.clone();
    cx.spawn(async move |cx| {
        // Both `browser_import::scan` and `resolve_cli_choice` (which scans
        // custom `--data-path` directories) perform blocking filesystem I/O,
        // so run them together on the background executor off the GPUI thread.
        let choice = cx
            .background_executor()
            .spawn(async move {
                let scanned = browser_import::scan();
                resolve_cli_choice(&params, &scanned)
            })
            .await;
        let choice = match choice {
            Ok(choice) => choice,
            Err(error) => {
                send_reply(&replies, Reply::error(request.id, error));
                return;
            }
        };

        let task = cx.update(|cx| {
            let Some(handle) = normal_browser_window(cx) else {
                return Err(Error::new(
                    code::FAILED,
                    "No open Orbit browser window found.",
                ));
            };
            handle
                .update(cx, |this, _, cx| this.run_import(choice, None, cx))
                .map_err(|_| Error::new(code::FAILED, "The Orbit window closed."))
        });

        let task = match task {
            Ok(task) => task,
            Err(error) => {
                send_reply(&replies, Reply::error(request.id, error));
                return;
            }
        };

        match task.await {
            Ok(done) => send_reply(&replies, Reply::ok(request.id, done)),
            Err(message) => send_reply(
                &replies,
                Reply::error(request.id, Error::new(code::FAILED, message)),
            ),
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_import::{Browser, SAFARI};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn chrome_browser() -> Browser {
        *browser_import::BROWSERS
            .iter()
            .find(|b| b.key == "chrome")
            .expect("chrome browser entry")
    }

    fn make_source(browser: Browser, dir_name: &str, profile: &str) -> Source {
        Source {
            id: format!("{}:{dir_name}", browser.key),
            browser,
            profile: profile.to_string(),
            dir: PathBuf::from(format!("/tmp/{}/{dir_name}", browser.key)),
            bookmarks: 3,
            history: true,
            cookies: true,
            extensions: 0,
            spaces: 0,
            permission_denied: false,
        }
    }

    fn temp_chromium_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "orbit-cli-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let profile = dir.join("Default");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("History"), b"sqlite").unwrap();
        dir
    }

    #[test]
    fn resolve_cli_choice_matches_case_insensitively_dedups_and_filters_guided() {
        let chrome = chrome_browser();
        let scanned = vec![
            make_source(chrome, "Default", "Personal"),
            make_source(chrome, "Profile 1", "Work"),
            Source {
                id: SAFARI.key.into(),
                browser: SAFARI,
                profile: SAFARI.name.into(),
                dir: PathBuf::new(),
                bookmarks: 0,
                history: false,
                cookies: false,
                extensions: 0,
                spaces: 0,
                permission_denied: false,
            },
        ];

        // Selecting all profiles of CHROME (case-insensitive) picks both Chrome profiles.
        let choice = resolve_cli_choice(
            &json!({
                "blocks": [{ "browser": "CHROME" }],
                "cookies": true,
                "bookmarks": false,
                "history": false,
                "extensions": false,
                "placement": "new-space",
            }),
            &scanned,
        )
        .unwrap();
        assert_eq!(choice.sources, vec!["chrome:Default", "chrome:Profile 1"]);
        assert!(choice.cookies);
        assert!(!choice.bookmarks);
        assert!(!choice.history);
        assert!(!choice.extensions);
        assert_eq!(choice.placement, ImportPlacement::NewSpacePerProfile);

        // Matching by profile display name AND dir suffix case-insensitively deduplicates.
        let deduped = resolve_cli_choice(
            &json!({
                "sources": ["chrome:Default"],
                "blocks": [{
                    "browser": "chrome",
                    "profiles": ["personal", "DEFAULT", "work", "profile 1"],
                }],
            }),
            &scanned,
        )
        .unwrap();
        assert_eq!(deduped.sources, vec!["chrome:Default", "chrome:Profile 1"]);

        // Guided sources (Safari) are filtered out and rejected as non-importable.
        let guided_err =
            resolve_cli_choice(&json!({ "blocks": [{ "browser": "safari" }] }), &scanned)
                .unwrap_err();
        assert_eq!(guided_err.code, code::BAD_REQUEST);
        assert!(
            guided_err.message.contains("sedna import list"),
            "{}",
            guided_err.message
        );
        assert!(
            !guided_err.message.contains("orbit import list"),
            "{}",
            guided_err.message
        );
    }

    #[test]
    fn resolve_cli_choice_supports_custom_data_path_and_error_paths() {
        let custom_dir = temp_chromium_dir("datapath");
        let path_str = custom_dir.display().to_string();

        let choice = resolve_cli_choice(
            &json!({
                "blocks": [
                    { "browser": "chrome", "dataPath": path_str, "profiles": ["default"] },
                    { "browser": "chrome", "dataPath": path_str }
                ]
            }),
            &[],
        )
        .unwrap();
        assert_eq!(choice.sources.len(), 1);
        assert_eq!(choice.custom_dirs.len(), 1);
        assert_eq!(choice.custom_dirs[0].0, custom_dir);
        assert_eq!(choice.custom_dirs[0].1.as_deref(), Some("chrome"));

        // Unknown profile name errors with BAD_REQUEST.
        let chrome = chrome_browser();
        let scanned = vec![make_source(chrome, "Default", "Personal")];
        let missing_profile = resolve_cli_choice(
            &json!({
                "blocks": [{ "browser": "chrome", "profiles": ["Nonexistent"] }]
            }),
            &scanned,
        )
        .unwrap_err();
        assert_eq!(missing_profile.code, code::BAD_REQUEST);

        // Empty selection errors with BAD_REQUEST.
        let empty = resolve_cli_choice(&json!({}), &scanned).unwrap_err();
        assert_eq!(empty.code, code::BAD_REQUEST);

        std::fs::remove_dir_all(&custom_dir).ok();
    }

    #[test]
    fn immediate_reply_validates_protocol_and_rejects_unknown_methods() {
        let ok_hello = Request {
            id: 1,
            method: "hello".into(),
            params: json!({ "protocol": PROTOCOL }),
        };
        let reply = immediate_reply(&ok_hello).unwrap();
        let result = reply.outcome.unwrap();
        assert_eq!(result["protocol"], json!(PROTOCOL));
        assert_eq!(result["channel"], json!("cli"));

        let bad_hello = Request {
            id: 2,
            method: "hello".into(),
            params: json!({ "protocol": PROTOCOL + 1 }),
        };
        let err = immediate_reply(&bad_hello).unwrap().outcome.unwrap_err();
        assert_eq!(err.code, code::BAD_REQUEST);

        let unknown = Request {
            id: 3,
            method: "snapshot".into(),
            params: json!({}),
        };
        let err = immediate_reply(&unknown).unwrap().outcome.unwrap_err();
        assert_eq!(err.code, code::UNKNOWN_METHOD);

        // Async/deferred CLI methods are dispatched to their handlers.
        for deferred in ["import_list", "import_run", "status"] {
            let req = Request {
                id: 4,
                method: deferred.into(),
                params: json!({}),
            };
            assert!(immediate_reply(&req).is_none());
        }
    }

    #[test]
    fn ui_review_needs_its_own_opt_in_and_dev_verify() {
        let request = Request {
            id: 10,
            method: "dev_verify_ui".into(),
            params: json!({}),
        };
        for verify in [false, true] {
            if verify && ui_review::available() {
                assert!(immediate_reply_with_verify(&request, verify).is_none());
                continue;
            }
            let reply = immediate_reply_with_verify(&request, verify).unwrap();
            assert_eq!(reply.outcome.unwrap_err().code, code::UNKNOWN_METHOD);
        }
    }

    #[test]
    fn dev_verify_methods_return_unknown_method_when_disabled() {
        let methods = [
            "dev_verify_state",
            "dev_verify_open_in_normal",
            "dev_verify_toggle_overview",
            "dev_verify_toggle_hub",
            "dev_verify_resume_handoff",
            "dev_verify_memory_pressure",
        ];
        for method in methods {
            let req = Request {
                id: 10,
                method: method.into(),
                params: json!({}),
            };
            let err = immediate_reply_with_verify(&req, false)
                .unwrap()
                .outcome
                .unwrap_err();
            assert_eq!(err.code, code::UNKNOWN_METHOD, "{method}");
            if std::env::var_os("ORBIT_DEV_VERIFY").is_none() {
                let err = immediate_reply(&req).unwrap().outcome.unwrap_err();
                assert_eq!(err.code, code::UNKNOWN_METHOD, "{method}");
            }
            assert!(
                immediate_reply_with_verify(&req, true).is_none(),
                "{method}"
            );
        }
    }

    #[test]
    fn cli_socket_path_ignores_empty_override_and_falls_back_to_profile() {
        let profile = PathBuf::from("/tmp/orbit-profile");
        let expected = protocol::cli_socket_for_profile(&profile);

        assert_eq!(
            socket_path_from(
                Some(std::ffi::OsString::from("/tmp/custom-cli.sock")),
                Some(profile.clone()),
            ),
            Some(PathBuf::from("/tmp/custom-cli.sock"))
        );
        assert_eq!(
            socket_path_from(Some(std::ffi::OsString::from("")), Some(profile.clone())),
            Some(expected.clone())
        );
        assert_eq!(socket_path_from(None, Some(profile)), Some(expected));
        assert_eq!(socket_path_from(None, None), None);
    }

    #[test]
    fn status_payload_reports_resolved_sockets_and_counts() {
        let settings = crate::settings::Settings::default();
        let payload = status_payload(
            &settings,
            Some(PathBuf::from("/tmp/agent.sock")),
            Some(PathBuf::from("/tmp/cli.sock")),
            2,
            1,
            1,
        );
        assert_eq!(payload["orbit"], json!(env!("CARGO_PKG_VERSION")));
        assert_eq!(payload["protocol"], json!(PROTOCOL));
        assert_eq!(payload["agents_enabled"], json!(settings.agents));
        assert_eq!(payload["agents_quiet"], json!(settings.agents_quiet));
        assert_eq!(
            payload["agent_security_mode"],
            json!(settings.agent_security_mode.as_str())
        );
        assert_eq!(payload["agent_socket"], json!("/tmp/agent.sock"));
        assert_eq!(payload["cli_socket"], json!("/tmp/cli.sock"));
        assert_eq!(payload["windows"], json!(2));
        assert_eq!(payload["active_agents"], json!(1));
        assert_eq!(payload["active_tasks"], json!(1));
    }
}
