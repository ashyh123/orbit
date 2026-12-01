//! What each of an agent's tools does: the window's part on the main thread,
//! the page's part ([`super::page`]) off it, and the answer the agent reads.
//!
//! A tool takes as long as its page does, so each call runs as a task of its
//! own and answers when it is done.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::Engine as _;
use gpui::{App, AsyncApp, Entity, WindowHandle};
use gpui_cef::{devtools::DevToolsFfi, DownloadState, RendererBridge, Webview};
use orbit_agent::protocol::{code, Error, Request};
use serde_json::{json, Value};

use super::{
    page::{parse_key_combo, Page, ScreenshotOptions, Trouble, Wait},
    snapshot::{self, Scope},
    Agents, Live,
};
use crate::browser::{BrowserWindow, FinishOutcome, Go, Keep, WindowStart};

/// How long a page that was just opened gets to give its DevTools target.
const TARGET_TRIES: u32 = 80;
const TARGET_WAIT: Duration = Duration::from_millis(100);
/// How long `open` and `navigate` wait for the page to load before
/// answering. Past it they answer anyway, and say it is still loading.
const LOAD: Duration = Duration::from_secs(15);
/// How long `snapshot` waits for a page that is still loading.
const SNAPSHOT_LOAD: Duration = Duration::from_secs(5);
/// How long a click or a key that sent the page somewhere else waits for
/// the new page.
const FOLLOW: Duration = Duration::from_secs(10);

/// Target backing a snapshot ref: either a fast in-process renderer node or a
/// fallback CDP backend DOM node.
#[derive(Clone)]
enum RefTarget {
    Renderer {
        frame_id: String,
        node_id: u32,
        frame_offset: (f64, f64),
    },
    Cdp {
        node: i64,
        child_session: Option<String>,
    },
}

/// Stored metadata for one snapshot ref.
#[derive(Clone)]
struct RefEntry {
    called: String,
    target: RefTarget,
}

/// Cache key identifying a snapshot's view parameters.
type SnapshotCacheKey = (bool, Scope, Option<String>, Option<String>);

/// The refs of an agent's latest snapshot of a tab.
pub struct TabRefs {
    /// The document they are into (`Page::document`).
    document: String,
    /// Each ref's target and human-readable label.
    nodes: HashMap<String, RefEntry>,
    /// Reverse map from backend DOM node ID to ref ID for stable CDP refs across snapshots.
    node_to_ref: HashMap<i64, String>,
    /// Reverse map from renderer `(frame_id, node_id)` to ref ID for stable renderer refs.
    renderer_refs: HashMap<(String, u32), String>,
    /// Next ref number to assign on this document.
    next_ref: usize,
    /// Full snapshot text from the last snapshot (used for `diff: true`).
    last_text: String,
    /// Dirty epoch from `RendererBridge` at the time of the last renderer snapshot.
    cached_epoch: u64,
    /// Cache key `(interactive, scope, selector, root_ref)` for the last renderer snapshot.
    cached_key: Option<SnapshotCacheKey>,
    /// Cached `"<title>\n<url>"` heading for zero-cost cache hits.
    cached_heading: String,
}

/// Runs `request`, one of the tools that takes a window, and answers it.
pub fn start(connection: u64, request: Request, cx: &mut App) {
    let allowed = if request.method == "wait_for_control" {
        refuse_if_stopped_or_closed(connection, true, cx)
    } else {
        may_act(connection, cx).map(|_| ())
    };
    if let Err(stopped) = allowed {
        super::reply(connection, request.id, Err(stopped), cx);
        return;
    }
    says(connection, doing(&request.method), cx);
    let asked = asked(&request.method, &request.params);
    let listed = lists(connection, &asked, cx);
    let began = std::time::Instant::now();
    cx.spawn(async move |cx| {
        let outcome = run(connection, &request.method, &request.params, cx).await;
        cx.update(|cx| {
            says(connection, "Idle", cx);
            // The first call is what opens the window, so it is listed
            // only now.
            let listed = listed.or_else(|| lists(connection, &asked, cx));
            answers(connection, listed, &outcome, began.elapsed(), cx);
            super::reply(connection, request.id, outcome, cx)
        });
    })
    .detach();
}

/// A call as the console in the agent's window shows it: the tool, and what
/// it was given.
fn asked(method: &str, params: &Value) -> String {
    let given = |key: &str| params.get(key).and_then(Value::as_str);
    let short = |text: &str| {
        let line: String = text.chars().take(70).collect();
        match line.len() < text.len() {
            true => format!("{line}…"),
            false => line,
        }
    };
    let mut parts = vec![method.to_string()];
    if let Some(url) = given("url") {
        // An address without what everyone's has.
        let bare = url
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        parts.push(short(bare.trim_end_matches('/')));
    }
    for key in [
        "action",
        "space",
        "tab",
        "ref",
        "source_ref",
        "target_ref",
        "root",
        "scope",
        "key",
        "direction",
        "for",
        "selector",
        "method",
        "reason",
        "save_as",
    ] {
        if let Some(value) = given(key) {
            parts.push(short(value));
        }
    }
    for key in ["text", "value", "expression"] {
        if let Some(text) = given(key) {
            parts.push(format!("\"{}\"", short(text)));
        }
    }
    if let Some(files) = params.get("files").and_then(Value::as_array) {
        parts.push(format!(
            "({} file{})",
            files.len(),
            if files.len() == 1 { "" } else { "s" }
        ));
    }
    if let Some(steps) = params.get("steps").and_then(Value::as_array) {
        parts.push(format!("({} steps)", steps.len()));
    }
    if let Some(values) = params.get("values").and_then(Value::as_array) {
        let values: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
        parts.push(short(&values.join(", ")));
    }
    parts.join(" ")
}

/// Puts a call in the list in the agent's window, if it has one yet.
fn lists(connection: u64, asked: &str, cx: &mut App) -> Option<u64> {
    let agent = cx.global::<Agents>().agents.get(&connection)?;
    let (window, space_id) = (agent.window?, agent.space_id);
    window
        .update(cx, |this, _, cx| {
            this.agent_asked(space_id, asked.to_string(), cx)
        })
        .ok()
        .flatten()
}

/// Says in the list how a call came out: the first lines of the answer.
fn answers(
    connection: u64,
    listed: Option<u64>,
    outcome: &Result<Value, Error>,
    took: Duration,
    cx: &mut App,
) {
    let Some(listed) = listed else {
        return;
    };
    let window = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .and_then(|agent| agent.window);
    let Some(window) = window else {
        return;
    };
    let gist = |text: &str| -> gpui::SharedString {
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let mut shown: String = lines.iter().take(2).copied().collect::<Vec<_>>().join("\n");
        shown = shown.chars().take(160).collect();
        if lines.len() > 2 {
            shown.push_str(&format!("\n… {} more lines", lines.len() - 2));
        }
        shown.into()
    };
    let answer = match outcome {
        Ok(value) => Ok(gist(
            value.get("text").and_then(Value::as_str).unwrap_or("Done."),
        )),
        Err(error) => Err(gist(&error.message)),
    };
    window
        .update(cx, |this, _, cx| {
            this.agent_answered(listed, answer, took, cx)
        })
        .ok();
}

/// What an agent is told that is no longer on the list: it disconnected, or
/// the person turned agents off, which hangs up on every agent.
pub(super) fn gone() -> Error {
    Error::new(
        code::STOPPED,
        "You are no longer connected: the person turned agents off, or your connection \
         ended. Tell them you have stopped.",
    )
}

/// Whether an agent may act now, checked as each call starts, as it finds
/// its page, and again after any wait, right before anything is done to a
/// page: it is still connected, its window is its own, and the space it is
/// in still lets it in. The [`Live`] it gives is checked once more on the
/// way to the page.
fn may_act(connection: u64, cx: &mut App) -> Result<Live, Error> {
    refuse_if_stopped(connection, cx)?;
    super::check_space(connection, cx)?;
    let agent = cx.global::<Agents>().agents.get(&connection);
    agent.map(|agent| agent.live.clone()).ok_or_else(gone)
}

/// [`may_act`], from a call's task.
fn acting(connection: u64, cx: &mut AsyncApp) -> Result<Live, Error> {
    cx.update(|cx| may_act(connection, cx))
}

/// [`acting`], right before something is done to `tab`: which must also
/// still be in the agent's window, and still on the web, whatever it was
/// when the call began.
fn acting_on(connection: u64, tab: u64, cx: &mut AsyncApp) -> Result<Live, Error> {
    let live = acting(connection, cx)?;
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let address = window
        .update(cx, |this, _, cx| {
            this.agent_tab(space_id, Some(tab))
                .and_then(|tab| this.agent_tab_address(space_id, tab, cx))
        })
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    refuse_own_page(&address)?;
    Ok(live)
}

/// Refuses an agent whose workspace the person has taken over, with the button
/// or Esc there, until they hand it back; one whose space/window they closed,
/// for good; and one that is no longer on the list at all.
fn refuse_if_stopped(connection: u64, cx: &mut App) -> Result<(), Error> {
    refuse_if_stopped_or_closed(connection, false, cx)
}

fn refuse_if_stopped_or_closed(
    connection: u64,
    allow_paused: bool,
    cx: &mut App,
) -> Result<(), Error> {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return Err(gone());
    };
    let closed = || {
        Error::new(
            code::STOPPED,
            "The person closed your agent space, which stops you. Tell them you have stopped. \
             You can do nothing more in Orbit in this session.",
        )
    };
    if agent.stopped {
        return Err(closed());
    }
    let Some(window) = agent.window else {
        return Ok(());
    };
    let space_id = agent.space_id;
    let claimed = agent.claimed_user_space;
    match window.update(cx, |this, _, _| this.agent_status_for(space_id)) {
        Ok(Some((false, _))) | Ok(None) | Err(_) if claimed => {
            if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
                agent.stopped = true;
                agent.window = None;
                agent.space_id = None;
                agent.claimed_user_space = false;
            }
            Err(Error::new(
                code::STOPPED,
                "The person disconnected you from their space, which stops you.",
            ))
        }
        Ok(Some((_, false))) => Ok(()),
        Ok(Some((_, true))) if allow_paused => Ok(()),
        Ok(Some((_, true))) => Err(Error::new(
            code::PAUSED,
            "The person has taken over your workspace and is using it. Tell them what you were \
             doing, and wait until they hand it back. Then take a new snapshot before you go \
             on: they may have changed the page.",
        )),
        Ok(None) | Err(_) => {
            if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
                agent.stopped = true;
                agent.window = None;
                agent.space_id = None;
                agent.claimed_user_space = false;
            }
            Err(closed())
        }
    }
}

/// What the strip says while a tool runs.
fn doing(method: &str) -> &'static str {
    match method {
        "open" | "navigate" => "Opening a page",
        "tabs" => "Looking at its tabs",
        "close_tab" => "Closing a tab",
        "snapshot" | "read" => "Reading the page",
        "click" => "Clicking",
        "type" => "Typing",
        "press" => "Pressing a key",
        "scroll" => "Scrolling",
        "select" => "Choosing an option",
        "hover" => "Pointing",
        "wait" => "Waiting for the page",
        "screenshot" => "Taking a picture of the page",
        "batch" => "Running steps",
        "eval" => "Running JavaScript",
        "fetch" => "Fetching a URL",
        "console" => "Reading console logs",
        "network" => "Reading network logs",
        "dialog" => "Handling a dialog",
        "switch_space" => "Asking to change space",
        "take_over" => "Asking to take over window",
        "paste" => "Pasting text",
        "upload" => "Uploading files",
        "downloads" => "Listing downloads",
        "wait_for_download" => "Waiting for a download",
        "mouse" => "Moving the mouse",
        "drag_and_drop" => "Dragging and dropping",
        "hand_off" => "Handing off to you",
        "wait_for_control" => "Waiting for you",
        _ => "Working",
    }
}

/// Says in the strip of an agent's workspace what the agent is doing.
fn says(connection: u64, doing: impl Into<gpui::SharedString>, cx: &mut App) {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return;
    };
    let (window, space_id) = (agent.window, agent.space_id);
    if let Some(window) = window {
        window
            .update(cx, |this, _, cx| this.agent_does(space_id, doing, cx))
            .ok();
    }
}

/// Sends the agent's cursor to a point of its page without blocking the call.
fn points(connection: u64, at: (f64, f64), clicks: bool, cx: &mut AsyncApp) {
    if let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) {
        window
            .update(cx, |this, _, cx| {
                this.agent_points(space_id, at.0, at.1, clicks, cx)
            })
            .ok();
    }
}

/// Whether `method` is a tool this file does.
pub fn does(method: &str) -> bool {
    matches!(
        method,
        "open"
            | "tabs"
            | "navigate"
            | "close_tab"
            | "snapshot"
            | "read"
            | "click"
            | "type"
            | "press"
            | "scroll"
            | "select"
            | "hover"
            | "wait"
            | "screenshot"
            | "batch"
            | "eval"
            | "fetch"
            | "console"
            | "network"
            | "dialog"
            | "switch_space"
            | "take_over"
            | "paste"
            | "upload"
            | "downloads"
            | "wait_for_download"
            | "mouse"
            | "drag_and_drop"
            | "hand_off"
            | "wait_for_control"
            | "release"
    )
}

