use std::{
    collections::HashMap,
    path::Path,
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};

use base64::Engine as _;
use gpui::{AsyncApp, Entity};
use gpui_cef::{devtools::DevToolsFfi, RendererBridge};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{
    page::{Page, ScreenshotOptions, Wait},
    snapshot::{self, Scope},
    Agents, Live,
};
use crate::browser::BrowserWindow;

use super::common::{
    acting_on, attach_to_act, check_cancel, check_document, failed, forget_if_stale, gone,
    lock_refs, merge_tab_refs, off_main, page_of, refuse_while_dialog_open, snapshot_space_tabs,
    tab_name, trouble, validate_write_path, RefEntry, RefTarget, SnapshotCacheKey, TabRefs,
    SNAPSHOT_LOAD,
};
use super::input::element;
use super::workspace::workspace_of;

/// How an action's receipt learns whether the action opened a popup.
#[derive(Clone, Copy)]
pub(super) enum PopupWatch {
    /// The action cannot open one.
    Never,
    /// It might, and nothing says so as it happens: look again after a pause.
    Linger,
    /// A counted popup request was observed; wait for its tab to appear.
    Arriving,
}

pub(super) fn popup_watch_counted(bridge: &RendererBridge, before: u64) -> PopupWatch {
    if bridge.popup_requests() != before {
        PopupWatch::Arriving
    } else {
        PopupWatch::Never
    }
}

/// How long [`PopupWatch::Linger`] pauses before looking again.
const POPUP_LINGER: Duration = Duration::from_millis(50);
/// How long a counted popup request may take to show up as a tab. One that
/// was blocked or handed to another app never does, and costs this much.
const POPUP_ARRIVAL: Duration = Duration::from_millis(300);
/// How often to look for a counted popup's tab.
const POPUP_POLL: Duration = Duration::from_millis(5);

pub(super) async fn collect_action_receipt(
    connection: u64,
    target: &str,
    before_tabs: &[u64],
    popup_watch: PopupWatch,
    cx: &mut AsyncApp,
) -> Option<(Value, String)> {
    let new_tabs = |cx: &mut AsyncApp| -> Vec<u64> {
        snapshot_space_tabs(connection, cx)
            .into_iter()
            .filter(|id| !before_tabs.contains(id))
            .collect()
    };
    let mut new_ids = new_tabs(cx);
    let mut dialog = Page::cached_pending_dialog(target);

    if new_ids.is_empty() && dialog.is_none() {
        match popup_watch {
            PopupWatch::Never => {}
            PopupWatch::Linger => {
                cx.background_executor().timer(POPUP_LINGER).await;
                new_ids = new_tabs(cx);
                dialog = Page::cached_pending_dialog(target);
            }
            PopupWatch::Arriving => {
                let deadline = std::time::Instant::now() + POPUP_ARRIVAL;
                while new_ids.is_empty() && dialog.is_none() && std::time::Instant::now() < deadline
                {
                    cx.background_executor().timer(POPUP_POLL).await;
                    new_ids = new_tabs(cx);
                    dialog = Page::cached_pending_dialog(target);
                }
            }
        }
    }

    if new_ids.is_empty() && dialog.is_none() {
        return None;
    }

    let popups: Vec<Value> = if new_ids.is_empty() {
        Vec::new()
    } else {
        cx.update(|cx| {
            let Some((window, space_id)) = workspace_of(connection, cx) else {
                return Vec::new();
            };
            let listed = window
                .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
                .unwrap_or_default();
            new_ids
                .iter()
                .map(|id| {
                    if let Some(tab) = listed.iter().find(|t| t.id == *id) {
                        json!({
                            "id": tab_name(*id),
                            "url": tab.url,
                            "title": tab.title,
                        })
                    } else {
                        json!({
                            "id": tab_name(*id),
                            "url": "",
                            "title": "",
                        })
                    }
                })
                .collect()
        })
    };

    let mut note = String::new();
    if !popups.is_empty() {
        let ids: Vec<&str> = popups
            .iter()
            .filter_map(|p| p.get("id").and_then(Value::as_str))
            .collect();
        note.push_str(&format!(" Opened popup: {}.", ids.join(", ")));
    }
    if let Some(ref dlg) = dialog {
        let kind = dlg["type"].as_str().unwrap_or("dialog");
        let msg = dlg["message"].as_str().unwrap_or_default();
        note.push_str(&format!(
            " [Open {kind} dialog: {msg:?} — call `dialog` (in a script: `await page.dialog(true)` now, or `page.once(\"dialog\", d => d.accept())` before the action).]"
        ));
    }

    let receipt = json!({
        "popups": popups,
        "dialog": dialog,
    });
    Some((receipt, note))
}

