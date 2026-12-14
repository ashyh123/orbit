use std::{
    collections::HashSet,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use super::run;
use gpui::AsyncApp;
use orbit_agent::{
    protocol::{code, Error},
    scope::Scope as Guardrails,
};
use serde_json::{json, Value};

use crate::agent::{
    page::InputMode,
    snapshot::{self, Scope},
    Agents,
};

use super::common::{
    acting, acting_on, attach_to_act, check_document, forget_if_stale, lock_refs, named_tab,
    off_main, page_of, points, refuse_while_dialog_open, snapshot_space_tabs, tab_lock, tab_name,
    trouble, RefTarget, SnapshotCacheKey,
};
use super::guardrails::{check_guardrails, guardrails_of};
use super::input::{classify_locate_failure, parse_input_mode, LocateFailure};
use super::snapshot::{
    click_reply, collect_action_receipt, commit_snapshot_refs, popup_watch_counted, snapshot,
    PopupWatch, PrevSnapshotState,
};
use super::workspace::workspace_of;

#[derive(Debug)]
pub(super) struct BatchParams {
    pub(super) steps: Vec<(String, Value)>,
    pub(super) stop_on_error: bool,
    pub(super) then_snapshot: bool,
    pub(super) mode: InputMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BatchChunk {
    Sequential(usize),
    Tx {
        step_indices: Vec<usize>,
        tab: u64,
        frame_id: String,
        fuse_snapshot: bool,
    },
}

pub(super) fn parse_batch_params(params: &Value) -> Result<BatchParams, Error> {
    let batch_mode = parse_input_mode(params)?;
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
        let mut args = match step.get("args") {
            None | Some(Value::Null) => json!({}),
            Some(obj @ Value::Object(_)) => obj.clone(),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!("Step {} `args` must be an object.", idx + 1),
                ));
            }
        };
        if let Some(batch_mode_val) = params.get("mode").filter(|v| !v.is_null()) {
            if args.get("mode").is_none_or(Value::is_null) {
                args["mode"] = batch_mode_val.clone();
            }
        }
        parsed_steps.push((tool.to_string(), args));
    }

    Ok(BatchParams {
        steps: parsed_steps,
        stop_on_error,
        then_snapshot,
        mode: batch_mode,
    })
}

fn non_empty_trimmed(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn tx_step_target(
    tool: &str,
    args: &Value,
    tab: u64,
    batch_mode: InputMode,
    resolve_ref: &impl Fn(u64, &str) -> Option<String>,
) -> Option<String> {
    let effective_mode = match args.get("mode") {
        None | Some(Value::Null) => batch_mode,
        Some(_) => parse_input_mode(args).ok()?,
    };
    let eligible = match tool {
        "type" => {
            !args.get("submit").and_then(Value::as_bool).unwrap_or(false)
                && effective_mode != InputMode::Trusted
                && args.get("text").and_then(Value::as_str).is_some()
        }
        "select" => args
            .get("values")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty() && arr.iter().any(Value::is_string)),
        "scroll" => {
            args.get("direction").is_none_or(Value::is_null)
                && non_empty_trimmed(args.get("ref")).is_some()
        }
        "click" => {
            effective_mode == InputMode::Fast
                && matches!(
                    args.get("button").and_then(Value::as_str),
                    None | Some("left")
                )
                && !args.get("double").and_then(Value::as_bool).unwrap_or(false)
        }
        _ => false,
    };
    if !eligible {
        return None;
    }

    if let Some(ref_raw) = non_empty_trimmed(args.get("ref")) {
        let ref_name = ref_raw.trim_start_matches('@');
        return resolve_ref(tab, ref_name);
    }
    if tool != "scroll" && non_empty_trimmed(args.get("locator")).is_some() {
        let valid_nth = match args.get("nth") {
            None | Some(Value::Null) => true,
            Some(v) => v.is_u64(),
        };
        if valid_nth {
            return Some(String::new());
        }
    }
    None
}