async fn run(
    connection: u64,
    method: &str,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    match method {
        "open" => open(connection, params, cx).await,
        "tabs" => tabs(connection, cx),
        "navigate" => navigate(connection, params, cx).await,
        "close_tab" => close_tab(connection, params, cx),
        "snapshot" => snapshot(connection, params, cx).await,
        "read" => {
            let ph = page_of(connection, params, cx).await?;
            let live = acting_on(connection, ph.tab, cx)?;
            let text = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .read()
                    .map_err(failed)
            })
            .await?;
            Ok(json!({ "text": text, "tab": tab_name(ph.tab) }))
        }
        "click" => click(connection, params, cx).await,
        "type" => type_text(connection, params, cx).await,
        "press" => press(connection, params, cx).await,
        "scroll" => scroll(connection, params, cx).await,
        "select" => select(connection, params, cx).await,
        "hover" => hover(connection, params, cx).await,
        "wait" => wait(connection, params, cx).await,
        "screenshot" => screenshot(connection, params, cx).await,
        "batch" => batch(connection, params, cx).await,
        "eval" => eval_js(connection, params, cx).await,
        "fetch" => fetch_url(connection, params, cx).await,
        "console" => console_tool(connection, params, cx).await,
        "network" => network_tool(connection, params, cx).await,
        "dialog" => dialog_tool(connection, params, cx).await,
        "switch_space" => switch_space(connection, params, cx).await,
        "take_over" => take_over(connection, params, cx).await,
        "paste" => paste(connection, params, cx).await,
        "upload" => upload(connection, params, cx).await,
        "downloads" => downloads_tool(connection, params, cx),
        "wait_for_download" => wait_for_download(connection, params, cx).await,
        "mouse" => mouse_tool(connection, params, cx).await,
        "drag_and_drop" => drag_and_drop_tool(connection, params, cx).await,
        "hand_off" => hand_off(connection, params, cx).await,
        "wait_for_control" => wait_for_control(connection, params, cx).await,
        "release" => release(connection, params, cx),
        _ => Err(Error::new(code::UNKNOWN_METHOD, "There is no such tool.")),
    }
}

// The workspace (ephemeral Agent Space inside the host Orbit window, or
// borrowed / fallback window)

/// An agent's active `(window, space_id)`, if still open.
fn workspace_of(
    connection: u64,
    cx: &mut App,
) -> Option<(WindowHandle<BrowserWindow>, Option<u64>)> {
    let agent = cx.global::<Agents>().agents.get(&connection)?;
    let window = agent.window?;
    let space_id = agent.space_id;
    let alive = window
        .update(cx, |this, _, _| match space_id {
            Some(sid) => this.has_controlled_space(sid),
            None => true,
        })
        .ok()?;
    alive.then_some((window, space_id))
}

fn no_window() -> Error {
    Error::new(
        code::FAILED,
        "You have no workspace yet. Call `open` with an address first.",
    )
}

/// An agent's workspace: creates a task Space inside the existing normal Orbit
/// window, falling back to a standalone agent window only when no normal Orbit
/// window is open.
fn workspace_or_new(
    connection: u64,
    space_name: Option<String>,
    profile: Option<String>,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, Option<u64>), Error> {
    if let Some(ws) = workspace_of(connection, cx) {
        return Ok(ws);
    }
    let name = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .and_then(|agent| agent.name.clone())
        .unwrap_or_else(|| "An agent".to_string());
    if let Some(host) = crate::browser::frontmost_window(cx) {
        if let Ok(space_id) = host.update(cx, |this, _, cx| {
            this.create_task_space(connection, name.clone(), space_name, profile, cx)
        }) {
            if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
                agent.window = Some(host);
                agent.space_id = Some(space_id);
                agent.claimed_user_space = false;
                agent.refs.clear();
            }
            return Ok((host, Some(space_id)));
        }
    }
    let front = crate::browser::frontmost_window(cx).and_then(|front| {
        front
            .update(cx, |_, window, _| {
                crate::window_chrome::window_number(window)
            })
            .ok()
            .flatten()
    });
    let window = crate::open_window(WindowStart::agent(name), cx)
        .ok_or_else(|| Error::new(code::FAILED, "Orbit could not open a window for you."))?;
    window
        .update(cx, |_, window, cx| {
            crate::window_chrome::show_behind(window, front, cx)
        })
        .ok();
    if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
        agent.window = Some(window);
        agent.space_id = None;
        agent.claimed_user_space = false;
        agent.refs.clear();
    }
    Ok((window, None))
}

fn parse_release_keep(params: &Value) -> Result<Keep, Error> {
    match params.get("keep") {
        None | Some(Value::Null) => {
            if params.get("close").and_then(Value::as_bool) == Some(false) {
                Ok(Keep::All)
            } else {
                Ok(Keep::None)
            }
        }
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("all") => Ok(Keep::All),
        Some(Value::String(other)) => Err(Error::new(
            code::BAD_REQUEST,
            format!("{other:?} is not valid for `keep`. Pass \"all\" or an array of tab ids."),
        )),
        Some(Value::Array(arr)) => {
            let mut ids = HashSet::new();
            for item in arr {
                let name = item.as_str().ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`keep` entries must be tab id strings such as \"t3\".",
                    )
                })?;
                ids.insert(parse_tab_id(name)?);
            }
            Ok(if ids.is_empty() {
                Keep::None
            } else {
                Keep::Tabs(ids)
            })
        }
        Some(_) => Err(Error::new(
            code::BAD_REQUEST,
            "`keep` must be \"all\" or an array of tab ids.",
        )),
    }
}

fn release(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let keep = parse_release_keep(params)?;
    let claimed = cx.update(|cx| {
        cx.global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|agent| agent.claimed_user_space)
    });
    let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) else {
        return Ok(json!({
            "text": "Done.",
            "closed": false,
            "destroyed": false,
            "detached": false,
            "kept_tabs": [],
            "closed_tabs": [],
        }));
    };
    if let Some(sid) = space_id {
        if !claimed {
            let paused = match window.update(cx, |this, _, _| this.agent_is_paused(Some(sid))) {
                Ok(paused) => paused,
                Err(_) => {
                    return Ok(json!({
                        "text": "Done.",
                        "closed": false,
                        "destroyed": false,
                        "detached": false,
                        "kept_tabs": [],
                        "closed_tabs": [],
                    }));
                }
            };
            if paused {
                return Err(Error::new(
                    code::PAUSED,
                    "The person has taken over your workspace and is using it. Tell them what you \
                     were doing, and wait until they hand it back.",
                ));
            }
        }
        let targets = cx.update(|cx| {
            let targets = window
                .read(cx)
                .ok()
                .map(|this| this.agent_tab_targets(Some(sid), cx))
                .unwrap_or_default();
            if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
                agent.window = None;
                agent.space_id = None;
                agent.claimed_user_space = false;
                agent.in_space = None;
                agent.refs.clear();
                agent.live.end();
                agent.live = Live::new();
            }
            targets
        });
        for target in targets {
            Page::detach_and_evict(&target);
        }
        let outcome = window
            .update(cx, |this, win, cx| {
                this.finish_agent_space(sid, keep, false, win, cx)
            })
            .unwrap_or(FinishOutcome {
                destroyed: false,
                closed_tabs: Vec::new(),
                kept_tabs: Vec::new(),
            });
        let text = if outcome.destroyed {
            "Done. Space closed."
        } else {
            "Done. Space handed to the person."
        };
        return Ok(json!({
            "text": text,
            "closed": outcome.destroyed,
            "destroyed": outcome.destroyed,
            "detached": !outcome.destroyed,
            "kept_tabs": outcome.kept_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
            "closed_tabs": outcome.closed_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
        }));
    }
    // Fallback standalone agent window.
    if matches!(keep, Keep::All) {
        return Ok(json!({
            "text": "Done.",
            "closed": false,
            "destroyed": false,
            "detached": true,
            "kept_tabs": [],
            "closed_tabs": [],
        }));
    }
    let paused = match window.update(cx, |this, _, _| this.agent_is_paused(None)) {
        Ok(paused) => paused,
        Err(_) => {
            return Ok(json!({
                "text": "Done.",
                "closed": false,
                "destroyed": false,
                "detached": false,
                "kept_tabs": [],
                "closed_tabs": [],
            }));
        }
    };
    if paused {
        return Err(Error::new(
            code::PAUSED,
            "The person has taken over your workspace and is using it. Tell them what you were \
             doing, and wait until they hand it back.",
        ));
    }
    cx.update(|cx| {
        if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
            agent.window = None;
            agent.space_id = None;
            agent.claimed_user_space = false;
            agent.in_space = None;
            agent.refs.clear();
            agent.live.end();
            agent.live = Live::new();
        }
    });
    window
        .update(cx, |this, win, cx| this.agent_close_window(win, cx))
        .ok();
    Ok(json!({
        "text": "Done. Agent window closed.",
        "closed": true,
        "destroyed": true,
        "detached": false,
        "kept_tabs": [],
        "closed_tabs": [],
    }))
}

fn parse_take_over_params(params: &Value) -> Result<(String, Option<String>), Error> {
    let reason: String = params
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    if reason.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`reason` is required: explain in a sentence why you want to take over the window.",
        ));
    }
    let space = params
        .get("space")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((reason, space))
}

fn find_human_window(
    space_filter: Option<&str>,
    cx: &mut App,
) -> Option<(WindowHandle<BrowserWindow>, u64, String)> {
    cx.window_stack()
        .unwrap_or_else(|| cx.windows())
        .into_iter()
        .filter_map(|window| window.downcast::<BrowserWindow>())
        .find_map(|window| {
            let this = window.read(cx).ok()?;
            let (space_id, space_name) = this.can_claim_space(space_filter)?;
            Some((window, space_id, space_name))
        })
}

async fn take_over(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    use super::{access::Level, Entry};
    use crate::browser::Grant;

    let (reason, space_filter) = parse_take_over_params(params)?;
    let (claimed_user_space, has_window, agent_name) = cx.update(|cx| {
        let agent = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .ok_or_else(gone)?;
        Ok::<_, Error>((
            agent.claimed_user_space,
            agent.window.is_some(),
            agent.name.clone().unwrap_or_else(|| "An agent".to_string()),
        ))
    })?;
    if claimed_user_space {
        return Err(Error::new(
            code::FAILED,
            "You have already taken over a space. Call `release` first.",
        ));
    }
    if has_window {
        return Err(Error::new(
            code::FAILED,
            "You already have an agent space open. Call `release` first.",
        ));
    }
    let (window, space_id, space_name) = cx
        .update(|cx| find_human_window(space_filter.as_deref(), cx))
        .ok_or_else(|| {
            let message = match &space_filter {
                Some(wanted) => format!(
                    "No eligible open browser space was found matching {wanted:?}. Private \
                     windows and spaces already used by an agent cannot be taken over."
                ),
                None => "No eligible open browser space was found. Private windows and spaces \
                         already used by an agent cannot be taken over."
                    .to_string(),
            };
            Error::new(code::FAILED, message)
        })?;
    let level = cx.update(|cx| cx.global_mut::<Agents>().access.get().level(space_id));
    let entry = match level {
        Level::NoAccess => {
            return Err(Error::new(
                code::REFUSED,
                format!(
                    "The space ({space_name}) is not open to agents. Ask the person to allow it \
                     in Settings › Agents."
                ),
            ));
        }
        Level::Allowed => Entry::Allowed,
        Level::Ask => {
            let asked = window
                .update(cx, |this, win, cx| {
                    this.ask_claim_space(
                        space_id,
                        connection,
                        agent_name.clone(),
                        space_name.clone(),
                        reason.clone(),
                        win,
                        cx,
                    )
                })
                .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
            let said = match asked {
                Some(heard) => heard.await.unwrap_or(Grant::No),
                None => Grant::No,
            };
            match said {
                Grant::No => {
                    window
                        .update(cx, |this, _, cx| this.detach_pending_claim(space_id, cx))
                        .ok();
                    return Err(Error::new(
                        code::REFUSED,
                        format!(
                            "The person did not let you take over their space in {space_name}."
                        ),
                    ));
                }
                Grant::Once => Entry::Once,
                Grant::Always => {
                    if let Err(error) = cx.update(|cx| {
                        cx.global_mut::<Agents>()
                            .access
                            .set(space_id, Level::Allowed)
                    }) {
                        log::warn!("agents: could not save that a space is allowed: {error}");
                    }
                    Entry::Allowed
                }
            }
        }
    };
    if let Err(err) = acting(connection, cx) {
        window
            .update(cx, |this, _, cx| this.detach_pending_claim(space_id, cx))
            .ok();
        return Err(err);
    }
    let current_level = cx.update(|cx| cx.global_mut::<Agents>().access.get().level(space_id));
    if !super::may_stay(current_level, entry) {
        window
            .update(cx, |this, _, cx| this.detach_pending_claim(space_id, cx))
            .ok();
        return Err(Error::new(
            code::REFUSED,
            format!(
                "The space ({space_name}) is not open to agents. Ask the person to allow it in \
                 Settings › Agents."
            ),
        ));
    }
    let claimed = window
        .update(cx, |this, _, cx| {
            this.claim_space(space_id, connection, agent_name, cx)
        })
        .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
    if !claimed {
        return Err(Error::new(
            code::FAILED,
            format!("Could not claim space {space_name}; it may already be in use or closed."),
        ));
    }
    cx.update(|cx| {
        if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
            agent.window = Some(window);
            agent.space_id = Some(space_id);
            agent.claimed_user_space = true;
            agent.in_space = Some((space_id, entry));
            agent.refs.clear();
        }
    });
    let (tabs, windowed) = window
        .update(cx, |this, _, cx| {
            (
                this.agent_tabs(Some(space_id), cx),
                this.agent_window_is_windowed(cx),
            )
        })
        .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
    let mut lines = vec![format!(
        "Attached to the person's window in {space_name} ({} tab{}). Tabs you act on here are \
         signed in as the person is. Call `release` when done to detach without closing their \
         window.",
        tabs.len(),
        if tabs.len() == 1 { "" } else { "s" }
    )];
    for tab in &tabs {
        let mut marks = Vec::new();
        if tab.showing {
            marks.push("showing");
        }
        if tab.loading {
            marks.push("loading");
        }
        let marks = match marks.is_empty() {
            true => String::new(),
            false => format!(" ({})", marks.join(", ")),
        };
        let title = if tab.title.is_empty() {
            "(no title)"
        } else {
            &tab.title
        };
        lines.push(format!(
            "- {}{marks}: {title} — {}",
            tab_name(tab.id),
            tab.url
        ));
    }
    let tab_list: Vec<Value> = tabs
        .iter()
        .map(|tab| {
            json!({
                "id": tab_name(tab.id),
                "title": tab.title,
                "url": tab.url,
                "loading": tab.loading,
                "showing": tab.showing,
            })
        })
        .collect();
    let summary = lines.join("\n");
    Ok(json!({
        "text": summary,
        "space": space_name,
        "space_id": space_id.to_string(),
        "tabs": tab_list,
        "windowed": windowed,
    }))
}