/// Whether the caller asked for a snapshot appended to an action's reply.
pub(super) fn wants_snapshot(params: &Value) -> bool {
    params
        .get("then_snapshot")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Whether a tab at `shown` is already at `wanted`, give or take a trailing slash.
pub(super) fn same_address(shown: &str, wanted: &str) -> bool {
    shown.trim_end_matches('/') == wanted.trim_end_matches('/')
}

/// Whether the caller asked for the page's text appended to an `open` reply.
pub(super) fn wants_read(params: &Value) -> bool {
    params
        .get("then_read")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// What `click` says it did. The nudge to take a snapshot is left out when
/// one is already attached (`then_snapshot`).
pub(super) fn click_reply(name: &str, went: Option<&str>, snapshot_attached: bool) -> String {
    let mut text = format!("Clicked {name}.");
    if let Some(to) = went {
        text.push_str(&format!(" The page went to {to}."));
    }
    if !snapshot_attached {
        text.push_str(if went.is_some() {
            " Take a new snapshot."
        } else {
            " Take a new snapshot to see what changed."
        });
    }
    text
}

pub(super) async fn with_optional_snapshot(
    connection: u64,
    tab: u64,
    params: &Value,
    mut text: String,
    receipt: Option<(Value, String)>,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let receipt_val = if let Some((val, note)) = receipt {
        text.push_str(&note);
        Some(val)
    } else {
        None
    };
    // An open dialog freezes the page; the receipt's note already says to
    // call `dialog`, so the snapshot waits for that.
    let dialog_open = receipt_val
        .as_ref()
        .is_some_and(|receipt| !receipt["dialog"].is_null());
    let mut out = if !wants_snapshot(params) || dialog_open {
        json!({ "text": text })
    } else {
        let snap = snapshot(connection, &json!({ "tab": tab_name(tab) }), cancel, cx).await?;
        let snap_text = snap["text"].as_str().unwrap_or_default();
        json!({
            "text": format!("{text}\n\n{snap_text}"),
            "snapshot": snap_text,
        })
    };
    if let Some(val) = receipt_val {
        out["receipt"] = val;
    }
    Ok(out)
}

pub(super) struct ParsedSnapshotArgs {
    pub(super) options: snapshot::Options,
    pub(super) diff: bool,
    pub(super) selector: Option<String>,
    pub(super) scope: Scope,
    pub(super) root_lookup: Option<(String, RefTarget, String)>,
    pub(super) cache_key: SnapshotCacheKey,
}

pub(in crate::agent) fn run_read_blocking(
    tab: u64,
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    live: &Live,
) -> Result<Value, Error> {
    let text = attach_to_act(target, ffi, live)?.read().map_err(failed)?;
    Ok(json!({ "text": text, "tab": tab_name(tab) }))
}

fn parse_snapshot_args_from_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    params: &Value,
) -> Result<ParsedSnapshotArgs, Error> {
    let interactive = params
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let compact = params
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fold_lists = params
        .get("fold_lists")
        .and_then(Value::as_bool)
        .unwrap_or(compact);
    let max_bytes = params
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|v| v.clamp(1024, 65536) as usize)
        .unwrap_or(65536);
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
            ));
        }
    };
    let root_lookup = match root_ref {
        Some(ref name) => {
            let known = {
                let map = lock_refs(refs);
                map.get(&tab).and_then(|r| {
                    let entry = r.nodes.get(name)?;
                    Some((r.document.clone(), entry.target.clone()))
                })
            };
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
    let options = snapshot::Options {
        interactive,
        compact,
        fold_lists,
        max_bytes,
        ..snapshot::Options::default()
    };
    let cache_key: SnapshotCacheKey = (
        interactive,
        scope,
        selector.clone(),
        root_ref,
        compact,
        fold_lists,
        max_bytes,
    );
    Ok(ParsedSnapshotArgs {
        options,
        diff,
        selector,
        scope,
        root_lookup,
        cache_key,
    })
}

fn try_snapshot_cache_hit_from_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    target: &str,
    epoch: u64,
    cache_key: &SnapshotCacheKey,
    diff: bool,
) -> Option<Value> {
    if epoch == 0 || Page::cached_pending_dialog(target).is_some() {
        return None;
    }
    let (heading, last_text, ref_count, folded) = {
        let map = lock_refs(refs);
        let refs = map.get(&tab)?;
        if refs.cached_epoch == epoch && refs.cached_key.as_ref() == Some(cache_key) {
            Some((
                refs.cached_heading.clone(),
                refs.last_texts.get(cache_key)?.clone(),
                refs.cached_ref_count,
                refs.cached_folded,
            ))
        } else {
            None
        }
    }?;
    let body = if diff {
        "(no changes since last snapshot)\n".to_string()
    } else {
        last_text
    };
    let mut out = json!({
        "text": format!("{heading}\n\n{body}"),
        "tab": tab_name(tab),
        "refs": ref_count,
    });
    if !diff && folded > 0 {
        out["folded"] = json!(folded);
    }
    Some(out)
}

