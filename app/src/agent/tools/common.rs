use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use gpui::{App, AsyncApp, Entity};
use gpui_cef::{devtools::DevToolsFfi, RendererBridge, Webview};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{
    page::{Page, Trouble},
    replies,
    snapshot::Scope,
    Agents, Live,
};

use super::guardrails::{guardrails_of, refuse_if_stopped};
use super::workspace::{no_window, workspace_of};

/// How long a page that was just opened gets to give its DevTools target.
const TARGET_TRIES: u32 = 530;
const TARGET_WAIT: Duration = Duration::from_millis(15);
/// How long `open` and `navigate` wait for the page to load before
/// answering. Past it they answer anyway, and say it is still loading.
pub(super) const LOAD: Duration = Duration::from_secs(15);
/// How long `snapshot` waits for a page that is still loading.
pub(super) const SNAPSHOT_LOAD: Duration = Duration::from_secs(5);
/// How long a click or a key that sent the page somewhere else waits for
/// the new page.
pub(super) const FOLLOW: Duration = Duration::from_secs(10);

/// Target backing a snapshot ref: either a fast in-process renderer node or a
/// fallback CDP backend DOM node.
#[derive(Clone)]
pub(super) enum RefTarget {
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
pub(super) struct RefEntry {
    pub(super) called: String,
    pub(super) target: RefTarget,
}

/// Cache key identifying a snapshot's view parameters:
/// `(interactive, scope, selector, root_ref, compact, fold_lists, max_bytes)`.
pub(super) type SnapshotCacheKey = (
    bool,
    Scope,
    Option<String>,
    Option<String>,
    bool,
    bool,
    usize,
);

/// Bound on remembered per-view snapshot texts for `diff: true`.
pub(super) const MAX_SNAPSHOT_VIEWS: usize = 16;

/// The refs an agent has seen in its snapshots of a tab's current document.
///
/// Snapshots of the same document accumulate: a scoped (selector, subtree or
/// viewport) snapshot refreshes the refs it saw and keeps the others, so a ref
/// stays usable until its element leaves the page (the action then answers
/// `stale_ref`) or the tab moves to a new document (the table resets).
pub struct TabRefs {
    /// The document they are into (`Page::document`).
    pub(super) document: String,
    /// Each ref's target and human-readable label.
    pub(super) nodes: HashMap<String, RefEntry>,
    /// Reverse map from backend DOM node ID to ref ID for stable CDP refs across snapshots.
    pub(super) node_to_ref: HashMap<i64, String>,
    /// Reverse map from renderer `(frame_id, node_id)` to ref ID for stable renderer refs.
    pub(super) renderer_refs: HashMap<(String, u32), String>,
    /// Next ref number to assign on this document.
    pub(super) next_ref: usize,
    /// Latest snapshot text per view (`SnapshotCacheKey`), so `diff: true`
    /// compares a view against the same view rather than a differently scoped one.
    pub(super) last_texts: HashMap<SnapshotCacheKey, String>,
    /// Dirty epoch from `RendererBridge` at the time of the last renderer snapshot.
    pub(super) cached_epoch: u64,
    /// Cache key `(interactive, scope, selector, root_ref, compact, fold_lists, max_bytes)` for the last renderer snapshot.
    pub(super) cached_key: Option<SnapshotCacheKey>,
    /// Cached `"<title>\n<url>"` heading for zero-cost cache hits.
    pub(super) cached_heading: String,
    /// Ref count of the last snapshot, reported again on a cache hit.
    pub(super) cached_ref_count: usize,
    /// Folded item count of the last snapshot, reported again on a cache hit when > 0.
    pub(super) cached_folded: usize,
}

pub(super) fn lock_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
) -> std::sync::MutexGuard<'_, HashMap<u64, TabRefs>> {
    crate::agent::lock_mutex(refs)
}

/// Folds a fresh snapshot's table into the tab's previous one.
///
/// On the same document the previous refs and per-view texts are kept and the
/// fresh snapshot's entries win; on a different document (navigation, reload)
/// the fresh table replaces everything.
pub(super) fn merge_tab_refs(prev: Option<TabRefs>, mut fresh: TabRefs) -> TabRefs {
    let Some(prev) = prev.filter(|prev| prev.document == fresh.document) else {
        return fresh;
    };
    let mut nodes = prev.nodes;
    nodes.extend(fresh.nodes);
    fresh.nodes = nodes;
    let mut node_to_ref = prev.node_to_ref;
    node_to_ref.extend(fresh.node_to_ref);
    fresh.node_to_ref = node_to_ref;
    let mut renderer_refs = prev.renderer_refs;
    renderer_refs.extend(fresh.renderer_refs);
    fresh.renderer_refs = renderer_refs;
    fresh.next_ref = fresh.next_ref.max(prev.next_ref);
    let mut last_texts = prev.last_texts;
    if last_texts.len() >= MAX_SNAPSHOT_VIEWS {
        last_texts.clear();
    }
    last_texts.extend(fresh.last_texts);
    fresh.last_texts = last_texts;
    fresh
}