// Spaces

/// Moves an agent's window into one of the person's spaces, or back to the
/// Agents space. A space the person has not opened to agents is not there
/// to go into; one that asks first puts the question in the agent's window
/// and waits for what they press.
async fn switch_space(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    use super::{access::Level, Entry};
    use crate::browser::Grant;

    let claimed = cx.update(|cx| {
        cx.global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|agent| agent.claimed_user_space)
    });
    if claimed {
        return Err(Error::new(
            code::REFUSED,
            "You are in the person's space; do not switch their space. Call `release` first or \
             open your own agent space.",
        ));
    }

    let wanted = params
        .get("space")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if wanted.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` is the name or id of a space from `spaces`.",
        ));
    }
    let reason: String = params
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    let (window, space_id) = cx.update(|cx| workspace_or_new(connection, None, None, cx))?;
    if wanted.eq_ignore_ascii_case("agents") {
        window
            .update(cx, |this, window, cx| {
                this.agent_enters(space_id, None, window, cx)
            })
            .map_err(|_| no_window())?;
        cx.update(|cx| super::note_space(connection, None, cx));
        return Ok(json!({
            "text": "Your workspace is back in the Agents space, signed in nowhere.",
            "current": "agents",
        }));
    }
    // Of the spaces as they are now, one the person has opened to agents.
    let no_such = || {
        Error::new(
            code::REFUSED,
            format!("There is no space called {wanted:?} that you may use. `spaces` lists them."),
        )
    };
    let (spaces, _) = crate::prefs::spaces();
    let space = spaces
        .into_iter()
        .find(|space| {
            space.id.to_string() == wanted || space.name.trim().eq_ignore_ascii_case(wanted)
        })
        .ok_or_else(no_such)?;
    let level = cx.update(|cx| cx.global_mut::<Agents>().access.get().level(space.id));
    let entry = match level {
        Level::NoAccess => return Err(no_such()),
        Level::Allowed => Entry::Allowed,
        Level::Ask => {
            let asked = window
                .update(cx, |this, window, cx| {
                    this.agent_asks(space_id, space.id, space.name.clone(), reason, window, cx)
                })
                .map_err(|_| no_window())?;
            let said = match asked {
                Some(heard) => heard.await.unwrap_or(Grant::No),
                None => Grant::No,
            };
            match said {
                Grant::No => {
                    return Err(Error::new(
                        code::REFUSED,
                        format!(
                            "The person did not let you into {}. Go on without it, or tell \
                             them why you wanted it.",
                            space.name
                        ),
                    ))
                }
                Grant::Once => Entry::Once,
                Grant::Always => {
                    if let Err(error) = cx.update(|cx| {
                        cx.global_mut::<Agents>()
                            .access
                            .set(space.id, Level::Allowed)
                    }) {
                        log::warn!("agents: could not save that a space is allowed: {error}");
                    }
                    Entry::Allowed
                }
            }
        }
    };
    // Waiting on the person, the agent may have been stopped, or the space
    // closed to agents in Settings.
    acting(connection, cx)?;
    let current_level = cx.update(|cx| cx.global_mut::<Agents>().access.get().level(space.id));
    if !super::may_stay(current_level, entry) {
        return Err(no_such());
    }
    window
        .update(cx, |this, window, cx| {
            this.agent_enters(space_id, Some(&space), window, cx)
        })
        .map_err(|_| no_window())?;
    cx.update(|cx| super::note_space(connection, Some((space.id, entry)), cx));
    Ok(json!({
        "text": format!(
            "Your workspace is now in {}. Tabs you open from here are signed in as the person is \
             there, so take care: do only what they asked. Your earlier tabs stayed in the \
             space you came from.",
            space.name
        ),
        "current": space.id.to_string(),
    }))
}

// Tabs

fn tab_name(tab: u64) -> String {
    format!("t{tab}")
}

/// Parses a tab id string (`t14`, or `w1-t14` as the plan first had it) into
/// its numeric tab id.
fn parse_tab_id(name: &str) -> Result<u64, Error> {
    let number = name
        .rsplit('t')
        .next()
        .and_then(|digits| digits.parse().ok());
    number.ok_or_else(|| {
        Error::new(
            code::BAD_REQUEST,
            format!("{name:?} is not a tab id. `tabs` lists yours, such as t3."),
        )
    })
}

/// The tab a call names, as a number: `t14`, or `w1-t14` as the plan first
/// had it.
fn named_tab(params: &Value) -> Result<Option<u64>, Error> {
    let Some(name) = params.get("tab").and_then(Value::as_str) else {
        return Ok(None);
    };
    parse_tab_id(name).map(Some)
}

fn no_tab() -> Error {
    Error::new(
        code::FAILED,
        "There is no such tab in your window. `tabs` lists the ones you have.",
    )
}

/// An address an agent may open: the web, and nothing of the browser's own
/// or the person's disk.
fn web_address(params: &Value) -> Result<String, Error> {
    let given = params
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if given.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`url` is the address to open.",
        ));
    }
    let scheme = given
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let has_scheme = given.contains("://")
        || matches!(
            scheme.as_deref(),
            Some("about" | "data" | "javascript" | "file" | "blob")
        );
    let url = if has_scheme {
        given.to_string()
    } else if given.starts_with("localhost") || given.starts_with("127.0.0.1") {
        // A server on this Mac seldom has a certificate.
        format!("http://{given}")
    } else {
        format!("https://{given}")
    };
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Ok(url)
    } else {
        Err(Error::new(
            code::REFUSED,
            "You can open web addresses only: those starting with http:// or https://.",
        ))
    }
}

async fn open(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let url = web_address(params)?;
    let new_tab = params
        .get("new_tab")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let space_name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let profile = params
        .get("profile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (window, space_id) =
        cx.update(|cx| workspace_or_new(connection, space_name, profile, cx))?;
    // In the tab showing, what was there before is another document.
    let before = match new_tab {
        true => None,
        false => current_document(connection, cx).await,
    };
    acting(connection, cx)?;
    let tab = window
        .update(cx, |this, window, cx| {
            this.agent_open(space_id, &url, new_tab, window, cx)
        })
        .map_err(|_| no_window())?
        .ok_or_else(no_window)?;
    forget_refs(connection, tab, cx);
    let loaded = match arrive(connection, tab, before, cx).await {
        Ok(loaded) => loaded,
        Err(error) => {
            // A tab made for a page that could not be had is no use to keep.
            if new_tab {
                window
                    .update(cx, |this, window, cx| {
                        this.agent_close(space_id, tab, window, cx)
                    })
                    .ok();
            }
            return Err(error);
        }
    };
    describe_tab(window, space_id, tab, "Opened", loaded, cx)
}

async fn navigate(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let action = params.get("action").and_then(Value::as_str);
    let url = match action {
        None => Some(web_address(params)?),
        Some(_) => None,
    };
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let bridge = ph.bridge;
    let before = off_main(cx, move || {
        attach(&ph.target, ph.ffi)?.document().map_err(failed)
    })
    .await
    .ok();
    acting(connection, cx)?;
    let went = window
        .update(cx, |this, window, cx| {
            let go = match (action, url.as_deref()) {
                (Some("back"), _) => Go::Back,
                (Some("forward"), _) => Go::Forward,
                (Some("reload"), _) => Go::Reload,
                (None, Some(url)) => Go::To(url),
                _ => return None,
            };
            Some(this.agent_go(space_id, tab, go, window, cx))
        })
        .map_err(|_| no_window())?;
    match went {
        None => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`action` is back, forward or reload.",
            ))
        }
        Some(false) => return Err(no_tab()),
        Some(true) => {}
    }
    bridge.bump_dirty();
    forget_refs(connection, tab, cx);
    let loaded = arrive(connection, tab, before, cx).await?;
    bridge.bump_dirty();
    describe_tab(window, space_id, tab, "Now at", loaded, cx)
}

/// The document showing in the agent's tab, if it has a page to ask.
async fn current_document(connection: u64, cx: &mut AsyncApp) -> Option<String> {
    let ph = page_of(connection, &Value::Null, cx).await.ok()?;
    off_main(cx, move || {
        attach(&ph.target, ph.ffi)?.document().map_err(failed)
    })
    .await
    .ok()
}

/// Waits for a tab to have gone where it was sent and loaded: a document
/// other than `before`, if there was one, and then that document complete.
/// Says whether it loaded in time.
async fn arrive(
    connection: u64,
    tab: u64,
    before: Option<String>,
    cx: &mut AsyncApp,
) -> Result<bool, Error> {
    let params = json!({ "tab": tab_name(tab) });
    let ph = page_of(connection, &params, cx).await?;
    off_main(cx, move || {
        let page = attach(&ph.target, ph.ffi)?;
        let until = std::time::Instant::now() + LOAD;
        // Going back within a page changes no document, so this only waits
        // a little for one.
        let change_by = std::time::Instant::now() + Duration::from_secs(3);
        while let Some(before) = &before {
            let moved = page.document().is_ok_and(|now| &now != before);
            if moved || std::time::Instant::now() >= change_by {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        let loaded = page.wait(Wait::Arrival, "", left).map_err(failed)?;
        // Chromium shows a page of its own where one could not be had. That
        // is no page to act on: say why instead.
        if page
            .address()
            .is_ok_and(|address| address.starts_with("chrome-error://"))
        {
            let shown = page.read().unwrap_or_default();
            let why = shown
                .lines()
                .map(str::trim)
                .find(|line| line.starts_with("ERR_"))
                .unwrap_or("it could not be reached");
            return Err(failed(format!(
                "The page did not load: {why}. Check the address, or try again."
            )));
        }
        Ok(loaded)
    })
    .await
}

fn describe_tab(
    window: WindowHandle<BrowserWindow>,
    space_id: Option<u64>,
    tab: u64,
    did: &str,
    loaded: bool,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let tabs = window
        .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
        .map_err(|_| no_window())?;
    let found = tabs
        .iter()
        .find(|listed| listed.id == tab)
        .ok_or_else(no_tab)?;
    let title = if found.title.is_empty() {
        "(no title)"
    } else {
        &found.title
    };
    let mut text = format!("{did} {}: {title}\n{}", tab_name(tab), found.url);
    if !loaded {
        text.push_str("\nIt is still loading. `wait` for it before taking a snapshot.");
    }
    Ok(json!({ "text": text, "tab": tab_name(tab), "url": found.url, "loaded": loaded }))
}

fn tabs(connection: u64, cx: &mut AsyncApp) -> Result<Value, Error> {
    let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) else {
        return Ok(json!({ "text": "You have no tabs yet. `open` an address.", "tabs": [] }));
    };
    let tabs = window
        .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
        .map_err(|_| no_window())?;
    if tabs.is_empty() {
        return Ok(json!({ "text": "You have no tabs yet. `open` an address.", "tabs": [] }));
    }
    let lines: Vec<String> = tabs
        .iter()
        .map(|tab| {
            let mut marks = Vec::new();
            if tab.showing {
                marks.push("showing");
            }
            if tab.loading {
                marks.push("loading");
            }
            let marks = match marks.is_empty() {
                true => String::new(),
                false => format!(" ({})", marks.join(", ")),
            };
            let title = if tab.title.is_empty() {
                "(no title)"
            } else {
                &tab.title
            };
            format!("- {}{marks}: {title} — {}", tab_name(tab.id), tab.url)
        })
        .collect();
    let listed: Vec<Value> = tabs
        .iter()
        .map(|tab| {
            json!({
                "id": tab_name(tab.id),
                "title": tab.title,
                "url": tab.url,
                "loading": tab.loading,
                "showing": tab.showing,
            })
        })
        .collect();
    Ok(json!({ "text": lines.join("\n"), "tabs": listed }))
}

fn close_tab(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let named = named_tab(params)?;
    let tab = window
        .update(cx, |this, _, _| this.agent_tab(space_id, named))
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    let owned = window
        .update(cx, |this, _, _| this.is_agent_owned_tab(space_id, tab))
        .map_err(|_| no_window())?;
    if !owned {
        return Err(Error::new(
            code::REFUSED,
            "You can only close tabs that you opened.",
        ));
    }
    let closed = window
        .update(cx, |this, window, cx| {
            if let Some(target) = this
                .agent_page_bg(space_id, tab, window, cx)
                .and_then(|page| page.read(cx).target_id())
            {
                Page::evict(&target);
            }
            this.agent_close(space_id, tab, window, cx).then_some(tab)
        })
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    forget_refs(connection, closed, cx);
    Ok(json!({ "text": format!("Closed {}.", tab_name(closed)) }))
}

// Pages

struct PageHandle {
    tab: u64,
    target: String,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    webview: Entity<Webview>,
}

/// The tab a call is about and its page's DevTools target, once the page
/// has one: a tab that was just opened, or was asleep, takes a moment.
async fn page_of(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<PageHandle, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let named = named_tab(params)?;
    for _ in 0..TARGET_TRIES {
        acting(connection, cx)?;
        let found = window
            .update(cx, |this, window, cx| {
                let tab = this.agent_tab(space_id, named)?;
                let address = this
                    .agent_tab_address(space_id, tab, cx)
                    .unwrap_or_default();
                if let Err(refused) = refuse_own_page(&address) {
                    return Some(Err(refused));
                }
                let page = this.agent_page_bg(space_id, tab, window, cx);
                let resolved = page.and_then(|webview| {
                    let wv = webview.read(cx);
                    wv.mark_osr_active();
                    let target = wv.target_id()?;
                    let ffi = wv.devtools_ffi();
                    let bridge = wv.renderer_bridge();
                    Some(PageHandle {
                        tab,
                        target,
                        ffi,
                        bridge,
                        webview: webview.clone(),
                    })
                });
                Some(Ok(resolved))
            })
            .map_err(|_| no_window())?;
        match found {
            None => return Err(no_tab()),
            Some(Err(refused)) => return Err(refused),
            Some(Ok(Some(handle))) => return Ok(handle),
            Some(Ok(None)) => cx.background_executor().timer(TARGET_WAIT).await,
        }
    }
    Err(Error::new(
        code::FAILED,
        "The tab's page did not start. Close the tab and open the address again.",
    ))
}

/// Runs the blocking part of a tool off the main thread.
async fn off_main<T: Send + 'static>(
    cx: &mut AsyncApp,
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    cx.background_executor().spawn(async move { work() }).await
}

/// Attaches to a page, for one call.
fn attach(target: &str, ffi: Option<Arc<DevToolsFfi>>) -> Result<Page, Error> {
    Page::attach_with_ffi(target, ffi).map_err(failed)
}

/// Attaches to a page to do something in it, just before it is done, if the
/// call is still live (see [`acting_on`] for the rest).
fn attach_to_act(target: &str, ffi: Option<Arc<DevToolsFfi>>, live: &Live) -> Result<Page, Error> {
    live.check()?;
    let page = attach(target, ffi)?;
    live.check()?;
    Ok(page)
}

/// Whether an agent's tools may work on a tab at `address`: a page of the
/// web, or a blank one. Not one of the browser's own pages, such as Orbit's
/// History or Settings, which would show it every space's history and let
/// it change what agents may do; nor an extension's, DevTools, a page's
/// source, a file on the disk, or a page made of an address (`data:`).
fn is_web(address: &str) -> bool {
    let lower = address.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower == "about:blank"
        || lower.starts_with("about:blank#")
        || lower.starts_with("about:blank?")
}

fn refuse_own_page(address: &str) -> Result<(), Error> {
    match is_web(address) {
        true => Ok(()),
        false => Err(Error::new(
            code::REFUSED,
            format!(
                "That tab shows a page that isn't on the web ({}), and your tools only work \
                 on web pages. Use another tab, or `open` a web address.",
                address.chars().take(80).collect::<String>()
            ),
        )),
    }
}

fn failed(message: String) -> Error {
    Error::new(code::FAILED, message)
}

fn stale(name: &str) -> Error {
    Error::new(
        code::STALE_REF,
        format!("{name} is from a page that has changed since. Take a new snapshot."),
    )
}

fn trouble(trouble: Trouble) -> Error {
    match trouble {
        Trouble::Covered(cover) => Error::new(
            code::FAILED,
            format!(
                "Nothing was clicked: {cover} is on top of it. Deal with that first, such as \
                 by closing it, then take a new snapshot."
            ),
        ),
        Trouble::Gone => Error::new(
            code::STALE_REF,
            "That element is no longer on the page. Take a new snapshot.",
        ),
        Trouble::Failed(message) => failed(message),
    }
}

fn forget_refs(connection: u64, tab: u64, cx: &mut AsyncApp) {
    cx.update(|cx| {
        if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
            agent.refs.remove(&tab);
        }
    });
}

fn check_document(page: &Page, expected: &str, ref_name: &str) -> Result<(), Error> {
    let now = match page.cached_loader_id() {
        Some(id) => id,
        None => page.document().map_err(failed)?,
    };
    if now != expected {
        return Err(stale(ref_name));
    }
    Ok(())
}

fn forget_if_stale<T>(
    connection: u64,
    tab: u64,
    outcome: Result<T, Error>,
    cx: &mut AsyncApp,
) -> Result<T, Error> {
    if let Err(ref err) = outcome {
        if err.code == code::STALE_REF {
            forget_refs(connection, tab, cx);
        }
    }
    outcome
}

async fn with_optional_snapshot(
    connection: u64,
    tab: u64,
    params: &Value,
    text: String,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let wants_snapshot = params
        .get("then_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !wants_snapshot {
        return Ok(json!({ "text": text }));
    }
    let snap = snapshot(connection, &json!({ "tab": tab_name(tab) }), cx).await?;
    let snap_text = snap["text"].as_str().unwrap_or_default();
    Ok(json!({
        "text": format!("{text}\n\n{snap_text}"),
        "snapshot": snap_text,
    }))
}

async fn snapshot(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let target = ph.target;
    let ffi = ph.ffi;
    let bridge = ph.bridge;
    let live = acting_on(connection, tab, cx)?;
    let interactive = params
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let diff = params.get("diff").and_then(Value::as_bool).unwrap_or(false);
    let selector = params
        .get("selector")
        .and_then(Value::as_str)
        .map(str::to_string);
    let root_ref = params
        .get("root")
        .and_then(Value::as_str)
        .map(|s| s.trim_start_matches('@').to_string());
    let scope = match params.get("scope").and_then(Value::as_str) {
        Some("viewport") => Scope::Viewport,
        Some("full") => Scope::Full,
        Some("subtree") => Scope::Subtree,
        None => {
            if root_ref.is_some() {
                Scope::Subtree
            } else {
                Scope::Viewport
            }
        }
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`scope` is viewport, full or subtree.",
            ))
        }
    };
    let root_lookup = match root_ref {
        Some(ref name) => {
            let known = cx.update(|cx| {
                let agent = cx.global::<Agents>().agents.get(&connection)?;
                let refs = agent.refs.get(&tab)?;
                let entry = refs.nodes.get(name)?;
                Some((refs.document.clone(), entry.target.clone()))
            });
            let Some((doc, ref_target)) = known else {
                return Err(Error::new(
                    code::STALE_REF,
                    format!(
                        "There is no ref {name} from your latest snapshot of this tab. Take a snapshot first."
                    ),
                ));
            };
            Some((doc, ref_target, name.clone()))
        }
        None => None,
    };
    if scope == Scope::Subtree && root_lookup.is_none() && selector.is_none() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`root` or `selector` is required when `scope` is \"subtree\".",
        ));
    }

    let cache_key: SnapshotCacheKey = (interactive, scope, selector.clone(), root_ref.clone());
    let epoch = bridge.dirty_epoch();

    // CACHE HIT (< 1-2ms, zero CDP, zero IPC): unchanged dirty epoch & same view params.
    if epoch > 0 {
        let hit = cx.update(|cx| {
            let agent = cx.global::<Agents>().agents.get(&connection)?;
            let refs = agent.refs.get(&tab)?;
            if refs.cached_epoch == epoch && refs.cached_key.as_ref() == Some(&cache_key) {
                Some((
                    refs.cached_heading.clone(),
                    refs.last_text.clone(),
                    refs.nodes.len(),
                ))
            } else {
                None
            }
        });
        if let Some((heading, last_text, ref_count)) = hit {
            if Page::cached_pending_dialog(&target).is_none() {
                let body = if diff {
                    "(no changes since last snapshot)\n".to_string()
                } else {
                    last_text
                };
                let text = format!("{heading}\n\n{body}");
                return Ok(json!({
                    "text": text,
                    "tab": tab_name(tab),
                    "refs": ref_count,
                }));
            }
        }
    }

    let prev_state = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection)?;
        let refs = agent.refs.get(&tab)?;
        Some((
            refs.document.clone(),
            refs.node_to_ref.clone(),
            refs.renderer_refs.clone(),
            refs.next_ref,
            refs.last_text.clone(),
        ))
    });

    let root_renderer = root_lookup.as_ref().and_then(|(_, t, _)| match t {
        RefTarget::Renderer {
            frame_id, node_id, ..
        } => Some((frame_id.clone(), *node_id)),
        RefTarget::Cdp { .. } => None,
    });
    let root_cdp_node = root_lookup.as_ref().and_then(|(_, t, _)| match t {
        RefTarget::Cdp { node, .. } => Some(*node),
        RefTarget::Renderer { .. } => None,
    });
    let allow_renderer_fast = root_cdp_node.is_none();

    let bridge_bg = Arc::clone(&bridge);
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&target, ffi, &live)?;
        if let Some((ref doc, _, ref rname)) = root_lookup {
            check_document(&page, doc, rname)?;
        }
        // Only wait for load if the event pump sees the document is still loading.
        if page.is_loading() {
            page.wait(Wait::Load, "", SNAPSHOT_LOAD).ok();
        }
        let current_doc = page.cached_loader_id().or_else(|| page.document().ok());
        let (prev_cdp_map, prev_renderer_map, next_ref_start, prev_text) = match prev_state {
            Some((prev_doc, cdp_map, renderer_map, next_ref, text))
                if current_doc.as_deref() == Some(prev_doc.as_str()) =>
            {
                (Some(cdp_map), Some(renderer_map), next_ref, Some(text))
            }
            _ => (None, None, 1, None),
        };

        if allow_renderer_fast {
            let mut epoch_before = bridge_bg.dirty_epoch();
            if epoch_before == 0 {
                epoch_before = bridge_bg.bump_dirty();
            }
            if let Ok(result) = page.snapshot_fast(
                &bridge_bg,
                interactive,
                scope,
                selector.as_deref(),
                root_renderer,
                prev_renderer_map.as_ref(),
                next_ref_start,
            ) {
                let valid_epoch = if bridge_bg.dirty_epoch() == epoch_before {
                    epoch_before
                } else {
                    0
                };
                return Ok((
                    result,
                    prev_cdp_map,
                    prev_renderer_map,
                    prev_text,
                    true,
                    valid_epoch,
                ));
            }
        }

        // Seamless CDP fallback when renderer context is not ready or root ref is CDP.
        page.wait(Wait::Load, "", SNAPSHOT_LOAD).ok();
        let result = page
            .snapshot_scoped_with_refs(
                interactive,
                scope,
                selector.as_deref(),
                root_cdp_node,
                prev_cdp_map.as_ref(),
                next_ref_start,
            )
            .map_err(failed)?;
        Ok((result, prev_cdp_map, prev_renderer_map, prev_text, false, 0))
    })
    .await;
    let (result, prev_cdp_map, prev_renderer_map, prev_text, used_renderer, cached_epoch) =
        forget_if_stale(connection, tab, outcome, cx)?;

    let mut node_to_ref = prev_cdp_map.unwrap_or_default();
    let mut renderer_refs = prev_renderer_map.unwrap_or_default();
    let nodes: HashMap<String, RefEntry> = result
        .snapshot
        .refs
        .iter()
        .map(|found| {
            let called = match found.name.is_empty() {
                true => format!("the {} {}", found.role, found.id),
                false => format!("the {} \"{}\"", found.role, found.name),
            };
            let target = if let Some((ref frame_id, node_id)) = found.renderer_ref {
                renderer_refs.insert((frame_id.clone(), node_id), found.id.clone());
                RefTarget::Renderer {
                    frame_id: frame_id.clone(),
                    node_id,
                    frame_offset: found.frame_offset,
                }
            } else {
                node_to_ref.insert(found.node, found.id.clone());
                RefTarget::Cdp {
                    node: found.node,
                    child_session: found.session_id.clone(),
                }
            };
            (found.id.clone(), RefEntry { called, target })
        })
        .collect();
    let full_text = result.snapshot.text;
    let body = if diff {
        if let Some(ref prev) = prev_text {
            snapshot::diff_snapshots(prev, &full_text)
        } else {
            full_text.clone()
        }
    } else {
        full_text.clone()
    };
    let heading = format!("{}\n{}", result.title, result.url);
    cx.update(|cx| {
        if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
            agent.refs.insert(
                tab,
                TabRefs {
                    document: result.document,
                    nodes,
                    node_to_ref,
                    renderer_refs,
                    next_ref: result.next_ref,
                    last_text: full_text,
                    cached_epoch: if used_renderer { cached_epoch } else { 0 },
                    cached_key: if used_renderer && cached_epoch > 0 {
                        Some(cache_key)
                    } else {
                        None
                    },
                    cached_heading: heading.clone(),
                },
            );
        }
    });
    let mut text = format!("{heading}\n\n{body}");
    if let Some(ref dlg) = result.dialog {
        let kind = dlg["type"].as_str().unwrap_or("dialog");
        let msg = dlg["message"].as_str().unwrap_or_default();
        text.push_str(&format!(
            "\n\n[Open {kind} dialog: {msg:?} — call `dialog` to accept or dismiss it.]"
        ));
    }
    let mut out = json!({
        "text": text,
        "tab": tab_name(tab),
        "refs": result.snapshot.refs.len(),
    });
    if let Some(dialog) = result.dialog {
        out["dialog"] = dialog;
    }
    Ok(out)
}

struct ElementTarget {
    tab: u64,
    target: String,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    webview: Entity<Webview>,
    document: String,
    ref_target: RefTarget,
    called: String,
    ref_name: String,
}

/// Resolves a call's `ref` from `TabRefs` without a DevTools round-trip.
/// Callers verify `document` inside their own single `off_main` closure.
async fn element(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<ElementTarget, Error> {
    let name = params
        .get("ref")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`ref` is a ref from `snapshot`, such as e12.",
            )
        })?
        .trim_start_matches('@')
        .to_string();
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let known = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection)?;
        let refs = agent.refs.get(&tab)?;
        let entry = refs.nodes.get(&name)?;
        Some((
            refs.document.clone(),
            entry.target.clone(),
            entry.called.clone(),
        ))
    });
    let Some((document, ref_target, called)) = known else {
        return Err(Error::new(
            code::STALE_REF,
            format!("There is no ref {name} from your latest snapshot of this tab. Take a snapshot first."),
        ));
    };
    Ok(ElementTarget {
        tab,
        target: ph.target,
        ffi: ph.ffi,
        bridge: ph.bridge,
        webview: ph.webview,
        document,
        ref_target,
        called,
        ref_name: name,
    })
}

async fn click(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let el = element(connection, params, cx).await?;
    let tab = el.tab;
    let name = el.called;
    let bridge = Arc::clone(&el.bridge);
    let button = match params.get("button").and_then(Value::as_str) {
        Some("right") => "right",
        Some("middle") => "middle",
        _ => "left",
    };
    let double = params
        .get("double")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = params
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let live = acting_on(connection, tab, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&el.target, el.ffi, &live)?;
        check_document(&page, &el.document, &el.ref_name)?;
        match el.ref_target {
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            } => page
                .click_renderer_node(
                    &el.bridge,
                    &frame_id,
                    node_id,
                    frame_offset,
                    button,
                    double,
                    force,
                )
                .map_err(trouble),
            RefTarget::Cdp {
                node,
                child_session,
            } => page
                .click_node_in(child_session.as_deref(), node, button, double, force)
                .map_err(trouble),
        }
    })
    .await;
    let (x, y, went) = forget_if_stale(connection, tab, outcome, cx)?;
    bridge.bump_dirty();
    points(connection, (x, y), true, cx);
    let text = match went {
        Some(to) => format!("Clicked {name}. The page went to {to}. Take a new snapshot."),
        None => format!("Clicked {name}. Take a new snapshot to see what changed."),
    };
    with_optional_snapshot(connection, tab, params, text, cx).await
}

async fn type_text(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`text` is what to type."))?
        .to_string();
    let clear = params
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let submit = params
        .get("submit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (tab, target, ffi, bridge, doc_check, ref_target, name) = match params.get("ref") {
        Some(_) => {
            let el = element(connection, params, cx).await?;
            (
                el.tab,
                el.target,
                el.ffi,
                el.bridge,
                Some((el.document, el.ref_name)),
                Some(el.ref_target),
                el.called,
            )
        }
        None => {
            let ph = page_of(connection, params, cx).await?;
            (
                ph.tab,
                ph.target,
                ph.ffi,
                ph.bridge,
                None,
                None,
                "what has the keyboard".to_string(),
            )
        }
    };
    let bridge_after = Arc::clone(&bridge);
    let live = acting_on(connection, tab, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&target, ffi, &live)?;
        if let Some((ref doc, ref rname)) = doc_check {
            check_document(&page, doc, rname)?;
        }
        match ref_target {
            Some(RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            }) => page
                .type_renderer_node(
                    &bridge,
                    &frame_id,
                    node_id,
                    frame_offset,
                    &text,
                    clear,
                    submit,
                )
                .map_err(trouble),
            Some(RefTarget::Cdp {
                node,
                child_session,
            }) => page
                .type_into_in(child_session.as_deref(), Some(node), &text, clear, submit)
                .map_err(trouble),
            None => page
                .type_into_in(None, None, &text, clear, submit)
                .map_err(trouble),
        }
    })
    .await;
    let (at, went) = forget_if_stale(connection, tab, outcome, cx)?;
    bridge_after.bump_dirty();
    if let Some(at) = at {
        points(connection, at, false, cx);
    }
    let then = if submit { ", and pressed Enter" } else { "" };
    let went = went.map_or(String::new(), |to| format!(" The page went to {to}."));
    let msg = format!("Typed into {name}{then}.{went}");
    with_optional_snapshot(connection, tab, params, msg, cx).await
}

fn parse_press_params(params: &Value) -> Result<(String, Vec<String>, String), Error> {
    let raw_key = params
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`key` is the key to press, such as Enter.",
            )
        })?;
    let raw_modifiers: Vec<String> = params
        .get("modifiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let action = match params.get("action") {
        None | Some(Value::Null) => "press".to_string(),
        Some(Value::String(s)) if matches!(s.as_str(), "press" | "down" | "up") => s.clone(),
        Some(other) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!("{other} is not valid for `action`. Use \"press\", \"down\", or \"up\"."),
            ))
        }
    };
    let (key, modifiers) = parse_key_combo(raw_key, &raw_modifiers);
    if is_browser_shortcut(&key, &modifiers) {
        return Err(Error::new(
            code::REFUSED,
            "That is one of the browser's own shortcuts, not a key for the page, so it was \
             not pressed. Command (meta) is never sent. Use the tools instead: `open`, \
             `navigate` and `close_tab`.",
        ));
    }
    Ok((key, modifiers, action))
}

async fn press(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (key, modifiers, action) = parse_press_params(params)?;
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let bridge = ph.bridge;
    let live = acting_on(connection, tab, cx)?;
    let pressed = key.clone();
    let action_label = action.clone();
    let went = off_main(cx, move || {
        let page = attach_to_act(&ph.target, ph.ffi, &live)?;
        let before = match page.cached_loader_id() {
            Some(id) => id,
            None => page.document().map_err(failed)?,
        };
        let before_nav_seq = page.nav_seq();
        page.press_action(&key, &modifiers, &action)
            .map_err(trouble)?;
        Ok(page.settle_after_action(&before, before_nav_seq, FOLLOW))
    })
    .await?;
    bridge.bump_dirty();
    let went = went.map_or(String::new(), |to| format!(" The page went to {to}."));
    let verb = match action_label.as_str() {
        "down" => "Held down",
        "up" => "Released",
        _ => "Pressed",
    };
    let msg = format!("{verb} {pressed}.{went}");
    with_optional_snapshot(connection, tab, params, msg, cx).await
}

/// Whether a key and what is held with it are the browser's to act on, not
/// the page's: anything with Command, which on a Mac is every browser
/// shortcut (new tab, Settings, History, closing the window), and Control
/// with Tab or a number, which change tab and space.
fn is_browser_shortcut(key: &str, modifiers: &[String]) -> bool {
    let held = |name: &str| {
        modifiers
            .iter()
            .any(|modifier| modifier.eq_ignore_ascii_case(name))
    };
    let command = held("meta") || held("command") || held("cmd");
    let control = held("control") || held("ctrl");
    let switches = key.eq_ignore_ascii_case("tab")
        || (key.len() == 1 && key.bytes().all(|byte| byte.is_ascii_digit()));
    command || (control && switches)
}

async fn scroll(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    if params.get("ref").is_some() {
        let el = element(connection, params, cx).await?;
        let tab = el.tab;
        let name = el.called;
        let bridge = Arc::clone(&el.bridge);
        let live = acting_on(connection, tab, cx)?;
        if let Some(direction) = params.get("direction").and_then(Value::as_str) {
            let amount = params.get("amount").and_then(Value::as_f64).unwrap_or(600.);
            let (dx, dy) = match direction {
                "up" => (0., -amount),
                "left" => (-amount, 0.),
                "right" => (amount, 0.),
                _ => (0., amount),
            };
            let outcome = off_main(cx, move || {
                let page = attach_to_act(&el.target, el.ffi, &live)?;
                check_document(&page, &el.document, &el.ref_name)?;
                let at = match el.ref_target {
                    RefTarget::Renderer {
                        frame_id,
                        node_id,
                        frame_offset,
                    } => {
                        let (x, y) = page
                            .renderer_node_center(&el.bridge, &frame_id, node_id)
                            .map_err(trouble)?;
                        (x + frame_offset.0, y + frame_offset.1)
                    }
                    RefTarget::Cdp {
                        node,
                        child_session,
                    } => page
                        .middle_of_in(child_session.as_deref(), node)
                        .map_err(trouble)?,
                };
                page.scroll_at(at, dx, dy).map_err(trouble)?;
                Ok(at)
            })
            .await;
            let at = forget_if_stale(connection, tab, outcome, cx)?;
            points(connection, at, false, cx);
            bridge.bump_dirty();
            let msg = format!("Scrolled {name} {direction} by {amount} pixels.");
            return with_optional_snapshot(connection, tab, params, msg, cx).await;
        }
        let outcome = off_main(cx, move || {
            let page = attach_to_act(&el.target, el.ffi, &live)?;
            check_document(&page, &el.document, &el.ref_name)?;
            match el.ref_target {
                RefTarget::Renderer {
                    frame_id, node_id, ..
                } => page
                    .scroll_renderer_node(&el.bridge, &frame_id, node_id)
                    .map_err(trouble),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page
                    .scroll_to_in(child_session.as_deref(), node)
                    .map_err(trouble),
            }
        })
        .await;
        forget_if_stale(connection, tab, outcome, cx)?;
        bridge.bump_dirty();
        let msg = format!("Scrolled to {name}.");
        return with_optional_snapshot(connection, tab, params, msg, cx).await;
    }
    let amount = params.get("amount").and_then(Value::as_f64).unwrap_or(600.);
    let direction = params
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("down");
    let (dx, dy) = match direction {
        "up" => (0., -amount),
        "left" => (-amount, 0.),
        "right" => (amount, 0.),
        _ => (0., amount),
    };
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let bridge = ph.bridge;
    let live = acting_on(connection, tab, cx)?;
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .scroll_by(dx, dy)
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    let msg = format!("Scrolled {direction} by {amount} pixels.");
    with_optional_snapshot(connection, tab, params, msg, cx).await
}

async fn select(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let wanted: Vec<String> = params
        .get("values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if wanted.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`values` lists the options to choose, by value or label.",
        ));
    }
    let el = element(connection, params, cx).await?;
    let tab = el.tab;
    let name = el.called;
    let bridge = Arc::clone(&el.bridge);
    let live = acting_on(connection, tab, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&el.target, el.ffi, &live)?;
        check_document(&page, &el.document, &el.ref_name)?;
        match el.ref_target {
            RefTarget::Renderer {
                frame_id, node_id, ..
            } => page
                .select_renderer_node(&el.bridge, &frame_id, node_id, &wanted)
                .map_err(trouble),
            RefTarget::Cdp {
                node,
                child_session,
            } => page
                .select_in(child_session.as_deref(), node, &wanted)
                .map_err(trouble),
        }
    })
    .await;
    let chosen = forget_if_stale(connection, tab, outcome, cx)?;
    bridge.bump_dirty();
    let msg = format!("Chose {} in {name}.", chosen.join(", "));
    with_optional_snapshot(connection, tab, params, msg, cx).await
}

async fn hover(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let el = element(connection, params, cx).await?;
    let tab = el.tab;
    let name = el.called;
    let live = acting_on(connection, tab, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&el.target, el.ffi, &live)?;
        check_document(&page, &el.document, &el.ref_name)?;
        match el.ref_target {
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            } => page
                .hover_renderer_node(&el.bridge, &frame_id, node_id, frame_offset)
                .map_err(trouble),
            RefTarget::Cdp {
                node,
                child_session,
            } => page
                .hover_node_in(child_session.as_deref(), node)
                .map_err(trouble),
        }
    })
    .await;
    let at = forget_if_stale(connection, tab, outcome, cx)?;
    points(connection, at, false, cx);
    Ok(json!({ "text": format!("The pointer is over {name}.") }))
}

async fn wait(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let what = match params.get("for").and_then(Value::as_str) {
        Some("load") => Wait::Load,
        Some("text") => Wait::Text,
        Some("url") => Wait::Url,
        Some("selector") => Wait::Selector,
        Some("networkidle") => Wait::NetworkIdle,
        _ => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`for` is load, text, url, selector or networkidle.",
            ))
        }
    };
    let value = params
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if value.is_empty() && !matches!(what, Wait::Load | Wait::NetworkIdle) {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`value` is the text, url fragment or CSS selector to wait for.",
        ));
    }
    let timeout = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000);
    let timeout = Duration::from_millis(timeout.min(60_000));
    let ph = page_of(connection, params, cx).await?;
    let live = acting_on(connection, ph.tab, cx)?;
    let came = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .wait(what, &value, timeout)
            .map_err(failed)
    })
    .await?;
    let text = match came {
        true => "It happened.",
        false => "It did not happen in time.",
    };
    Ok(json!({ "text": text, "happened": came }))
}

async fn screenshot(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let full_page = params
        .get("full_page")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let format = match params.get("format").and_then(Value::as_str) {
        None | Some("jpeg") => "jpeg".to_string(),
        Some("png") => "png".to_string(),
        Some(_) => return Err(Error::new(code::BAD_REQUEST, "`format` is jpeg or png.")),
    };
    let quality = params
        .get("quality")
        .and_then(Value::as_u64)
        .unwrap_or(80)
        .clamp(1, 100) as u8;
    let scale_css = match params.get("scale").and_then(Value::as_str) {
        None | Some("css") => true,
        Some("device") => false,
        Some(_) => return Err(Error::new(code::BAD_REQUEST, "`scale` is css or device.")),
    };
    let path = params
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let opts = ScreenshotOptions {
        format,
        quality,
        scale_css,
        full_page,
        path,
    };
    let (tab, target, ffi, webview, doc_check, ref_target) = match params.get("ref") {
        Some(_) => {
            let el = element(connection, params, cx).await?;
            (
                el.tab,
                el.target,
                el.ffi,
                el.webview,
                Some((el.document, el.ref_name)),
                Some(el.ref_target),
            )
        }
        None => {
            let ph = page_of(connection, params, cx).await?;
            (ph.tab, ph.target, ph.ffi, ph.webview, None, None)
        }
    };

    // Fast path: zero-copy OSR IOSurface capture (<5-10ms, zero CDP round-trip).
    if ref_target.is_none() && !full_page {
        let mut handle = cx.update(|cx| webview.read(cx).capture_osr_frame());
        if handle.is_none() && cx.update(|cx| !webview.read(cx).is_windowed()) {
            cx.update(|cx| webview.read(cx).pulse_osr_frame());
            cx.background_executor()
                .timer(Duration::from_millis(25))
                .await;
            handle = cx.update(|cx| webview.read(cx).capture_osr_frame());
        }
        if let Some(handle) = handle {
            let format_jpeg = opts.format != "png";
            let quality = opts.quality;
            let scale_css = opts.scale_css;
            let save_path = opts.path.clone();
            let live = acting_on(connection, tab, cx)?;
            let (data, saved_path, mime, byte_len) = off_main(cx, move || {
                live.check()?;
                let captured = handle
                    .encode(scale_css, format_jpeg, quality)
                    .map_err(failed)?;
                let byte_len = captured.bytes.len();
                if let Some(ref dest) = save_path {
                    std::fs::write(dest, &captured.bytes).map_err(|e| {
                        failed(format!("Could not write screenshot to {dest}: {e}"))
                    })?;
                    Ok((None, Some(dest.clone()), captured.mime, byte_len))
                } else {
                    let data = base64::engine::general_purpose::STANDARD.encode(&captured.bytes);
                    Ok((Some(data), None, captured.mime, byte_len))
                }
            })
            .await?;
            if let Some(data) = data {
                return Ok(json!({
                    "text": format!("A picture of {}.", tab_name(tab)),
                    "image": { "data": data, "mime": mime },
                    "bytes": byte_len,
                }));
            } else if let Some(path) = saved_path {
                return Ok(json!({
                    "text": format!("Saved screenshot to {path} ({byte_len} bytes)."),
                    "path": path,
                    "mime": mime,
                    "bytes": byte_len,
                }));
            }
        }
    }

    let renderer_bridge = matches!(ref_target, Some(RefTarget::Renderer { .. }))
        .then(|| cx.update(|cx| webview.read(cx).renderer_bridge()));
    let live = acting_on(connection, tab, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&target, ffi, &live)?;
        if let Some((ref doc, ref rname)) = doc_check {
            check_document(&page, doc, rname)?;
        }
        match ref_target {
            Some(RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            }) => {
                let bridge = renderer_bridge.ok_or_else(|| {
                    failed("Renderer bridge is unavailable for element screenshot.".into())
                })?;
                page.screenshot_renderer_node(&bridge, &frame_id, node_id, frame_offset, &opts)
                    .map_err(trouble)
            }
            Some(RefTarget::Cdp { node, .. }) => {
                page.screenshot_with(Some(node), &opts).map_err(trouble)
            }
            None => page.screenshot_with(None, &opts).map_err(trouble),
        }
    })
    .await;
    let out = forget_if_stale(connection, tab, outcome, cx)?;
    if let Some(data) = out.data {
        Ok(json!({
            "text": format!("A picture of {}.", tab_name(tab)),
            "image": { "data": data, "mime": out.mime },
            "bytes": out.bytes,
        }))
    } else if let Some(path) = out.path {
        Ok(json!({
            "text": format!("Saved screenshot to {path} ({} bytes).", out.bytes),
            "path": path,
            "mime": out.mime,
            "bytes": out.bytes,
        }))
    } else {
        Err(failed("Chromium gave no picture".into()))
    }
}

fn parse_eval_params(params: &Value) -> Result<(String, Duration), Error> {
    let expression = params
        .get("expression")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`expression` is the JavaScript expression to evaluate.",
            )
        })?
        .to_string();
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000)
        .clamp(100, 60_000);
    Ok((expression, Duration::from_millis(timeout_ms)))
}

async fn eval_js(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (expression, timeout) = parse_eval_params(params)?;
    let ph = page_of(connection, params, cx).await?;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cx)?;
    let val = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .eval(&expression, timeout)
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    let text = match &val {
        Value::Null => "null".to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    Ok(json!({ "text": text, "value": val }))
}

#[derive(Debug)]
struct FetchParams {
    url: String,
    method: String,
    headers: Value,
    body: Option<String>,
    save_as: Option<String>,
}

fn parse_fetch_params(params: &Value) -> Result<FetchParams, Error> {
    let url = params
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`url` is the URL to fetch."))?
        .to_string();
    let method = params
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_string();
    let headers = params.get("headers").cloned().unwrap_or_else(|| json!({}));
    let body = params
        .get("body")
        .and_then(Value::as_str)
        .map(str::to_string);
    let save_as = params
        .get("save_as")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(FetchParams {
        url,
        method,
        headers,
        body,
        save_as,
    })
}

async fn fetch_url(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let FetchParams {
        url,
        method,
        headers,
        body,
        save_as,
    } = parse_fetch_params(params)?;

    let ph = page_of(connection, params, cx).await?;
    let live = acting_on(connection, ph.tab, cx)?;
    let mut result = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .fetch(&url, &method, &headers, body.as_deref(), save_as.as_deref())
            .map_err(trouble)
    })
    .await?;

    let status = result["status"].as_u64().unwrap_or(0);
    let res_url = result["url"].as_str().unwrap_or_default();
    let text = if let Some(path) = result["path"].as_str() {
        let bytes = result["bytes"].as_u64().unwrap_or(0);
        format!("HTTP {status} {res_url} — saved {bytes} bytes to {path}.")
    } else {
        let body_str = result["body"].as_str().unwrap_or_default();
        let preview: String = body_str.chars().take(60_000).collect();
        format!("HTTP {status} {res_url}\n\n{preview}")
    };
    if let Some(obj) = result.as_object_mut() {
        obj.insert("text".to_string(), Value::String(text));
    }
    Ok(result)
}

fn parse_log_params(params: &Value) -> (bool, usize) {
    let clear = params
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    (clear, limit)
}

async fn console_tool(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (clear, limit) = parse_log_params(params);
    let ph = page_of(connection, params, cx).await?;
    let _live = acting_on(connection, ph.tab, cx)?;
    let raw = cx.update(|cx| ph.webview.read(cx).console_logs(clear, limit));
    let entries: Vec<Value> = raw
        .into_iter()
        .map(|e| {
            json!({
                "type": e.level,
                "text": e.text,
                "source": e.source,
                "line": e.line,
                "timestamp": e.timestamp,
            })
        })
        .collect();
    let text = if entries.is_empty() {
        "No console messages.".to_string()
    } else {
        entries
            .iter()
            .map(|e| {
                let kind = e["type"].as_str().unwrap_or("log");
                let msg = e["text"].as_str().unwrap_or_default();
                format!("[{kind}] {msg}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(json!({ "text": text, "entries": entries }))
}

async fn network_tool(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (clear, limit) = parse_log_params(params);
    let ph = page_of(connection, params, cx).await?;
    let live = acting_on(connection, ph.tab, cx)?;
    let entries = off_main(cx, move || {
        Ok(attach_to_act(&ph.target, ph.ffi, &live)?.network_logs(clear, limit))
    })
    .await?;
    let text = if entries.is_empty() {
        "No network requests.".to_string()
    } else {
        entries
            .iter()
            .map(|e| {
                let method = e["method"].as_str().unwrap_or("GET");
                let url = e["url"].as_str().unwrap_or_default();
                if let Some(status) = e["status"].as_u64() {
                    format!("{method} {status} {url}")
                } else if let Some(err) = e["error"].as_str() {
                    format!("{method} ERR({err}) {url}")
                } else {
                    format!("{method} - {url}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(json!({ "text": text, "entries": entries }))
}

fn parse_dialog_params(params: &Value) -> (bool, Option<String>) {
    let accept = params
        .get("accept")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let prompt_text = params
        .get("prompt_text")
        .and_then(Value::as_str)
        .map(str::to_string);
    (accept, prompt_text)
}

async fn dialog_tool(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (accept, prompt_text) = parse_dialog_params(params);
    let ph = page_of(connection, params, cx).await?;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cx)?;
    let info = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .handle_dialog(accept, prompt_text.as_deref())
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    let text = if accept {
        "Accepted the dialog."
    } else {
        "Dismissed the dialog."
    };
    Ok(json!({ "text": text, "dialog": info }))
}

fn parse_paste_params(params: &Value) -> Result<(String, Option<String>), Error> {
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`text` is what to paste."))?
        .to_string();
    let html = params
        .get("html")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok((text, html))
}

async fn paste(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let (text, html) = parse_paste_params(params)?;
    let ph = page_of(connection, params, cx).await?;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cx)?;
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .paste(&text, html.as_deref())
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    Ok(json!({ "text": "Pasted." }))
}

fn parse_upload_files(params: &Value) -> Result<Vec<String>, Error> {
    let arr = params
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`files` must be an array of local file paths (or [] to clear).",
            )
        })?;
    let mut resolved = Vec::with_capacity(arr.len());
    for entry in arr {
        let raw = entry
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "`files` entries must be non-empty file path strings.",
                )
            })?;
        let canon = std::fs::canonicalize(raw).map_err(|e| {
            Error::new(
                code::BAD_REQUEST,
                format!("File {raw:?} does not exist or cannot be accessed: {e}"),
            )
        })?;
        if !canon.is_file() {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!("Path {raw:?} is not a regular file."),
            ));
        }
        resolved.push(canon.to_string_lossy().into_owned());
    }
    Ok(resolved)
}

async fn upload(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let files = parse_upload_files(params)?;
    let count = files.len();
    if params.get("ref").is_some() {
        let el = element(connection, params, cx).await?;
        let tab = el.tab;
        let name = el.called;
        let bridge = Arc::clone(&el.bridge);
        let live = acting_on(connection, tab, cx)?;
        let outcome = off_main(cx, move || {
            let page = attach_to_act(&el.target, el.ffi, &live)?;
            check_document(&page, &el.document, &el.ref_name)?;
            match el.ref_target {
                RefTarget::Renderer {
                    frame_id, node_id, ..
                } => page
                    .upload_files_to_renderer_node(&el.bridge, &frame_id, node_id, &files)
                    .map_err(trouble),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page
                    .upload_files_to_node(child_session.as_deref(), node, &files)
                    .map_err(trouble),
            }
        })
        .await;
        forget_if_stale(connection, tab, outcome, cx)?;
        bridge.bump_dirty();
        let msg = if count == 0 {
            format!("Cleared files on {name}.")
        } else {
            format!(
                "Uploaded {count} file{} to {name}.",
                if count == 1 { "" } else { "s" }
            )
        };
        with_optional_snapshot(connection, tab, params, msg, cx).await
    } else {
        let ph = page_of(connection, params, cx).await?;
        let tab = ph.tab;
        let bridge = ph.bridge;
        let live = acting_on(connection, tab, cx)?;
        off_main(cx, move || {
            attach_to_act(&ph.target, ph.ffi, &live)?
                .upload_files_to_last_chooser(&files)
                .map_err(trouble)
        })
        .await?;
        bridge.bump_dirty();
        let msg = if count == 0 {
            "Cleared files on the intercepted file chooser.".to_string()
        } else {
            format!(
                "Uploaded {count} file{} to the intercepted file chooser.",
                if count == 1 { "" } else { "s" }
            )
        };
        with_optional_snapshot(connection, tab, params, msg, cx).await
    }
}

fn downloads_tool(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    acting(connection, cx)?;
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 200) as usize;
    let active_only = params
        .get("active_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (items, active_count, lines) = cx.update(|cx| {
        let downloads = crate::downloads::Downloads::global(cx);
        let list = downloads.read(cx).list();
        let active_count = list
            .items()
            .iter()
            .filter(|item| !item.private && item.is_active())
            .count();
        let mut items = Vec::new();
        let mut lines = Vec::new();
        for item in list
            .items()
            .iter()
            .filter(|item| !item.private && (!active_only || item.is_active()))
            .take(limit)
        {
            let name = item.name();
            let path = item.path.to_string_lossy().into_owned();
            let state = crate::downloads::state_name(item.state);
            lines.push(format!("- [{}] {} ({}, {})", item.key, name, state, path));
            items.push(json!({
                "key": item.key,
                "name": name,
                "url": item.url,
                "path": path,
                "state": state,
                "received": item.received,
                "total": item.total,
                "speed": item.speed,
            }));
        }
        (items, active_count, lines)
    });

    let text = if lines.is_empty() {
        "No downloads.".to_string()
    } else {
        lines.join("\n")
    };
    Ok(json!({
        "downloads": items,
        "count": items.len(),
        "active": active_count,
        "text": text,
    }))
}

fn validate_save_as_path(raw: &str) -> Result<PathBuf, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`save_as` must be a non-empty file or directory path.",
        ));
    }
    let path = Path::new(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`save_as` must not contain parent directory (`..`) segments.",
        ));
    }
    Ok(path.to_path_buf())
}

fn parse_wait_for_download_params(
    params: &Value,
) -> Result<(Duration, Option<u64>, Option<PathBuf>), Error> {
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000)
        .clamp(100, 110_000);
    let since_key = match params.get("since_key") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`since_key` must be a non-negative integer.",
            )
        })?),
    };
    let save_as = match params.get("save_as") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(validate_save_as_path(s)?),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`save_as` must be a file or directory path string.",
            ))
        }
    };
    Ok((Duration::from_millis(timeout_ms), since_key, save_as))
}

async fn wait_for_download(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (timeout, since_key, save_as) = parse_wait_for_download_params(params)?;
    if let Some(ref dest) = save_as {
        let ph = page_of(connection, params, cx).await?;
        let _live = acting_on(connection, ph.tab, cx)?;
        cx.update(|cx| ph.webview.read(cx).set_next_download_path(dest));
    }

    let (baseline_max, active_keys) = cx.update(|cx| {
        let downloads = crate::downloads::Downloads::global(cx);
        let list = downloads.read(cx).list();
        let max_key = list.max_key();
        let active: HashSet<u64> = list
            .items()
            .iter()
            .filter(|item| !item.private && item.is_active())
            .map(|item| item.key)
            .collect();
        (max_key, active)
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        acting(connection, cx)?;
        let found = cx.update(|cx| {
            let downloads = crate::downloads::Downloads::global(cx);
            let list = downloads.read(cx).list();
            for item in list.items() {
                if item.private {
                    continue;
                }
                let matches = match since_key {
                    Some(since) => item.key > since,
                    None => {
                        baseline_max.is_none_or(|max| item.key > max)
                            || active_keys.contains(&item.key)
                    }
                };
                if !matches {
                    continue;
                }
                match item.state {
                    DownloadState::Complete => {
                        let name = item.name();
                        let path = item.path.to_string_lossy().into_owned();
                        return Some(Ok(json!({
                            "key": item.key,
                            "name": name,
                            "url": item.url,
                            "path": path,
                            "state": "complete",
                            "received": item.received,
                            "total": item.total,
                            "text": format!("Downloaded {name} to {path} ({} bytes).", item.received),
                        })));
                    }
                    DownloadState::Failed => {
                        return Some(Err(failed(format!("Download failed: {}.", item.name()))));
                    }
                    DownloadState::Cancelled => {
                        return Some(Err(failed(format!("Download cancelled: {}.", item.name()))));
                    }
                    DownloadState::InProgress | DownloadState::Paused => {}
                }
            }
            None
        });

        if let Some(outcome) = found {
            return outcome;
        }
        if std::time::Instant::now() >= deadline {
            return Err(failed("Timed out waiting for download.".into()));
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
}

#[derive(Debug, PartialEq)]
struct MouseParams {
    action: String,
    x: f64,
    y: f64,
    button: String,
    double: bool,
    delta_x: f64,
    delta_y: f64,
    modifiers: Vec<String>,
}

fn parse_mouse_params(params: &Value) -> Result<MouseParams, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "click" | "move" | "down" | "up" | "wheel"))
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`action` must be one of: click, move, down, up, wheel.",
            )
        })?
        .to_string();
    let x = params
        .get("x")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`x` must be a finite number."))?;
    let y = params
        .get("y")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`y` must be a finite number."))?;
    let button = match params.get("button") {
        None | Some(Value::Null) => "left".to_string(),
        Some(Value::String(s)) if matches!(s.as_str(), "left" | "right" | "middle") => s.clone(),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`button` must be left, right, or middle.",
            ))
        }
    };
    let double = params
        .get("double")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delta_x = match params.get("delta_x") {
        None | Some(Value::Null) => 0.0,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| Error::new(code::BAD_REQUEST, "`delta_x` must be a finite number."))?,
    };
    let delta_y = match params.get("delta_y") {
        None | Some(Value::Null) => 0.0,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| Error::new(code::BAD_REQUEST, "`delta_y` must be a finite number."))?,
    };
    let modifiers: Vec<String> = params
        .get("modifiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    Ok(MouseParams {
        action,
        x,
        y,
        button,
        double,
        delta_x,
        delta_y,
        modifiers,
    })
}

async fn mouse_tool(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let mp = parse_mouse_params(params)?;
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let bridge = ph.bridge;
    let live = acting_on(connection, tab, cx)?;
    let action_label = mp.action.clone();
    let at = (mp.x, mp.y);
    points(
        connection,
        at,
        mp.action == "click" || mp.action == "down",
        cx,
    );
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .mouse_action(
                &mp.action,
                at,
                &mp.button,
                mp.double,
                (mp.delta_x, mp.delta_y),
                &mp.modifiers,
            )
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    let msg = format!("Mouse {action_label} at ({:.0}, {:.0}).", at.0, at.1);
    with_optional_snapshot(connection, tab, params, msg, cx).await
}

#[derive(Debug, PartialEq)]
enum DragEndpoint {
    Ref(String),
    Coords(f64, f64),
}

#[derive(Debug, PartialEq)]
struct DragParams {
    source: DragEndpoint,
    target: DragEndpoint,
    steps: usize,
}

fn parse_drag_endpoint(
    params: &Value,
    ref_key: &str,
    x_key: &str,
    y_key: &str,
) -> Result<DragEndpoint, Error> {
    if let Some(name) = params
        .get(ref_key)
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches('@'))
        .filter(|s| !s.is_empty())
    {
        return Ok(DragEndpoint::Ref(name.to_string()));
    }
    let x = params
        .get(x_key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let y = params
        .get(y_key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    match (x, y) {
        (Some(x), Some(y)) => Ok(DragEndpoint::Coords(x, y)),
        _ => Err(Error::new(
            code::BAD_REQUEST,
            format!("Provide either `{ref_key}` or finite `{x_key}` and `{y_key}`."),
        )),
    }
}

fn parse_drag_and_drop_params(params: &Value) -> Result<DragParams, Error> {
    let source = parse_drag_endpoint(params, "source_ref", "source_x", "source_y")?;
    let target = parse_drag_endpoint(params, "target_ref", "target_x", "target_y")?;
    let steps = params
        .get("steps")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .clamp(1, 50) as usize;
    Ok(DragParams {
        source,
        target,
        steps,
    })
}

fn lookup_ref_target(
    connection: u64,
    tab: u64,
    ref_name: &str,
    cx: &mut AsyncApp,
) -> Result<(String, RefTarget), Error> {
    let known = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection)?;
        let refs = agent.refs.get(&tab)?;
        let entry = refs.nodes.get(ref_name)?;
        Some((refs.document.clone(), entry.target.clone()))
    });
    known.ok_or_else(|| {
        Error::new(
            code::STALE_REF,
            format!("There is no ref {ref_name} from your latest snapshot of this tab. Take a snapshot first."),
        )
    })
}

enum ResolvedDragEndpoint {
    Ref {
        document: String,
        ref_name: String,
        target: RefTarget,
    },
    Coords(f64, f64),
}

fn resolve_drag_point(
    page: &Page,
    bridge: &RendererBridge,
    endpoint: &ResolvedDragEndpoint,
) -> Result<(f64, f64), Error> {
    match endpoint {
        ResolvedDragEndpoint::Coords(x, y) => Ok((*x, *y)),
        ResolvedDragEndpoint::Ref {
            document,
            ref_name,
            target,
        } => {
            check_document(page, document, ref_name)?;
            match target {
                RefTarget::Renderer {
                    frame_id,
                    node_id,
                    frame_offset,
                } => {
                    let (x, y) = page
                        .renderer_node_center(bridge, frame_id, *node_id)
                        .map_err(trouble)?;
                    Ok((x + frame_offset.0, y + frame_offset.1))
                }
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page
                    .middle_of_in(child_session.as_deref(), *node)
                    .map_err(trouble),
            }
        }
    }
}

async fn drag_and_drop_tool(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let dp = parse_drag_and_drop_params(params)?;
    let ph = page_of(connection, params, cx).await?;
    let tab = ph.tab;
    let bridge = Arc::clone(&ph.bridge);

    let source = match dp.source {
        DragEndpoint::Ref(ref_name) => {
            let (document, target) = lookup_ref_target(connection, tab, &ref_name, cx)?;
            ResolvedDragEndpoint::Ref {
                document,
                ref_name,
                target,
            }
        }
        DragEndpoint::Coords(x, y) => ResolvedDragEndpoint::Coords(x, y),
    };
    let target = match dp.target {
        DragEndpoint::Ref(ref_name) => {
            let (document, target) = lookup_ref_target(connection, tab, &ref_name, cx)?;
            ResolvedDragEndpoint::Ref {
                document,
                ref_name,
                target,
            }
        }
        DragEndpoint::Coords(x, y) => ResolvedDragEndpoint::Coords(x, y),
    };

    let live = acting_on(connection, tab, cx)?;
    let (start, end) = match (&source, &target) {
        (ResolvedDragEndpoint::Coords(sx, sy), ResolvedDragEndpoint::Coords(tx, ty)) => {
            ((*sx, *sy), (*tx, *ty))
        }
        _ => {
            let target_id = ph.target.clone();
            let ffi = ph.ffi.clone();
            let bridge_bg = Arc::clone(&ph.bridge);
            let live_bg = live.clone();
            let outcome = off_main(cx, move || {
                let page = attach_to_act(&target_id, ffi, &live_bg)?;
                let start = resolve_drag_point(&page, &bridge_bg, &source)?;
                let end = resolve_drag_point(&page, &bridge_bg, &target)?;
                Ok((start, end))
            })
            .await;
            forget_if_stale(connection, tab, outcome, cx)?
        }
    };

    points(connection, start, true, cx);
    let steps = dp.steps;
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .drag_and_drop(start, end, steps)
            .map_err(trouble)
    })
    .await?;
    points(connection, end, false, cx);
    bridge.bump_dirty();
    let msg = format!(
        "Dragged from ({:.0}, {:.0}) to ({:.0}, {:.0}).",
        start.0, start.1, end.0, end.1
    );
    with_optional_snapshot(connection, tab, params, msg, cx).await
}

fn parse_hand_off_reason(params: &Value) -> Result<String, Error> {
    params
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`reason` explains why the person should take over.",
            )
        })
        .map(str::to_string)
}

async fn hand_off(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let reason = parse_hand_off_reason(params)?;
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    window
        .update(cx, |this, win, cx| {
            this.agent_handoff(space_id, reason, win, cx)
        })
        .map_err(|_| no_window())?;
    Ok(json!({
        "text": "Handed off to the person. Call `wait_for_control` or wait until they press Hand back.",
    }))
}

fn parse_wait_for_control_timeout(params: &Value) -> Duration {
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(300_000)
        .clamp(1_000, 600_000);
    Duration::from_millis(timeout_ms)
}

async fn wait_for_control(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let deadline = std::time::Instant::now() + parse_wait_for_control_timeout(params);
    loop {
        cx.update(|cx| refuse_if_stopped_or_closed(connection, true, cx))?;
        let (window, space_id) = cx
            .update(|cx| workspace_of(connection, cx))
            .ok_or_else(no_window)?;
        let paused = window
            .update(cx, |this, _, _| this.agent_is_paused(space_id))
            .map_err(|_| no_window())?;
        if !paused {
            return Ok(json!({
                "text": "The person handed control back. Take a new snapshot before you go on.",
                "resumed": true,
            }));
        }
        if std::time::Instant::now() >= deadline {
            return Ok(json!({
                "text": "Timed out waiting for the person to hand control back.",
                "resumed": false,
            }));
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

#[derive(Debug)]
struct BatchParams {
    steps: Vec<(String, Value)>,
    stop_on_error: bool,
    then_snapshot: bool,
}

fn parse_batch_params(params: &Value) -> Result<BatchParams, Error> {
    let steps = params
        .get("steps")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`steps` must be a non-empty array of { \"tool\", \"args\" } objects.",
            )
        })?;
    let stop_on_error = params
        .get("stop_on_error")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let then_snapshot = params
        .get("then_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Validate step shapes upfront.
    let mut parsed_steps: Vec<(String, Value)> = Vec::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        let tool = step
            .get("tool")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    format!("Step {} is missing a string `tool` name.", idx + 1),
                )
            })?;
        if tool == "batch" {
            return Err(Error::new(
                code::BAD_REQUEST,
                "Nested `batch` calls are not allowed.",
            ));
        }
        let args = match step.get("args") {
            None | Some(Value::Null) => json!({}),
            Some(obj @ Value::Object(_)) => obj.clone(),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!("Step {} `args` must be an object.", idx + 1),
                ))
            }
        };
        parsed_steps.push((tool.to_string(), args));
    }

    Ok(BatchParams {
        steps: parsed_steps,
        stop_on_error,
        then_snapshot,
    })
}

async fn batch(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let BatchParams {
        steps: parsed_steps,
        stop_on_error,
        then_snapshot,
    } = parse_batch_params(params)?;

    let mut results: Vec<Value> = Vec::with_capacity(parsed_steps.len());
    let mut lines: Vec<String> = Vec::with_capacity(parsed_steps.len());
    let mut stopped_early = false;

    for (idx, (step_tool, step_args)) in parsed_steps.into_iter().enumerate() {
        acting(connection, cx)?;
        match Box::pin(run(connection, &step_tool, &step_args, cx)).await {
            Ok(val) => {
                let step_text = val
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("Done.")
                    .lines()
                    .next()
                    .unwrap_or("Done.");
                lines.push(format!("{}. {}: {}", idx + 1, step_tool, step_text));
                results.push(json!({
                    "tool": step_tool,
                    "ok": true,
                    "result": val,
                }));
            }
            Err(err) => {
                if err.code == code::STOPPED || err.code == code::PAUSED {
                    return Err(err);
                }
                lines.push(format!(
                    "{}. {} FAILED ({}): {}",
                    idx + 1,
                    step_tool,
                    err.code,
                    err.message
                ));
                results.push(json!({
                    "tool": step_tool,
                    "ok": false,
                    "error": {
                        "code": err.code,
                        "message": err.message,
                    },
                }));
                if stop_on_error {
                    stopped_early = true;
                    break;
                }
            }
        }
    }

    let mut summary = lines.join("\n");
    let mut out = json!({
        "text": summary,
        "steps": results,
    });

    if then_snapshot && !stopped_early {
        let snap = snapshot(connection, &json!({}), cx).await?;
        if let Some(snap_text) = snap["text"].as_str() {
            summary.push_str("\n\n");
            summary.push_str(snap_text);
            out["text"] = Value::String(summary);
            out["snapshot"] = Value::String(snap_text.to_string());
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_web_can_be_opened() {
        let open = |url: &str| web_address(&json!({ "url": url }));
        assert_eq!(
            open("https://example.com/a").unwrap(),
            "https://example.com/a"
        );
        assert_eq!(open("HTTP://Example.com").unwrap(), "HTTP://Example.com");
        assert_eq!(
            open("example.com/path").unwrap(),
            "https://example.com/path"
        );
        assert_eq!(open("localhost:3000").unwrap(), "http://localhost:3000");
        for refused in [
            "file:///etc/passwd",
            "chrome://settings",
            "chrome-extension://abc/page.html",
            "javascript:alert(1)",
            "data:text/html,hi",
            "about:blank",
        ] {
            assert_eq!(open(refused).unwrap_err().code, code::REFUSED, "{refused}");
        }
        assert_eq!(open("  ").unwrap_err().code, code::BAD_REQUEST);
    }

    #[test]
    fn tools_work_only_on_the_web() {
        for usable in [
            "https://example.com/",
            "HTTP://localhost:3000",
            "about:blank",
            "about:blank#top",
        ] {
            assert!(is_web(usable), "{usable}");
            assert!(refuse_own_page(usable).is_ok());
        }
        for own in [
            "orbit://history",
            "chrome-extension://abcdefghijklmnop/settings.html",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "view-source:https://example.com/",
            "file:///Users/me/secret.txt",
            "data:text/html,hi",
            "about:settings",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_web(own), "{own}");
            assert_eq!(refuse_own_page(own).unwrap_err().code, code::REFUSED);
        }
    }

    #[test]
    fn browser_shortcuts_are_not_pressed() {
        let held = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        assert!(is_browser_shortcut(",", &held(&["meta"])));
        assert!(is_browser_shortcut("y", &held(&["Meta"])));
        assert!(is_browser_shortcut("w", &held(&["shift", "meta"])));
        assert!(is_browser_shortcut("2", &held(&["control"])));
        assert!(is_browser_shortcut("Tab", &held(&["control"])));
        assert!(!is_browser_shortcut("Enter", &[]));
        assert!(!is_browser_shortcut("Tab", &held(&["shift"])));
        assert!(!is_browser_shortcut("a", &held(&["control"])));
        assert!(!is_browser_shortcut("ArrowDown", &held(&["alt"])));
    }

    #[test]
    fn a_tab_is_named_by_its_number() {
        assert_eq!(named_tab(&json!({ "tab": "t14" })).unwrap(), Some(14));
        assert_eq!(named_tab(&json!({ "tab": "w2-t7" })).unwrap(), Some(7));
        assert_eq!(named_tab(&json!({})).unwrap(), None);
        assert_eq!(
            named_tab(&json!({ "tab": "seven" })).unwrap_err().code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn phase1_tools_are_registered_and_described() {
        for tool in [
            "batch",
            "eval",
            "fetch",
            "console",
            "network",
            "dialog",
            "paste",
            "hand_off",
            "wait_for_control",
        ] {
            assert!(does(tool), "missing tool {tool}");
            assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
        }
        assert!(asked("eval", &json!({ "expression": "1 + 2" })).contains("1 + 2"));
        assert!(asked(
            "batch",
            &json!({ "steps": [{"tool": "click"}, {"tool": "type"}] })
        )
        .contains("(2 steps)"));
        assert!(asked("hand_off", &json!({ "reason": "Complete 2FA" })).contains("Complete 2FA"));
    }

    #[test]
    fn batch_validates_steps_and_rejects_nesting() {
        assert_eq!(
            parse_batch_params(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "args": {} }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "tool": "" }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "tool": "batch", "args": {} }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_batch_params(&json!({ "steps": [{ "tool": "click", "args": [1, 2] }] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );

        let parsed = parse_batch_params(&json!({
            "steps": [
                { "tool": "click" },
                { "tool": "type", "args": null },
                { "tool": "press", "args": { "key": "Enter" } }
            ],
            "stop_on_error": false,
            "then_snapshot": true,
        }))
        .unwrap();
        assert!(!parsed.stop_on_error);
        assert!(parsed.then_snapshot);
        assert_eq!(parsed.steps.len(), 3);
        assert_eq!(parsed.steps[0], ("click".into(), json!({})));
        assert_eq!(parsed.steps[1], ("type".into(), json!({})));
        assert_eq!(parsed.steps[2], ("press".into(), json!({ "key": "Enter" })));
    }

    #[test]
    fn phase1_and_phase2_param_validation_and_clamping() {
        // eval
        assert_eq!(
            parse_eval_params(&json!({ "expression": "   " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let (expr, dur) = parse_eval_params(&json!({ "expression": "1+1" })).unwrap();
        assert_eq!(expr, "1+1");
        assert_eq!(dur, Duration::from_millis(10_000));
        assert_eq!(
            parse_eval_params(&json!({ "expression": "1", "timeout_ms": 5 }))
                .unwrap()
                .1,
            Duration::from_millis(100)
        );
        assert_eq!(
            parse_eval_params(&json!({ "expression": "1", "timeout_ms": 999_999 }))
                .unwrap()
                .1,
            Duration::from_millis(60_000)
        );

        // fetch
        assert_eq!(
            parse_fetch_params(&json!({ "url": "  " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let f = parse_fetch_params(&json!({
            "url": "  https://api.example.com/v1  ",
            "save_as": "",
        }))
        .unwrap();
        assert_eq!(f.url, "https://api.example.com/v1");
        assert_eq!(f.method, "GET");
        assert_eq!(f.headers, json!({}));
        assert_eq!(f.body, None);
        assert_eq!(f.save_as, None);

        // console & network log params
        assert_eq!(parse_log_params(&json!({})), (false, 50));
        assert_eq!(
            parse_log_params(&json!({ "clear": true, "limit": 0 })),
            (true, 1)
        );
        assert_eq!(parse_log_params(&json!({ "limit": 999 })), (false, 200));

        // dialog
        assert_eq!(parse_dialog_params(&json!({})), (true, None));
        assert_eq!(
            parse_dialog_params(&json!({ "accept": false, "prompt_text": "hi" })),
            (false, Some("hi".into()))
        );

        // paste
        assert_eq!(
            parse_paste_params(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_paste_params(&json!({ "text": "", "html": "<b>hi</b>" })).unwrap(),
            ("".into(), Some("<b>hi</b>".into()))
        );

        // hand_off
        assert_eq!(
            parse_hand_off_reason(&json!({ "reason": "  " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_hand_off_reason(&json!({ "reason": "  Solve CAPTCHA  " })).unwrap(),
            "Solve CAPTCHA"
        );

        // wait_for_control
        assert_eq!(
            parse_wait_for_control_timeout(&json!({})),
            Duration::from_millis(300_000)
        );
        assert_eq!(
            parse_wait_for_control_timeout(&json!({ "timeout_ms": 10 })),
            Duration::from_millis(1_000)
        );
        assert_eq!(
            parse_wait_for_control_timeout(&json!({ "timeout_ms": 10_000_000 })),
            Duration::from_millis(600_000)
        );
    }

    #[test]
    fn take_over_is_registered_and_validates_params() {
        assert!(does("take_over"));
        assert_eq!(doing("take_over"), "Asking to take over window");
        let described = asked(
            "take_over",
            &json!({ "reason": "Inspect open tab", "space": "Work" }),
        );
        assert!(described.contains("take_over"));
        assert!(described.contains("Work"));
        assert!(described.contains("Inspect open tab"));

        assert_eq!(
            parse_take_over_params(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_take_over_params(&json!({ "reason": "   \n\t  " }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let (reason, space) = parse_take_over_params(&json!({
            "reason": "  Inspect\n\tthe   open\tpage  ",
            "space": "  ",
        }))
        .unwrap();
        assert_eq!(reason, "Inspect the open page");
        assert_eq!(space, None);

        let long_reason = "a".repeat(250);
        let (capped, space) = parse_take_over_params(&json!({
            "reason": long_reason,
            "space": "  Personal  ",
        }))
        .unwrap();
        assert_eq!(capped.chars().count(), 200);
        assert_eq!(space.as_deref(), Some("Personal"));
    }

    #[test]
    fn release_keep_parses_all_variants_and_legacy_close() {
        assert!(matches!(parse_release_keep(&json!({})), Ok(Keep::None)));
        assert!(matches!(
            parse_release_keep(&json!({ "close": true })),
            Ok(Keep::None)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "close": false })),
            Ok(Keep::All)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "keep": "all" })),
            Ok(Keep::All)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "keep": "ALL" })),
            Ok(Keep::All)
        ));
        assert!(matches!(
            parse_release_keep(&json!({ "keep": [] })),
            Ok(Keep::None)
        ));
        match parse_release_keep(&json!({ "keep": ["t4", "w1-t12"] })).unwrap() {
            Keep::Tabs(set) => {
                assert_eq!(set.len(), 2);
                assert!(set.contains(&4));
                assert!(set.contains(&12));
            }
            _ => panic!("expected Keep::Tabs"),
        }
        assert_eq!(
            parse_release_keep(&json!({ "keep": "none" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_release_keep(&json!({ "keep": ["not-a-tab"] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
    }

    #[test]
    fn phase7a_tools_are_registered_and_described() {
        for tool in [
            "upload",
            "downloads",
            "wait_for_download",
            "mouse",
            "drag_and_drop",
        ] {
            assert!(does(tool), "missing tool {tool}");
            assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
        }
        assert!(
            asked("upload", &json!({ "ref": "e3", "files": ["/a", "/b"] })).contains("(2 files)")
        );
        assert!(asked(
            "drag_and_drop",
            &json!({ "source_ref": "e1", "target_ref": "e2" })
        )
        .contains("e1 e2"));
        assert!(
            asked("wait_for_download", &json!({ "save_as": "/tmp/out.pdf" }))
                .contains("/tmp/out.pdf")
        );
    }

    #[test]
    fn upload_validates_files_and_allows_empty_clear() {
        assert_eq!(
            parse_upload_files(&json!({})).unwrap_err().code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_upload_files(&json!({ "files": [] })).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_upload_files(&json!({ "files": [""] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_upload_files(&json!({ "files": ["/nonexistent-orbit-upload-test-file.txt"] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        // Directory is rejected as non-file.
        let dir = std::env::temp_dir();
        assert_eq!(
            parse_upload_files(&json!({ "files": [dir.to_string_lossy()] }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        // Existing regular file succeeds and is canonicalized.
        let file = dir.join(format!("orbit-upload-test-{}.txt", std::process::id()));
        std::fs::write(&file, b"hello").unwrap();
        let parsed = parse_upload_files(&json!({ "files": [file.to_string_lossy()] })).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0],
            std::fs::canonicalize(&file).unwrap().to_string_lossy()
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn wait_for_download_validates_save_as_and_clamps_timeout() {
        let (dur, since, save) = parse_wait_for_download_params(&json!({})).unwrap();
        assert_eq!(dur, Duration::from_millis(30_000));
        assert_eq!(since, None);
        assert_eq!(save, None);

        let (dur_low, _, _) = parse_wait_for_download_params(&json!({ "timeout_ms": 5 })).unwrap();
        assert_eq!(dur_low, Duration::from_millis(100));
        let (dur_high, since, save) = parse_wait_for_download_params(&json!({
            "timeout_ms": 999_999,
            "since_key": 7,
            "save_as": "/tmp/report.csv",
        }))
        .unwrap();
        assert_eq!(dur_high, Duration::from_millis(110_000));
        assert_eq!(since, Some(7));
        assert_eq!(save, Some(PathBuf::from("/tmp/report.csv")));

        for bad in ["", "   ", "../escape.txt", "/tmp/../etc/passwd"] {
            assert_eq!(
                parse_wait_for_download_params(&json!({ "save_as": bad }))
                    .unwrap_err()
                    .code,
                code::BAD_REQUEST,
                "expected BAD_REQUEST for save_as={bad:?}"
            );
        }
    }

    #[test]
    fn press_combo_shortcut_refusal_and_actions() {
        // Refused combos
        assert_eq!(
            parse_press_params(&json!({ "key": "Meta+w" }))
                .unwrap_err()
                .code,
            code::REFUSED
        );
        assert_eq!(
            parse_press_params(&json!({ "key": "ControlOrMeta+Tab" }))
                .unwrap_err()
                .code,
            code::REFUSED
        );
        // Invalid action
        assert_eq!(
            parse_press_params(&json!({ "key": "Enter", "action": "hold" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        // Allowed combos & actions
        let (k, mods, act) =
            parse_press_params(&json!({ "key": "Shift+ArrowDown", "action": "down" })).unwrap();
        assert_eq!(k, "ArrowDown");
        assert_eq!(mods, vec!["shift"]);
        assert_eq!(act, "down");

        let (k, mods, act) = parse_press_params(&json!({ "key": "ControlOrMeta+a" })).unwrap();
        assert_eq!(k, "a");
        assert_eq!(mods, vec!["control"]);
        assert_eq!(act, "press");
    }

    #[test]
    fn mouse_and_drag_and_drop_param_parsing() {
        assert_eq!(
            parse_mouse_params(&json!({ "action": "nope", "x": 1, "y": 2 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_mouse_params(&json!({ "action": "click", "x": 1 }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_mouse_params(&json!({ "action": "click", "x": 10, "y": 20, "button": "side" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let m = parse_mouse_params(&json!({
            "action": "wheel",
            "x": 120.5,
            "y": 240.0,
            "delta_x": -10,
            "delta_y": 300,
            "modifiers": ["shift"],
        }))
        .unwrap();
        assert_eq!(m.action, "wheel");
        assert_eq!((m.x, m.y), (120.5, 240.0));
        assert_eq!(m.button, "left");
        assert_eq!((m.delta_x, m.delta_y), (-10.0, 300.0));
        assert_eq!(m.modifiers, vec!["shift"]);

        // drag_and_drop
        assert_eq!(
            parse_drag_and_drop_params(&json!({ "source_ref": "e1" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            parse_drag_and_drop_params(&json!({ "source_x": 10, "target_ref": "e2" }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        let d = parse_drag_and_drop_params(&json!({
            "source_ref": "@e1",
            "target_x": 300,
            "target_y": 400,
            "steps": 999,
        }))
        .unwrap();
        assert_eq!(d.source, DragEndpoint::Ref("e1".into()));
        assert_eq!(d.target, DragEndpoint::Coords(300.0, 400.0));
        assert_eq!(d.steps, 50);
    }
}