struct SnapshotRefTables {
    pub(super) nodes: HashMap<String, RefEntry>,
    pub(super) node_to_ref: HashMap<i64, String>,
    pub(super) renderer_refs: HashMap<(String, u32), String>,
}

fn build_snapshot_ref_tables(
    refs: &[snapshot::Ref],
    mut node_to_ref: HashMap<i64, String>,
    mut renderer_refs: HashMap<(String, u32), String>,
) -> SnapshotRefTables {
    let nodes: HashMap<String, RefEntry> = refs
        .iter()
        .map(|found| {
            let called = if found.name.is_empty() {
                format!("the {} {}", found.role, found.id)
            } else {
                format!("the {} \"{}\"", found.role, found.name)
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
    SnapshotRefTables {
        nodes,
        node_to_ref,
        renderer_refs,
    }
}

pub(super) struct PrevSnapshotState {
    pub(super) document: String,
    pub(super) cdp_map: HashMap<i64, String>,
    pub(super) renderer_map: HashMap<(String, u32), String>,
    pub(super) next_ref: usize,
    /// Text of the previous snapshot of the same view, if any.
    pub(super) last_text: Option<String>,
}

struct SnapshotCaptureJob {
    pub(super) target: String,
    pub(super) ffi: Option<Arc<DevToolsFfi>>,
    pub(super) bridge: Arc<RendererBridge>,
    pub(super) live: Live,
    pub(super) options: snapshot::Options,
    pub(super) scope: Scope,
    pub(super) selector: Option<String>,
    pub(super) root_lookup: Option<(String, RefTarget, String)>,
    pub(super) prev_state: Option<PrevSnapshotState>,
}

struct SnapshotCaptureOutcome {
    pub(super) result: crate::agent::page::SnapshotResult,
    pub(super) prev_cdp_map: Option<HashMap<i64, String>>,
    pub(super) prev_renderer_map: Option<HashMap<(String, u32), String>>,
    pub(super) prev_text: Option<String>,
    pub(super) used_renderer: bool,
    pub(super) cached_epoch: u64,
}

/// Rewords an empty interactive snapshot once the page is known to be
/// loaded, so a finished page is not described as still loading. Asks the page
/// only when the snapshot came back empty.
fn word_empty_snapshot(page: &Page, result: &mut crate::agent::page::SnapshotResult) {
    if result.snapshot.refs.is_empty() {
        snapshot::note_load_state(&mut result.snapshot, page.still_loading());
    }
}

fn capture_snapshot_off_main(job: SnapshotCaptureJob) -> Result<SnapshotCaptureOutcome, Error> {
    let root_renderer = job.root_lookup.as_ref().and_then(|(_, t, _)| match t {
        RefTarget::Renderer {
            frame_id, node_id, ..
        } => Some((frame_id.clone(), *node_id)),
        RefTarget::Cdp { .. } => None,
    });
    let root_cdp_node = job.root_lookup.as_ref().and_then(|(_, t, _)| match t {
        RefTarget::Cdp { node, .. } => Some(*node),
        RefTarget::Renderer { .. } => None,
    });
    let page = attach_to_act(&job.target, job.ffi, &job.live)?;
    if let Some((ref doc, _, ref rname)) = job.root_lookup {
        check_document(&page, doc, rname)?;
    }
    // Only wait for load if the event pump sees the document is still loading.
    if page.is_loading() {
        page.wait(Wait::Load, "", SNAPSHOT_LOAD).ok();
    }
    let current_doc = page.cached_loader_id().or_else(|| page.document().ok());
    let (prev_cdp_map, prev_renderer_map, next_ref_start, prev_text) = match job.prev_state {
        Some(prev) if current_doc.as_deref() == Some(prev.document.as_str()) => (
            Some(prev.cdp_map),
            Some(prev.renderer_map),
            prev.next_ref,
            prev.last_text,
        ),
        _ => (None, None, 1, None),
    };

    if root_cdp_node.is_none() {
        let mut epoch_before = job.bridge.dirty_epoch();
        if epoch_before == 0 {
            epoch_before = job.bridge.bump_dirty();
        }
        if let Ok(mut result) = page.snapshot_fast_with_options(
            &job.bridge,
            job.options,
            job.scope,
            job.selector.as_deref(),
            root_renderer,
            prev_renderer_map.as_ref(),
            next_ref_start,
        ) {
            word_empty_snapshot(&page, &mut result);
            let valid_epoch = if job.bridge.dirty_epoch() == epoch_before {
                epoch_before
            } else {
                0
            };
            return Ok(SnapshotCaptureOutcome {
                result,
                prev_cdp_map,
                prev_renderer_map,
                prev_text,
                used_renderer: true,
                cached_epoch: valid_epoch,
            });
        }
    }

    // Seamless CDP fallback when renderer context is not ready or root ref is CDP.
    page.wait(Wait::Load, "", SNAPSHOT_LOAD).ok();
    let mut result = page
        .snapshot_scoped_with_options(
            job.options,
            job.scope,
            job.selector.as_deref(),
            root_cdp_node,
            prev_cdp_map.as_ref(),
            next_ref_start,
        )
        .map_err(failed)?;
    word_empty_snapshot(&page, &mut result);
    Ok(SnapshotCaptureOutcome {
        result,
        prev_cdp_map,
        prev_renderer_map,
        prev_text,
        used_renderer: false,
        cached_epoch: 0,
    })
}

/// The page's visible text, as the `read` tool answers it.
pub(super) async fn read_page(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let mut val = off_main(cx, move || {
        run_read_blocking(ph.tab, &ph.target, ph.ffi, &live)
    })
    .await?;
    let nonce = cx.update(|cx| crate::agent::connection_nonce(connection, cx));
    let mode = crate::settings::current().agent_security_mode;
    if mode != crate::settings::AgentSecurityMode::Unrestricted {
        if let Some(text) = val.get("text").and_then(Value::as_str) {
            val["text"] = Value::String(crate::agent::sanitizer::sanitize_page_output(
                text, mode, &nonce, true,
            ));
        }
    }
    Ok(val)
}

pub(super) async fn snapshot(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab = ph.tab;
    let target = ph.target;
    let ffi = ph.ffi;
    let bridge = ph.bridge;
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
    let refs = cx
        .update(|cx| {
            cx.global::<Agents>()
                .agents
                .get(&connection)
                .map(|agent| Arc::clone(&agent.refs))
        })
        .ok_or_else(gone)?;
    let params = params.clone();
    let mut val = off_main(cx, move || {
        run_snapshot_with_refs(&refs, tab, &target, ffi, bridge, &live, &params)
    })
    .await?;
    let nonce = cx.update(|cx| crate::agent::connection_nonce(connection, cx));
    let mode = crate::settings::current().agent_security_mode;
    if mode != crate::settings::AgentSecurityMode::Unrestricted {
        if let Some(text) = val.get("text").and_then(Value::as_str) {
            val["text"] = Value::String(crate::agent::sanitizer::sanitize_page_output(
                text, mode, &nonce, true,
            ));
        }
    }
    Ok(val)
}

pub(in crate::agent) fn run_snapshot_with_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: Arc<RendererBridge>,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    refuse_while_dialog_open(target)?;
    let args = parse_snapshot_args_from_refs(refs, tab, params)?;

    let epoch = bridge.dirty_epoch();
    if let Some(cached) =
        try_snapshot_cache_hit_from_refs(refs, tab, target, epoch, &args.cache_key, args.diff)
    {
        return Ok(cached);
    }

    let prev_state = {
        let map = lock_refs(refs);
        map.get(&tab).map(|r| PrevSnapshotState {
            document: r.document.clone(),
            cdp_map: r.node_to_ref.clone(),
            renderer_map: r.renderer_refs.clone(),
            next_ref: r.next_ref,
            last_text: r.last_texts.get(&args.cache_key).cloned(),
        })
    };

    let job = SnapshotCaptureJob {
        target: target.to_string(),
        ffi,
        bridge,
        live: live.clone(),
        options: args.options,
        scope: args.scope,
        selector: args.selector,
        root_lookup: args.root_lookup,
        prev_state,
    };
    let outcome = capture_snapshot_off_main(job);
    if let Err(ref err) = outcome {
        if err.code == code::STALE_REF {
            lock_refs(refs).remove(&tab);
        }
    }
    let captured = outcome?;

    let full_text = captured.result.snapshot.text;
    let body = if args.diff {
        captured
            .prev_text
            .as_deref()
            .map(|prev| snapshot::diff_snapshots(prev, &full_text))
            .unwrap_or_else(|| full_text.clone())
    } else {
        full_text.clone()
    };
    let cached_epoch = if captured.used_renderer {
        captured.cached_epoch
    } else {
        0
    };
    let heading = format!("{}\n{}", captured.result.title, captured.result.url);
    let (text, ref_count, folded) = commit_snapshot_refs(
        refs,
        tab,
        captured.result.document,
        heading,
        full_text,
        body,
        &captured.result.snapshot.refs,
        captured.result.next_ref,
        captured.result.snapshot.folded,
        captured.prev_cdp_map,
        captured.prev_renderer_map,
        args.cache_key,
        cached_epoch,
        captured.result.dialog.as_ref(),
    );
    let mut out = json!({
        "text": text,
        "tab": tab_name(tab),
        "refs": ref_count,
    });
    if folded > 0 {
        out["folded"] = json!(folded);
    }
    if let Some(dialog) = captured.result.dialog {
        out["dialog"] = dialog;
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn commit_snapshot_refs(
    refs: &Mutex<HashMap<u64, TabRefs>>,
    tab: u64,
    document: String,
    heading: String,
    full_text: String,
    body: String,
    snap_refs: &[snapshot::Ref],
    next_ref: usize,
    folded: usize,
    prev_cdp_map: Option<HashMap<i64, String>>,
    prev_renderer_map: Option<HashMap<(String, u32), String>>,
    cache_key: SnapshotCacheKey,
    cached_epoch: u64,
    dialog: Option<&Value>,
) -> (String, usize, usize) {
    let SnapshotRefTables {
        nodes,
        node_to_ref,
        renderer_refs,
    } = build_snapshot_ref_tables(
        snap_refs,
        prev_cdp_map.unwrap_or_default(),
        prev_renderer_map.unwrap_or_default(),
    );
    let ref_count = snap_refs.len();
    let fresh = TabRefs {
        document,
        nodes,
        node_to_ref,
        renderer_refs,
        next_ref,
        last_texts: HashMap::from([(cache_key.clone(), full_text)]),
        cached_epoch,
        cached_key: (cached_epoch > 0).then_some(cache_key),
        cached_heading: heading.clone(),
        cached_ref_count: ref_count,
        cached_folded: folded,
    };
    {
        let mut map = lock_refs(refs);
        let prev = map.remove(&tab);
        map.insert(tab, merge_tab_refs(prev, fresh));
    }
    let mut text = format!("{heading}\n\n{body}");
    if let Some(dlg) = dialog {
        let kind = dlg["type"].as_str().unwrap_or("dialog");
        let msg = dlg["message"].as_str().unwrap_or_default();
        text.push_str(&format!(
            "\n\n[Open {kind} dialog: {msg:?} — call `dialog` to accept or dismiss it.]"
        ));
    }
    (text, ref_count, folded)
}

/// Frames CEF delivers after a capture asks for one before the picture is
/// taken. The first can still be the compositor's previous draw: a change
/// committed by the page lands in the frame after the begin-frame that
/// picks it up.
const FRESH_FRAMES: u64 = 2;
/// How long a capture waits for those frames before it settles for the
/// newest one held.
const FRESH_FRAME_WAIT: Duration = Duration::from_millis(300);
/// How often a capture still waiting with no new frame asks CEF to draw
/// again, in case a begin-frame was paced away.
const FRESH_FRAME_REPULSE: Duration = Duration::from_millis(20);

/// The off-screen frame drawn after this call, not the one already held,
/// which may predate the agent's last change to the page. Falls back to the
/// held frame if CEF draws nothing in time.
async fn fresh_osr_frame(
    webview: &Entity<gpui_cef::Webview>,
    cx: &mut AsyncApp,
) -> Option<gpui_cef::OsrFrameHandle> {
    let asked = cx.update(|cx| {
        let view = webview.read(cx);
        let seq = view.osr_frames_painted();
        view.request_fresh_osr_frame();
        seq
    });
    let started = std::time::Instant::now();
    let mut last_pulse = started;
    let mut seen = asked;
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(2))
            .await;
        let painted = cx.update(|cx| webview.read(cx).osr_frames_painted());
        if painted >= asked + FRESH_FRAMES || started.elapsed() >= FRESH_FRAME_WAIT {
            break;
        }
        // A frame came in but not the last one needed: ask for the next now
        // rather than at the idle pace.
        if painted > seen || last_pulse.elapsed() >= FRESH_FRAME_REPULSE {
            seen = painted;
            cx.update(|cx| webview.read(cx).request_fresh_osr_frame());
            last_pulse = std::time::Instant::now();
        }
    }
    cx.update(|cx| webview.read(cx).capture_osr_frame())
}

pub(super) async fn screenshot(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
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
    let path = match params.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(validate_write_path(s)?.to_string_lossy().into_owned()),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`path` must be a file path string.",
            ));
        }
    };
    let opts = ScreenshotOptions {
        format,
        quality,
        scale_css,
        full_page,
        path,
    };
    let (tab, target, ffi, webview, doc_check, ref_target) = match params.get("ref") {
        Some(_) => {
            let el = element(connection, params, cancel.as_ref(), cx).await?;
            (
                el.tab,
                el.target,
                el.ffi,
                el.webview,
                el.document.map(|doc| (doc, el.ref_name)),
                Some(el.ref_target),
            )
        }
        None => {
            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            (ph.tab, ph.target, ph.ffi, ph.webview, None, None)
        }
    };

    // Fast path: zero-copy OSR IOSurface capture (zero CDP round-trip).
    if ref_target.is_none() && !full_page {
        let handle = if cx.update(|cx| webview.read(cx).is_windowed()) {
            None
        } else {
            fresh_osr_frame(&webview, cx).await
        };
        if let Some(handle) = handle {
            let format_jpeg = opts.format != "png";
            let quality = opts.quality;
            let scale_css = opts.scale_css;
            let save_path = opts.path.clone();
            let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
            let (data, saved_path, mime, byte_len) = off_main(cx, move || {
                live.check()?;
                let captured = handle
                    .encode_cached(scale_css, format_jpeg, quality)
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

    // The picture of the view above needs no page; anything past it does.
    refuse_while_dialog_open(&target)?;
    let renderer_bridge = matches!(ref_target, Some(RefTarget::Renderer { .. }))
        .then(|| cx.update(|cx| webview.read(cx).renderer_bridge()));
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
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
                    failed("Renderer bridge is unavailable for element screenshot.")
                })?;
                page.screenshot_renderer_node(&bridge, &frame_id, node_id, frame_offset, &opts)
                    .map_err(trouble)
            }
            Some(RefTarget::Cdp {
                node,
                child_session,
            }) => page
                .screenshot_with_session(child_session.as_deref(), Some(node), &opts)
                .map_err(trouble),
            None => page
                .screenshot_with_session(None, None, &opts)
                .map_err(trouble),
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
        Err(failed("Chromium gave no picture"))
    }
}