/// Per-tab async action mutexes so concurrent mutating input tools on the SAME
/// tab serialize cleanly while calls on DIFFERENT tabs run concurrently.
static TAB_LOCKS: OnceLock<std::sync::Mutex<HashMap<u64, Arc<futures::lock::Mutex<()>>>>> =
    OnceLock::new();

pub(super) fn tab_lock(tab: u64) -> Arc<futures::lock::Mutex<()>> {
    let map = TAB_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = crate::agent::lock_mutex(map);
    Arc::clone(
        guard
            .entry(tab)
            .or_insert_with(|| Arc::new(futures::lock::Mutex::new(()))),
    )
}

/// Whether a call holds `tab`'s action lock right now, so its page must not
/// be unloaded under it (`crate::browser::idle`).
pub(crate) fn tab_is_locked(tab: u64) -> bool {
    let Some(map) = TAB_LOCKS.get() else {
        return false;
    };
    let lock = crate::agent::lock_mutex(map).get(&tab).cloned();
    lock.is_some_and(|lock| lock.try_lock().is_none())
}

pub(crate) fn evict_tab_lock(tab: u64) {
    if let Some(map) = TAB_LOCKS.get() {
        crate::agent::lock_mutex(map).remove(&tab);
    }
}

static NEXT_TASK_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_task_id() -> String {
    let seq = NEXT_TASK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("task-{seq}")
}

/// Marks the agent's Space as just used, so it is not taken for idle
/// (`crate::browser::idle`). Every tool call starts and ends here.
pub(super) fn note_call(connection: u64, cx: &mut App) {
    if let Some((window, Some(space_id))) = workspace_of(connection, cx) {
        window
            .update(cx, |this, _, _| this.note_agent_call(space_id))
            .ok();
    }
}

/// Handles a touch call from [`crate::agent::fast_router::FastRouter`],
/// refreshing `last_call` and syncing `paused` state without blocking the fast reply.
pub(in crate::agent) fn touch_call_from_fast_router(connection: u64, cx: &mut App) {
    if let Some(agents) = cx.try_global::<Agents>() {
        agents.fast_router.clear_touch_pending(connection);
    }
    note_call(connection, cx);
    let (window, space_id) = cx
        .try_global::<Agents>()
        .and_then(|agents| agents.agents.get(&connection))
        .map(|agent| (agent.window, agent.space_id))
        .unwrap_or((None, None));
    if let Some(window) = window {
        if let Ok(Some((_, paused))) =
            window.update(cx, |this, _, _| this.agent_status_for(space_id))
        {
            if let Some(agents) = cx.try_global::<Agents>() {
                agents.fast_router.set_paused(connection, paused);
            }
        }
    }
}

/// Tells the agent, once, of the tabs its call found asleep and loaded
/// afresh: its refs there are stale, and whatever the page held in memory
/// (JS state, typed text, scroll) is gone.
pub(super) fn tell_woken(connection: u64, mut value: Value, cx: &mut App) -> Value {
    let agents = cx.global_mut::<Agents>();
    agents.fast_router.set_woke_pending(connection, false);
    let woke = agents
        .agents
        .get_mut(&connection)
        .map(|agent| std::mem::take(&mut agent.woke))
        .unwrap_or_default();
    if woke.is_empty() || !value.is_object() {
        return value;
    }
    let names: Vec<String> = woke.iter().map(|tab| tab_name(*tab)).collect();
    let note = format!(
        " [{} had been put to sleep and was reloaded: refs from before are stale and \
         in-page state is gone. Take a new snapshot.]",
        names.join(", ")
    );
    match value.get_mut("text") {
        Some(Value::String(text)) => text.push_str(&note),
        _ => value["text"] = Value::String(note.trim_start().to_string()),
    }
    if !value.get("receipt").is_some_and(Value::is_object) {
        value["receipt"] = json!({});
    }
    value["receipt"]["woke_from_sleep"] = json!(names);
    value
}