pub(super) fn partition_batch_steps(
    steps: &[(String, Value)],
    default_tab: Option<u64>,
    batch_mode: InputMode,
    then_snapshot: bool,
    guardrails: &Guardrails,
    resolve_ref: impl Fn(u64, &str) -> Option<String>,
) -> Vec<BatchChunk> {
    let mut chunks = Vec::new();
    let mut current_default_tab = default_tab;
    let mut run_indices: Vec<usize> = Vec::new();
    let mut run_key: Option<(u64, String)> = None;

    let flush_run = |chunks: &mut Vec<BatchChunk>,
                     run_indices: &mut Vec<usize>,
                     run_key: &mut Option<(u64, String)>,
                     is_final: bool| {
        let Some((tab, frame_id)) = run_key.take() else {
            return;
        };
        let can_fuse = then_snapshot && is_final && (frame_id.is_empty() || frame_id == "main");
        if run_indices.len() >= 2 || (run_indices.len() == 1 && can_fuse) {
            chunks.push(BatchChunk::Tx {
                step_indices: std::mem::take(run_indices),
                tab,
                frame_id,
                fuse_snapshot: can_fuse,
            });
        } else {
            for idx in run_indices.drain(..) {
                chunks.push(BatchChunk::Sequential(idx));
            }
        }
    };

    for (idx, (tool, args)) in steps.iter().enumerate() {
        if matches!(tool.as_str(), "open" | "switch_space" | "close_tab") {
            current_default_tab = None;
        }
        let candidate = if check_guardrails(guardrails, tool, args).is_ok() {
            match named_tab(args) {
                Ok(Some(t)) => Some(t),
                Ok(None) => current_default_tab,
                Err(_) => None,
            }
            .and_then(|tab| {
                tx_step_target(tool, args, tab, batch_mode, &resolve_ref)
                    .map(|frame_id| (tab, frame_id))
            })
        } else {
            None
        };

        match candidate {
            Some((tab, frame_id)) => {
                if run_key.as_ref() == Some(&(tab, frame_id.clone())) {
                    run_indices.push(idx);
                } else {
                    flush_run(&mut chunks, &mut run_indices, &mut run_key, false);
                    run_key = Some((tab, frame_id));
                    run_indices.push(idx);
                }
            }
            None => {
                flush_run(&mut chunks, &mut run_indices, &mut run_key, false);
                chunks.push(BatchChunk::Sequential(idx));
            }
        }
    }
    flush_run(&mut chunks, &mut run_indices, &mut run_key, true);
    chunks
}

fn renderer_step_error(step_resp: &Value, locator: Option<&str>) -> (String, String) {
    if step_resp["gone"].as_bool() == Some(true) {
        return (
            code::STALE_REF.to_string(),
            "That element is no longer on the page.".to_string(),
        );
    }
    if let Some(covered) = step_resp["covered"].as_str() {
        return (
            code::FAILED.to_string(),
            format!("Blocked by another element ({covered})."),
        );
    }
    if let Some(loc) = locator {
        let err = match classify_locate_failure(loc, step_resp) {
            LocateFailure::NotFound(e) | LocateFailure::Fatal(e) => e,
        };
        return (err.code, err.message);
    }
    let msg = step_resp["message"]
        .as_str()
        .or_else(|| step_resp["error"].as_str())
        .unwrap_or("Renderer step failed.")
        .to_string();
    let err_code = match step_resp["code"].as_str() {
        Some("invalid_locator" | "invalid_selector") => code::BAD_REQUEST,
        _ => code::FAILED,
    };
    (err_code.to_string(), msg)
}

enum TxChunkOutcome {
    FallbackAll,
    Executed {
        completed_count: usize,
        stopped_early: bool,
        fused_snapshot: Option<String>,
    },
}

struct TxStepPrepared {
    pub(super) tool: String,
    pub(super) payload: Value,
    pub(super) label: String,
    pub(super) locator: Option<String>,
    pub(super) frame_offset: (f64, f64),
    pub(super) is_click: bool,
}