fn is_valid_pdf_file(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 4];
    file.read_exact(&mut header).is_ok() && &header == b"%PDF"
}

fn write_pdf_file(dest: &Path, bytes: &[u8]) -> Result<(), Error> {
    std::fs::write(dest, bytes)
        .map_err(|e| failed(format!("Could not write PDF to {}: {e}", dest.display())))
}

fn pdf_file_len(path: &Path) -> Result<u64, Error> {
    std::fs::metadata(path)
        .map(|m| m.len())
        .map_err(|e| failed(format!("PDF file not found at {}: {e}", path.display())))
}

pub(super) async fn pdf_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`path` is required to save the PDF."))?;
    let path = validate_write_path(raw_path)?;
    let has_custom_opts = params.get("landscape").is_some_and(|v| !v.is_null())
        || params.get("print_background").is_some_and(|v| !v.is_null())
        || params.get("scale").is_some_and(|v| !v.is_null());
    let landscape = params
        .get("landscape")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let print_background = params
        .get("print_background")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let scale = params
        .get("scale")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .clamp(0.1, 2.0);

    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;

    let mut native_ok = false;
    if !has_custom_opts {
        let mut rx = BrowserWindow::register_pdf_waiter(path.clone());
        let p_clone = path.clone();
        cx.update(|cx| ph.webview.read(cx).print_to_pdf(&p_clone));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Err(err) = check_cancel(cancel.as_ref()) {
                BrowserWindow::cancel_pdf_waiter(&path);
                return Err(err);
            }
            match rx.try_recv() {
                Ok(Some(ok)) => {
                    native_ok = ok;
                    break;
                }
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        BrowserWindow::cancel_pdf_waiter(&path);
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                Err(_) => break,
            }
        }
        if native_ok {
            let check_path = path.clone();
            let valid = off_main(cx, move || Ok(is_valid_pdf_file(&check_path))).await?;
            if !valid {
                native_ok = false;
            }
        }
    }

    if !native_ok {
        let dest = path.clone();
        off_main(cx, move || {
            let bytes = attach_to_act(&ph.target, ph.ffi, &live)?
                .print_to_pdf_cdp(landscape, print_background, scale)
                .map_err(trouble)?;
            if !bytes.starts_with(b"%PDF") {
                return Err(failed("PDF renderer returned invalid PDF data."));
            }
            write_pdf_file(&dest, &bytes)?;
            Ok(())
        })
        .await?;
    }

    let meta_path = path.clone();
    let meta_bytes = off_main(cx, move || pdf_file_len(&meta_path)).await?;
    Ok(json!({
        "text": format!("Saved PDF to {} ({meta_bytes} bytes).", path.display()),
        "path": path.to_string_lossy(),
        "bytes": meta_bytes,
    }))
}