/// What an agent is told that is no longer on the list: it disconnected, or
/// the person turned agents off, which hangs up on every agent.
pub(in crate::agent) fn gone() -> Error {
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
pub(super) fn may_act(connection: u64, cx: &mut App) -> Result<Live, Error> {
    refuse_if_stopped(connection, cx)?;
    let agent = cx.global::<Agents>().agents.get(&connection);
    agent.map(|agent| agent.live.clone()).ok_or_else(gone)
}

pub(super) fn cancelled_error() -> Error {
    Error::new(code::REFUSED, "Cancelled.")
}

pub(in crate::agent) fn check_cancel(cancel: Option<&Arc<AtomicBool>>) -> Result<(), Error> {
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

/// [`may_act`], from a call's task, attaching any per-request cancel flag.
pub(super) fn acting(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Live, Error> {
    check_cancel(cancel)?;
    let live = cx.update(|cx| may_act(connection, cx))?;
    let live = match cancel {
        Some(flag) => live.with_cancel(Arc::clone(flag)),
        None => live,
    };
    live.check()?;
    Ok(live)
}

/// [`acting`], right before something is done to `tab`: which must also
/// still be in the agent's window, and still on the web, whatever it was
/// when the call began.
pub(super) fn acting_on(
    connection: u64,
    tab: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Live, Error> {
    let live = acting(connection, cancel, cx)?;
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
    cx.update(|cx| guardrails_of(connection, cx))
        .check_page(&address)?;
    Ok(live)
}

/// Says in the strip of an agent's workspace what the agent is doing.
pub(super) fn says(connection: u64, doing: impl Into<gpui::SharedString>, cx: &mut App) {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return;
    };
    let (window, space_id) = (agent.window, agent.space_id);
    if let Some(window) = window {
        window
            .update(cx, |this, win, cx| {
                this.agent_does(space_id, doing, cx);
                this.sync_takeover_overlay(space_id, win, cx);
            })
            .ok();
    }
}

/// Sends the agent's cursor to a point of its page without blocking the call.
pub(super) fn points(connection: u64, at: (f64, f64), clicks: bool, cx: &mut AsyncApp) {
    if let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) {
        window
            .update(cx, |this, win, cx| {
                this.agent_points(space_id, at.0, at.1, clicks, cx);
                this.sync_takeover_overlay(space_id, win, cx);
                this.move_takeover_cursor(space_id, at.0 as f32, at.1 as f32, clicks, cx);
            })
            .ok();
    }
}

pub(in crate::agent) fn tab_name(tab: u64) -> String {
    format!("t{tab}")
}

/// Parses a tab id string (`t14`, or `w1-t14` as the plan first had it) into
/// its numeric tab id.
pub(in crate::agent) fn parse_tab_id(name: &str) -> Result<u64, Error> {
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
pub(in crate::agent) fn named_tab(params: &Value) -> Result<Option<u64>, Error> {
    let Some(name) = params.get("tab").and_then(Value::as_str) else {
        return Ok(None);
    };
    parse_tab_id(name).map(Some)
}

pub(super) fn no_tab() -> Error {
    Error::new(
        code::FAILED,
        "There is no such tab in your window. `tabs` lists the ones you have.",
    )
}

/// Normalizes an address an agent may open, preserving explicit URL schemes
/// and defaulting bare hostnames to `http://` (localhost) or `https://`.
pub(super) struct PageHandle {
    pub(super) tab: u64,
    pub(super) target: String,
    pub(super) ffi: Option<Arc<DevToolsFfi>>,
    pub(super) bridge: Arc<RendererBridge>,
    pub(super) webview: Entity<Webview>,
}

/// Determines whether `page_of` should update `FastRouter::active_tab`.
/// An explicit `tab` argument targeting a non-active tab must never silently
/// overwrite `active_tab` for subsequent unnamed hot-path calls.
pub(super) fn fast_active_tab_update(
    named: Option<u64>,
    resolved_tab: u64,
    space_active_tab: Option<u64>,
) -> Option<u64> {
    if named.is_none() || space_active_tab == Some(resolved_tab) {
        Some(resolved_tab)
    } else {
        None
    }
}

/// The tab a call is about and its page's DevTools target, once the page
/// has one: a tab that was just opened, or was asleep, takes a moment.
pub(super) async fn page_of(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<PageHandle, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let named = named_tab(params)?;
    for _ in 0..TARGET_TRIES {
        acting(connection, cancel, cx)?;
        let mut woke = None;
        let mut space_active_tab = None;
        let found = window
            .update(cx, |this, window, cx| {
                space_active_tab = this.agent_tab(space_id, None);
                let tab = this.agent_tab(space_id, named)?;
                woke = this.take_slept(tab).then_some(tab);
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
        if let Some(tab) = woke {
            cx.update(|cx| {
                let agents = cx.global_mut::<Agents>();
                agents.fast_router.set_woke_pending(connection, true);
                if let Some(agent) = agents.agents.get_mut(&connection) {
                    agent.woke.push(tab);
                }
            });
        }
        match found {
            None => return Err(no_tab()),
            Some(Err(refused)) => return Err(refused),
            Some(Ok(Some(handle))) => {
                cx.update(|cx| {
                    let agents = cx.global::<Agents>();
                    if let Some(ref ffi) = handle.ffi {
                        agents.fast_router.upsert_tab(
                            connection,
                            handle.tab,
                            handle.target.clone(),
                            Arc::clone(ffi),
                            Arc::clone(&handle.bridge),
                        );
                    }
                    if let Some(active) =
                        fast_active_tab_update(named, handle.tab, space_active_tab)
                    {
                        agents.fast_router.set_active_tab(connection, active);
                    }
                    if let Some(sid) = space_id {
                        let label = crate::browser::space_names(cx)
                            .into_iter()
                            .find(|(id, _)| *id == sid)
                            .map(|(_, l)| l)
                            .unwrap_or_else(|| format!("space:{sid}"));
                        agents.fast_router.set_space_name(connection, Some(label));
                    } else {
                        agents.fast_router.set_space_name(connection, None);
                    }
                });
                return Ok(handle);
            }
            Some(Ok(None)) => cx.background_executor().timer(TARGET_WAIT).await,
        }
    }
    Err(Error::new(
        code::FAILED,
        "The tab's page did not start. Close the tab and open the address again.",
    ))
}

/// Refuses a call that needs the page while a JavaScript dialog is open on
/// it: the page is frozen until `dialog` answers, so the call would only
/// time out.
pub(super) fn refuse_while_dialog_open(target: &str) -> Result<(), Error> {
    match Page::cached_pending_dialog(target) {
        Some(dialog) => Err(Error::new(
            code::FAILED,
            replies::dialog_blocks_message(
                dialog["type"].as_str().unwrap_or_default(),
                dialog["message"].as_str().unwrap_or_default(),
            ),
        )),
        None => Ok(()),
    }
}

/// Runs the blocking part of a tool off the main thread.
pub(super) async fn off_main<T: Send + 'static>(
    cx: &mut AsyncApp,
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    cx.background_executor().spawn(async move { work() }).await
}

/// Attaches to a page, for one call.
pub(super) fn attach(target: &str, ffi: Option<Arc<DevToolsFfi>>) -> Result<Page, Error> {
    Page::attach_with_ffi(target, ffi).map_err(failed)
}

/// Attaches to a page to do something in it, just before it is done, if the
/// call is still live (see [`acting_on`] for the rest).
pub(super) fn attach_to_act(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    live: &Live,
) -> Result<Page, Error> {
    live.check()?;
    let page = attach(target, ffi)?;
    live.check()?;
    Ok(page)
}

pub(in crate::agent) fn failed(message: impl Into<String>) -> Error {
    Error::new(code::FAILED, message.into())
}

pub(in crate::agent) fn bad_request(message: impl Into<String>) -> Error {
    Error::new(code::BAD_REQUEST, message.into())
}

pub(in crate::agent) fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, Error> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad_request(format!("`{key}` is required.")))
}

pub(in crate::agent) fn opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn stale(name: &str) -> Error {
    Error::new(
        code::STALE_REF,
        format!("{name} is from a page that has changed since. Take a new snapshot."),
    )
}

pub(super) fn trouble(trouble: Trouble) -> Error {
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

pub(super) fn forget_refs(connection: u64, tab: u64, cx: &mut AsyncApp) {
    cx.update(|cx| {
        let agents = cx.global::<Agents>();
        agents.fast_router.remove_tab(connection, tab);
        if let Some(agent) = agents.agents.get(&connection) {
            lock_refs(&agent.refs).remove(&tab);
        }
    });
}

pub(super) fn check_document(page: &Page, expected: &str, ref_name: &str) -> Result<(), Error> {
    let now = match page.cached_loader_id() {
        Some(id) => id,
        None => page.document().map_err(failed)?,
    };
    if now != expected {
        return Err(stale(ref_name));
    }
    Ok(())
}

pub(super) fn forget_if_stale<T>(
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

pub(super) fn snapshot_space_tabs(connection: u64, cx: &mut AsyncApp) -> Vec<u64> {
    cx.update(|cx| {
        let Some((window, space_id)) = workspace_of(connection, cx) else {
            return Vec::new();
        };
        window
            .read(cx)
            .ok()
            .map(|this| this.agent_tab_ids(space_id))
            .unwrap_or_default()
    })
}

/// Validates output file path for agent file-writing tools
/// (`screenshot.path`, `fetch.save_as`, `wait_for_download.save_as`,
/// `pdf.path`, `network(action="har").save_as`).
pub(crate) fn validate_write_path(raw: &str) -> Result<PathBuf, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "Output file path must be non-empty.",
        ));
    }
    Ok(PathBuf::from(trimmed))
}