#[allow(clippy::too_many_arguments)]
async fn execute_tx_chunk(
    connection: u64,
    tab: u64,
    frame_id: &str,
    fuse_snapshot: bool,
    stop_on_error: bool,
    chunk_steps: &[(usize, &(String, Value))],
    results: &mut Vec<Value>,
    lines: &mut Vec<String>,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<TxChunkOutcome, Error> {
    let guardrails = cx.update(|cx| guardrails_of(connection, cx));
    for (_, (tool, args)) in chunk_steps {
        check_guardrails(&guardrails, tool, args)?;
    }

    let ph = page_of(
        connection,
        &json!({ "tab": tab_name(tab) }),
        cancel.as_ref(),
        cx,
    )
    .await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;

    let mut prepared = Vec::with_capacity(chunk_steps.len());
    let mut doc_checks: Vec<(String, String)> = Vec::new();
    let mut seen_docs: HashSet<String> = HashSet::new();

    for (_, (tool, args)) in chunk_steps {
        let mut step_obj = serde_json::Map::new();
        step_obj.insert("op".into(), json!(tool));

        let (label, locator, frame_offset) =
            if let Some(ref_raw) = non_empty_trimmed(args.get("ref")) {
                let ref_name = ref_raw.trim_start_matches('@').to_string();
                let found = cx.update(|cx| {
                    let agent = cx.global::<Agents>().agents.get(&connection)?;
                    let refs = lock_refs(&agent.refs);
                    let refs = refs.get(&tab)?;
                    let entry = refs.nodes.get(&ref_name)?;
                    match &entry.target {
                        RefTarget::Renderer {
                            frame_id: f,
                            node_id,
                            frame_offset,
                        } if f == frame_id => Some((
                            refs.document.clone(),
                            *node_id,
                            *frame_offset,
                            entry.called.clone(),
                        )),
                        _ => None,
                    }
                });
                let Some((doc, node_id, frame_offset, called)) = found else {
                    return Ok(TxChunkOutcome::FallbackAll);
                };
                if seen_docs.insert(doc.clone()) {
                    doc_checks.push((doc, ref_name));
                }
                step_obj.insert("node_id".into(), json!(node_id));
                (called, None, frame_offset)
            } else if let Some(loc) = non_empty_trimmed(args.get("locator")) {
                step_obj.insert("locator".into(), json!(loc));
                if let Some(nth) = args.get("nth").and_then(Value::as_u64) {
                    step_obj.insert("nth".into(), json!(nth));
                }
                let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(true);
                step_obj.insert("strict".into(), json!(strict));
                (
                    format!("the element matching {loc:?}"),
                    Some(loc.to_string()),
                    (0.0, 0.0),
                )
            } else {
                return Ok(TxChunkOutcome::FallbackAll);
            };

        match tool.as_str() {
            "type" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
                let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
                step_obj.insert("text".into(), json!(text));
                step_obj.insert("clear".into(), json!(clear));
            }
            "select" => {
                let wanted: Vec<String> = args
                    .get("values")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                step_obj.insert("wanted".into(), json!(wanted));
            }
            "click" => {
                let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
                step_obj.insert("force".into(), json!(force));
                step_obj.insert("watch".into(), json!(true));
            }
            "scroll" => {}
            _ => return Ok(TxChunkOutcome::FallbackAll),
        }

        prepared.push(TxStepPrepared {
            tool: tool.clone(),
            payload: Value::Object(step_obj),
            label,
            locator,
            frame_offset,
            is_click: tool == "click",
        });
    }

    let snap_opts = snapshot::Options::default();
    let mut tx_params = json!({
        "steps": prepared.iter().map(|s| s.payload.clone()).collect::<Vec<_>>(),
        "stop_on_error": stop_on_error,
    });
    if fuse_snapshot {
        tx_params["then_extract"] = json!({
            "interactive": snap_opts.interactive,
            "scope": "viewport",
            "max_refs": snap_opts.max_refs,
        });
    }

    let prev_state = if fuse_snapshot {
        cx.update(|cx| {
            let agent = cx.global::<Agents>().agents.get(&connection)?;
            let refs = lock_refs(&agent.refs);
            let refs = refs.get(&tab)?;
            Some(PrevSnapshotState {
                document: refs.document.clone(),
                cdp_map: refs.node_to_ref.clone(),
                renderer_map: refs.renderer_refs.clone(),
                next_ref: refs.next_ref,
                last_text: None,
            })
        })
    } else {
        None
    };

    let has_click = prepared.iter().any(|s| s.is_click);
    let before_tabs = snapshot_space_tabs(connection, cx);
    let before_popups = ph.bridge.popup_requests();
    let target_for_receipt = ph.target.clone();
    let bridge = Arc::clone(&ph.bridge);
    let bridge_bg = Arc::clone(&ph.bridge);
    let frame_id_owned = frame_id.to_string();
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;

    let outcome = off_main(cx, move || {
        let page = attach_to_act(&ph.target, ph.ffi, &live)?;
        for (doc, rname) in &doc_checks {
            check_document(&page, doc, rname)?;
        }
        let before_loader = page
            .cached_loader_id()
            .or_else(|| page.document().ok())
            .unwrap_or_default();
        let before_nav_seq = page.nav_seq();
        let target_frame = (!frame_id_owned.is_empty() && frame_id_owned != "main")
            .then_some(frame_id_owned.as_str());
        let resp = page
            .run_renderer_tx_with_frame(&bridge_bg, target_frame, &tx_params)
            .map_err(trouble)?;
        let navigated = resp["navigated"].as_bool() == Some(true);
        let went = if navigated {
            page.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        } else {
            None
        };
        let stopped_early = resp["stopped_early"].as_bool() == Some(true);
        let fallback_from = resp["fallback_from"].as_u64();
        let extract_doc_dialog = if !stopped_early
            && fallback_from.is_none()
            && !navigated
            && resp
                .get("extract")
                .is_some_and(|e| e["ok"].as_bool() == Some(true))
        {
            let doc = page
                .cached_loader_id()
                .or_else(|| page.document().ok())
                .unwrap_or_default();
            let dlg = page.pending_dialog();
            Some((doc, dlg))
        } else {
            None
        };
        Ok((resp, went, extract_doc_dialog))
    })
    .await;

    let (resp, went, extract_doc_dialog) = forget_if_stale(connection, tab, outcome, cx)?;
    bridge.bump_dirty();

    let navigated = resp["navigated"].as_bool() == Some(true);
    let tx_results = resp["results"].as_array().cloned().unwrap_or_default();
    let completed_count = tx_results.len().min(prepared.len());
    let stopped_early = resp["stopped_early"].as_bool() == Some(true);
    let fallback_from = resp["fallback_from"].as_u64();

    if let (Some(lx), Some(ly)) = (
        resp["last_point"]["x"].as_f64(),
        resp["last_point"]["y"].as_f64(),
    ) {
        let offset = completed_count
            .checked_sub(1)
            .and_then(|i| prepared.get(i))
            .map_or((0.0, 0.0), |s| s.frame_offset);
        let last_was_click = completed_count
            .checked_sub(1)
            .and_then(|i| prepared.get(i))
            .is_some_and(|s| s.is_click);
        points(
            connection,
            (lx + offset.0, ly + offset.1),
            last_was_click,
            cx,
        );
    }

    let receipt = if has_click || navigated {
        collect_action_receipt(
            connection,
            &target_for_receipt,
            &before_tabs,
            if navigated {
                popup_watch_counted(&bridge, before_popups)
            } else {
                PopupWatch::Never
            },
            cx,
        )
        .await
    } else {
        None
    };

    for (local_idx, step_resp) in tx_results.iter().take(completed_count).enumerate() {
        let (global_idx, _) = chunk_steps[local_idx];
        let prep = &prepared[local_idx];
        if step_resp["ok"].as_bool() == Some(true) {
            let label = match (step_resp["role"].as_str(), step_resp["name"].as_str()) {
                (Some(role), Some(name)) if !name.is_empty() && prep.locator.is_some() => {
                    format!("the {role} \"{name}\"")
                }
                _ => prep.label.clone(),
            };
            let is_last_completed = local_idx + 1 == completed_count;
            let mut step_text = match prep.tool.as_str() {
                "type" => format!("Typed into {label}."),
                "select" => {
                    let chosen: Vec<&str> = step_resp["chosen"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    format!("Chose {} in {label}.", chosen.join(", "))
                }
                "scroll" => format!("Scrolled to {label}."),
                "click" => click_reply(
                    &label,
                    if is_last_completed {
                        went.as_deref()
                    } else {
                        None
                    },
                    false,
                ),
                _ => "Done.".to_string(),
            };
            let mut step_val = json!({ "text": step_text });
            if is_last_completed {
                if let Some((ref rval, ref note)) = receipt {
                    if !note.is_empty() {
                        step_text.push_str(note);
                        step_val["text"] = Value::String(step_text.clone());
                    }
                    step_val["receipt"] = rval.clone();
                }
            }
            let first_line = step_text.lines().next().unwrap_or("Done.");
            lines.push(format!("{}. {}: {}", global_idx + 1, prep.tool, first_line));
            results.push(json!({
                "tool": prep.tool,
                "ok": true,
                "result": step_val,
            }));
        } else {
            let (err_code, err_msg) = renderer_step_error(step_resp, prep.locator.as_deref());
            lines.push(format!(
                "{}. {} FAILED ({}): {}",
                global_idx + 1,
                prep.tool,
                err_code,
                err_msg
            ));
            results.push(json!({
                "tool": prep.tool,
                "ok": false,
                "error": {
                    "code": err_code,
                    "message": err_msg,
                },
            }));
        }
    }

    let resolved_frame_id = resp
        .get("frame_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(frame_id);
    let fused_snapshot = if let (Some(extract_val), Some((doc, dialog))) =
        (resp.get("extract"), extract_doc_dialog)
    {
        let extract = snapshot::RendererExtract::from_value(extract_val);
        if should_use_fused_batch_snapshot(extract.ok, extract.iframes.len()) {
            let url = extract.url.clone();
            let title = extract.title.clone();
            let frames = vec![snapshot::RendererFrameInput {
                frame_id: resolved_frame_id.to_string(),
                is_main: true,
                url: url.clone(),
                data: extract,
            }];
            let (prev_cdp_map, prev_renderer_map, next_ref_start) = match prev_state {
                Some(prev) if prev.document == doc => {
                    (Some(prev.cdp_map), Some(prev.renderer_map), prev.next_ref)
                }
                _ => (None, None, 1),
            };
            let (mut built, next_ref) = snapshot::build_from_renderer_with_options(
                &frames,
                snap_opts,
                prev_renderer_map.as_ref(),
                next_ref_start,
            );
            if built.refs.is_empty() {
                snapshot::note_load_state(&mut built, false);
            }
            let full_text = built.text;
            let heading = format!("{title}\n{url}");
            let cache_key: SnapshotCacheKey = (
                snap_opts.interactive,
                Scope::Viewport,
                None,
                None,
                snap_opts.compact,
                snap_opts.fold_lists,
                snap_opts.max_bytes,
            );
            let cached_epoch = bridge.dirty_epoch();
            let refs = cx.update(|cx| {
                cx.global::<Agents>()
                    .agents
                    .get(&connection)
                    .map(|agent| Arc::clone(&agent.refs))
            });
            let snap_text = if let Some(refs) = refs {
                commit_snapshot_refs(
                    &refs,
                    tab,
                    doc,
                    heading,
                    full_text.clone(),
                    full_text,
                    &built.refs,
                    next_ref,
                    built.folded,
                    prev_cdp_map,
                    prev_renderer_map,
                    cache_key,
                    cached_epoch,
                    dialog.as_ref(),
                )
                .0
            } else {
                format!("{heading}\n\n{full_text}")
            };
            Some(snap_text)
        } else {
            None
        }
    } else {
        None
    };

    let _ = fallback_from;
    Ok(TxChunkOutcome::Executed {
        completed_count,
        stopped_early,
        fused_snapshot,
    })
}

/// Fused main-frame extracts from `batch(then_snapshot: true)` only cover the
/// main document; pages with child iframes must fall back to a full multi-frame
/// `snapshot` so iframe content and refs are not dropped.
pub(super) fn should_use_fused_batch_snapshot(extract_ok: bool, iframe_count: usize) -> bool {
    extract_ok && iframe_count == 0
}

#[allow(clippy::too_many_arguments)]
async fn run_sequential_step(
    connection: u64,
    idx: usize,
    step_tool: &str,
    step_args: &Value,
    stop_on_error: bool,
    results: &mut Vec<Value>,
    lines: &mut Vec<String>,
    cancel: &Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<bool, Error> {
    acting(connection, cancel.as_ref(), cx)?;
    match Box::pin(run(connection, step_tool, step_args, cancel.clone(), cx)).await {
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
            Ok(false)
        }
        Err(err) => {
            if err.code == code::STOPPED
                || err.code == code::PAUSED
                || (err.code == code::REFUSED && err.message == "Cancelled.")
            {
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
            Ok(stop_on_error)
        }
    }
}

pub(super) async fn batch(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let BatchParams {
        steps: parsed_steps,
        stop_on_error,
        then_snapshot,
        mode: batch_mode,
    } = parse_batch_params(params)?;

    let (default_tab, guardrails) = cx.update(|cx| {
        let guardrails = guardrails_of(connection, cx);
        let default_tab = workspace_of(connection, cx)
            .and_then(|(window, space_id)| window.read(cx).ok()?.agent_tab(space_id, None));
        (default_tab, guardrails)
    });

    let chunks = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection);
        partition_batch_steps(
            &parsed_steps,
            default_tab,
            batch_mode,
            then_snapshot,
            &guardrails,
            |tab, ref_name| {
                let refs = lock_refs(&agent?.refs);
                let refs = refs.get(&tab)?;
                match &refs.nodes.get(ref_name)?.target {
                    RefTarget::Renderer { frame_id, .. } => Some(frame_id.clone()),
                    RefTarget::Cdp { .. } => None,
                }
            },
        )
    });

    let mut results: Vec<Value> = Vec::with_capacity(parsed_steps.len());
    let mut lines: Vec<String> = Vec::with_capacity(parsed_steps.len());
    let mut stopped_early = false;
    let mut fused_snapshot: Option<String> = None;

    for chunk in chunks {
        match chunk {
            BatchChunk::Sequential(idx) => {
                let (ref step_tool, ref step_args) = parsed_steps[idx];
                if run_sequential_step(
                    connection,
                    idx,
                    step_tool,
                    step_args,
                    stop_on_error,
                    &mut results,
                    &mut lines,
                    &cancel,
                    cx,
                )
                .await?
                {
                    stopped_early = true;
                    break;
                }
            }
            BatchChunk::Tx {
                step_indices,
                tab,
                frame_id,
                fuse_snapshot,
            } => {
                let chunk_steps: Vec<(usize, &(String, Value))> = step_indices
                    .iter()
                    .map(|&idx| (idx, &parsed_steps[idx]))
                    .collect();
                acting(connection, cancel.as_ref(), cx)?;
                match execute_tx_chunk(
                    connection,
                    tab,
                    &frame_id,
                    fuse_snapshot,
                    stop_on_error,
                    &chunk_steps,
                    &mut results,
                    &mut lines,
                    cancel.clone(),
                    cx,
                )
                .await?
                {
                    TxChunkOutcome::FallbackAll => {
                        for &idx in &step_indices {
                            let (ref step_tool, ref step_args) = parsed_steps[idx];
                            if run_sequential_step(
                                connection,
                                idx,
                                step_tool,
                                step_args,
                                stop_on_error,
                                &mut results,
                                &mut lines,
                                &cancel,
                                cx,
                            )
                            .await?
                            {
                                stopped_early = true;
                                break;
                            }
                        }
                        if stopped_early {
                            break;
                        }
                    }
                    TxChunkOutcome::Executed {
                        completed_count,
                        stopped_early: tx_stopped,
                        fused_snapshot: snap,
                    } => {
                        if snap.is_some() {
                            fused_snapshot = snap;
                        }
                        if tx_stopped {
                            stopped_early = true;
                            break;
                        }
                        for &idx in step_indices.iter().skip(completed_count) {
                            let (ref step_tool, ref step_args) = parsed_steps[idx];
                            if run_sequential_step(
                                connection,
                                idx,
                                step_tool,
                                step_args,
                                stop_on_error,
                                &mut results,
                                &mut lines,
                                &cancel,
                                cx,
                            )
                            .await?
                            {
                                stopped_early = true;
                                break;
                            }
                        }
                        if stopped_early {
                            break;
                        }
                    }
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
        let snap_text = if let Some(text) = fused_snapshot {
            Some(text)
        } else {
            let snap = snapshot(connection, &json!({}), cancel, cx).await?;
            snap["text"].as_str().map(str::to_string)
        };
        if let Some(snap_text) = snap_text {
            summary.push_str("\n\n");
            summary.push_str(&snap_text);
            out["text"] = Value::String(summary);
            out["snapshot"] = Value::String(snap_text);
        }
    }

    Ok(out)
}
