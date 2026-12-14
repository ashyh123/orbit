use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use gpui::{AsyncApp, Entity};
use gpui_cef::{devtools::DevToolsFfi, DownloadState, RendererBridge, Webview};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{
    page::{describe_key_combo, parse_key_combo, InputMode, Page, Trouble},
    replies, Agents,
};

use super::common::{
    acting, acting_on, attach_to_act, bad_request, check_document, failed, forget_if_stale,
    lock_refs, off_main, opt_str, page_of, points, refuse_while_dialog_open, snapshot_space_tabs,
    tab_lock, trouble, validate_write_path, RefTarget, FOLLOW,
};
use super::snapshot::{
    click_reply, collect_action_receipt, popup_watch_counted, wants_snapshot,
    with_optional_snapshot, PopupWatch,
};

pub(super) struct ElementTarget {
    pub(super) tab: u64,
    pub(super) target: String,
    pub(super) ffi: Option<Arc<DevToolsFfi>>,
    pub(super) bridge: Arc<RendererBridge>,
    pub(super) webview: Entity<Webview>,
    pub(super) document: Option<String>,
    pub(super) ref_target: RefTarget,
    pub(super) called: String,
    pub(super) ref_name: String,
}

/// Resolves a call's `ref` from `TabRefs` without a DevTools round-trip.
/// Callers verify `document` inside their own single `off_main` closure.
pub(super) async fn element(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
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
    let ph = page_of(connection, params, cancel, cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab = ph.tab;
    let known = cx.update(|cx| {
        let agent = cx.global::<Agents>().agents.get(&connection)?;
        let refs = lock_refs(&agent.refs);
        let refs = refs.get(&tab)?;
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
            format!(
                "There is no ref {name} from your latest snapshot of this tab. Take a snapshot first."
            ),
        ));
    };
    Ok(ElementTarget {
        tab,
        target: ph.target,
        ffi: ph.ffi,
        bridge: ph.bridge,
        webview: ph.webview,
        document: Some(document),
        ref_target,
        called,
        ref_name: name,
    })
}

fn format_ambiguous_locator_error(locator: &str, resp: &Value) -> Error {
    let count = resp["count"].as_u64().unwrap_or(0);
    let names: Vec<String> = resp["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let role = c["role"].as_str().unwrap_or("element");
            let name = c["name"].as_str().unwrap_or_default();
            if name.is_empty() {
                role.to_string()
            } else {
                format!("{role} \"{name}\"")
            }
        })
        .collect();
    let detail = if names.is_empty() {
        String::new()
    } else {
        format!(": {}", names.join(", "))
    };
    Error::new(
        code::FAILED,
        format!(
            "Ambiguous locator {locator:?}: matched {count} elements{detail}. \
             Pass `nth` or narrow the locator."
        ),
    )
}

fn interpret_renderer_locate_response(
    page: &Page,
    locator: &str,
    resp: &Value,
) -> Result<(RefTarget, String), Error> {
    if resp["ok"].as_bool() == Some(true) {
        let frame_id = resp["frame_id"].as_str().unwrap_or("main").to_string();
        let node_id = resp["node_id"]
            .as_u64()
            .ok_or_else(|| failed("Renderer locate returned no node_id."))?
            as u32;
        let ox = resp["frame_offset"]["x"].as_f64().unwrap_or(0.0);
        let oy = resp["frame_offset"]["y"].as_f64().unwrap_or(0.0);
        let role = resp["role"].as_str().unwrap_or("element");
        let name = resp["name"].as_str().unwrap_or_default();
        let called = if name.is_empty() {
            format!("the {role} matching {locator:?}")
        } else {
            format!("the {role} \"{name}\"")
        };
        return Ok((
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset: (ox, oy),
            },
            called,
        ));
    }
    match classify_locate_failure(locator, resp) {
        LocateFailure::NotFound(err) => {
            if let Ok(Some(node)) = page.locate_via_cdp_pierce(locator) {
                return Ok((
                    RefTarget::Cdp {
                        node,
                        child_session: None,
                    },
                    format!("the element matching {locator:?}"),
                ));
            }
            Err(err)
        }
        LocateFailure::Fatal(err) => Err(err),
    }
}

/// A renderer `locate` response that did not resolve to an element.
#[derive(Debug)]
pub(super) enum LocateFailure {
    /// Nothing matched; the caller may still try the CDP pierce fallback.
    NotFound(Error),
    /// Ambiguous match, malformed locator, or a renderer exception.
    Fatal(Error),
}

/// Maps a non-`ok` renderer `locate` response to an agent error. Only the
/// renderer's explicit `invalid_locator` / `invalid_selector` codes are the
/// caller's fault; a renderer exception (`{ok:false, error}`) is reported as
/// a failure with its real message instead of being blamed on the locator.
pub(super) fn classify_locate_failure(locator: &str, resp: &Value) -> LocateFailure {
    let message = resp["message"].as_str().map(str::to_string);
    match resp["code"].as_str() {
        Some("ambiguous") => LocateFailure::Fatal(format_ambiguous_locator_error(locator, resp)),
        Some("not_found") => LocateFailure::NotFound(failed(
            message.unwrap_or_else(|| format!("No element matched locator {locator:?}.")),
        )),
        Some("invalid_locator" | "invalid_selector") => LocateFailure::Fatal(Error::new(
            code::BAD_REQUEST,
            message.unwrap_or_else(|| format!("Invalid locator {locator:?}.")),
        )),
        _ => {
            let detail = resp["error"]
                .as_str()
                .map(str::to_string)
                .or(message)
                .unwrap_or_else(|| "unexpected renderer response".to_string());
            LocateFailure::Fatal(failed(format!(
                "Could not resolve locator {locator:?}: {detail}"
            )))
        }
    }
}

/// Resolves an element by either `ref` (from `snapshot`) or direct semantic
/// `locator` (`text=...`, `role:...`, `css:...`, `href:...`) with renderer-first
/// lookup and Closed Shadow DOM CDP pierce fallback.
async fn resolve_element(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<ElementTarget, Error> {
    if params
        .get("ref")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return element(connection, params, cancel, cx).await;
    }
    let locator = params
        .get("locator")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "Provide either `ref` (from `snapshot`, such as e12) or `locator`.",
            )
        })?
        .to_string();
    let nth =
        match params.get("nth") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| {
                Error::new(code::BAD_REQUEST, "`nth` must be a non-negative integer.")
            })? as usize),
        };
    let strict = params
        .get("strict")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let ph = page_of(connection, params, cancel, cx).await?;
    refuse_while_dialog_open(&ph.target)?;
    let tab = ph.tab;
    let target = ph.target.clone();
    let ffi = ph.ffi.clone();
    let bridge = Arc::clone(&ph.bridge);
    let live = acting_on(connection, tab, cancel, cx)?;
    let loc_bg = locator.clone();

    let (ref_target, called) = off_main(cx, move || {
        let page = attach_to_act(&target, ffi, &live)?;
        match page.locate_in_renderer(&bridge, &loc_bg, nth, strict) {
            Ok(resp) => interpret_renderer_locate_response(&page, &loc_bg, &resp),
            Err(err) => {
                if let Ok(Some(node)) = page.locate_via_cdp_pierce(&loc_bg) {
                    return Ok((
                        RefTarget::Cdp {
                            node,
                            child_session: None,
                        },
                        format!("the element matching {loc_bg:?}"),
                    ));
                }
                Err(trouble(err))
            }
        }
    })
    .await?;

    Ok(ElementTarget {
        tab,
        target: ph.target,
        ffi: ph.ffi,
        bridge: ph.bridge,
        webview: ph.webview,
        document: None,
        ref_target,
        called,
        ref_name: locator,
    })
}

pub(super) fn parse_input_mode(params: &Value) -> Result<InputMode, Error> {
    match params.get("mode") {
        None | Some(Value::Null) => Ok(InputMode::Auto),
        Some(Value::String(s)) => match s.as_str() {
            "auto" => Ok(InputMode::Auto),
            "trusted" => Ok(InputMode::Trusted),
            "fast" => Ok(InputMode::Fast),
            _ => Err(Error::new(
                code::BAD_REQUEST,
                format!("{s:?} is not valid for `mode`. Use \"auto\", \"trusted\", or \"fast\"."),
            )),
        },
        Some(other) => Err(Error::new(
            code::BAD_REQUEST,
            format!("{other} is not valid for `mode`. Use \"auto\", \"trusted\", or \"fast\"."),
        )),
    }
}

struct ActionContext {
    pub(super) tab: u64,
    pub(super) called: String,
    pub(super) target: String,
    pub(super) bridge: Arc<RendererBridge>,
    pub(super) before_tabs: Vec<u64>,
    pub(super) before_popups: u64,
}

async fn run_element_action<T: Send + 'static>(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    use_resolve: bool,
    dirty: bool,
    cx: &mut AsyncApp,
    op: impl FnOnce(&Page, &ElementTarget) -> Result<T, Trouble> + Send + 'static,
) -> Result<(ActionContext, T), Error> {
    let el = if use_resolve {
        resolve_element(connection, params, cancel, cx).await?
    } else {
        element(connection, params, cancel, cx).await?
    };
    let tab = el.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let ctx = ActionContext {
        tab,
        called: el.called.clone(),
        target: el.target.clone(),
        bridge: Arc::clone(&el.bridge),
        before_tabs: snapshot_space_tabs(connection, cx),
        before_popups: el.bridge.popup_requests(),
    };
    let live = acting_on(connection, tab, cancel, cx)?;
    let outcome = off_main(cx, move || {
        let page = attach_to_act(&el.target, el.ffi.clone(), &live)?;
        if let Some(ref doc) = el.document {
            check_document(&page, doc, &el.ref_name)?;
        }
        op(&page, &el).map_err(trouble)
    })
    .await;
    let val = forget_if_stale(connection, tab, outcome, cx)?;
    if dirty {
        ctx.bridge.bump_dirty();
    }
    Ok((ctx, val))
}

async fn run_tab_action<T: Send + 'static>(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
    op: impl FnOnce(&Page) -> Result<T, Error> + Send + 'static,
) -> Result<(ActionContext, T), Error> {
    let ph = page_of(connection, params, cancel, cx).await?;
    let tab = ph.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let ctx = ActionContext {
        tab,
        called: "what has the keyboard".to_string(),
        target: ph.target.clone(),
        bridge: Arc::clone(&ph.bridge),
        before_tabs: snapshot_space_tabs(connection, cx),
        before_popups: ph.bridge.popup_requests(),
    };
    let live = acting_on(connection, tab, cancel, cx)?;
    let val = off_main(cx, move || {
        let page = attach_to_act(&ph.target, ph.ffi, &live)?;
        op(&page)
    })
    .await?;
    ctx.bridge.bump_dirty();
    Ok((ctx, val))
}

pub(super) async fn click(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let mode = parse_input_mode(params)?;
    let button = match opt_str(params, "button") {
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
    let (ctx, (x, y, went)) = run_element_action(
        connection,
        params,
        cancel.as_ref(),
        true,
        true,
        cx,
        move |page, el| match el.ref_target.clone() {
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            } => page.click_renderer_node(
                &el.bridge,
                &frame_id,
                node_id,
                frame_offset,
                button,
                double,
                force,
                mode,
            ),
            RefTarget::Cdp {
                node,
                child_session,
            } => page.click_node_in(child_session.as_deref(), node, button, double, force),
        },
    )
    .await?;
    points(connection, (x, y), true, cx);
    // A middle or right click opens tabs through `on_open_url_from_tab`,
    // which is not tied to the click's acknowledgement.
    let popup_watch = if button == "left" {
        popup_watch_counted(&ctx.bridge, ctx.before_popups)
    } else {
        PopupWatch::Linger
    };
    let receipt =
        collect_action_receipt(connection, &ctx.target, &ctx.before_tabs, popup_watch, cx).await;
    let text = click_reply(&ctx.called, went.as_deref(), wants_snapshot(params));
    with_optional_snapshot(connection, ctx.tab, params, text, receipt, cancel, cx).await
}

pub(super) async fn type_text(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let mode = parse_input_mode(params)?;
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_request("`text` is what to type."))?
        .to_string();
    let clear = params
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let submit = params
        .get("submit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_target = opt_str(params, "ref").is_some_and(|s| !s.trim().is_empty())
        || opt_str(params, "locator").is_some_and(|s| !s.trim().is_empty());
    let text_typed = text.clone();
    let (ctx, (at, went, readback)) = if has_target {
        run_element_action(
            connection,
            params,
            cancel.as_ref(),
            true,
            true,
            cx,
            move |page, el| match el.ref_target.clone() {
                RefTarget::Renderer {
                    frame_id,
                    node_id,
                    frame_offset,
                } => page.type_renderer_node(
                    &el.bridge,
                    &frame_id,
                    node_id,
                    frame_offset,
                    &text,
                    clear,
                    submit,
                    mode,
                ),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page.type_into_in(child_session.as_deref(), Some(node), &text, clear, submit),
            },
        )
        .await?
    } else {
        run_tab_action(connection, params, cancel.as_ref(), cx, move |page| {
            page.type_into_in(None, None, &text, clear, submit)
                .map_err(trouble)
        })
        .await?
    };
    if let Some(at) = at {
        points(connection, at, false, cx);
    }
    let receipt = collect_action_receipt(
        connection,
        &ctx.target,
        &ctx.before_tabs,
        if submit {
            popup_watch_counted(&ctx.bridge, ctx.before_popups)
        } else {
            PopupWatch::Never
        },
        cx,
    )
    .await;
    let name = ctx.called;
    let tab = ctx.tab;
    let then = if submit { ", and pressed Enter" } else { "" };
    let went = went.map_or(String::new(), |to| format!(" The page went to {to}."));
    let warning = readback
        .as_ref()
        .and_then(|field| replies::type_readback_warning(&name, &text_typed, clear, field));
    let msg = match warning {
        Some(warning) => format!("{warning}{went}"),
        None => format!("Typed into {name}{then}.{went}"),
    };
    with_optional_snapshot(connection, tab, params, msg, receipt, cancel, cx).await
}

pub(super) fn parse_press_params(params: &Value) -> Result<(String, Vec<String>, String), Error> {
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
            ));
        }
    };
    let (key, modifiers) = parse_key_combo(raw_key, &raw_modifiers);
    Ok((key, modifiers, action))
}

pub(super) async fn press(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (key, modifiers, action) = parse_press_params(params)?;
    let pressed = describe_key_combo(&key, &modifiers);
    let action_label = action.clone();
    let (ctx, went) = run_tab_action(connection, params, cancel.as_ref(), cx, move |page| {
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
    let receipt = collect_action_receipt(
        connection,
        &ctx.target,
        &ctx.before_tabs,
        popup_watch_counted(&ctx.bridge, ctx.before_popups),
        cx,
    )
    .await;
    let went = went.map_or(String::new(), |to| format!(" The page went to {to}."));
    let verb = match action_label.as_str() {
        "down" => "Held down",
        "up" => "Released",
        _ => "Pressed",
    };
    let msg = format!("{verb} {pressed}.{went}");
    with_optional_snapshot(connection, ctx.tab, params, msg, receipt, cancel, cx).await
}

fn scroll_delta(direction: &str, amount: f64) -> (f64, f64) {
    match direction {
        "up" => (0., -amount),
        "left" => (-amount, 0.),
        "right" => (amount, 0.),
        _ => (0., amount),
    }
}

pub(super) async fn scroll(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let amount = params.get("amount").and_then(Value::as_f64).unwrap_or(600.);
    if params.get("ref").is_some() {
        if let Some(direction) = opt_str(params, "direction") {
            let (dx, dy) = scroll_delta(direction, amount);
            let (ctx, (at, report)) = run_element_action(
                connection,
                params,
                cancel.as_ref(),
                false,
                true,
                cx,
                move |page, el| {
                    let at = match el.ref_target.clone() {
                        RefTarget::Renderer {
                            frame_id,
                            node_id,
                            frame_offset,
                        } => {
                            let (x, y) =
                                page.renderer_node_center(&el.bridge, &frame_id, node_id)?;
                            (x + frame_offset.0, y + frame_offset.1)
                        }
                        RefTarget::Cdp {
                            node,
                            child_session,
                        } => page.middle_of_in(child_session.as_deref(), node)?,
                    };
                    let report = page.scroll_at(at, dx, dy)?;
                    Ok((at, report))
                },
            )
            .await?;
            points(connection, at, false, cx);
            let msg = crate::agent::scroll_settle::describe(
                Some(ctx.called.as_str()),
                direction,
                amount,
                report,
            );
            return with_optional_snapshot(connection, ctx.tab, params, msg, None, cancel, cx)
                .await;
        }
        let (ctx, _) = run_element_action(
            connection,
            params,
            cancel.as_ref(),
            false,
            true,
            cx,
            move |page, el| match el.ref_target.clone() {
                RefTarget::Renderer {
                    frame_id, node_id, ..
                } => page.scroll_renderer_node(&el.bridge, &frame_id, node_id),
                RefTarget::Cdp {
                    node,
                    child_session,
                } => page.scroll_to_in(child_session.as_deref(), node),
            },
        )
        .await?;
        let msg = format!("Scrolled to {}.", ctx.called);
        return with_optional_snapshot(connection, ctx.tab, params, msg, None, cancel, cx).await;
    }
    let direction = opt_str(params, "direction").unwrap_or("down");
    let (dx, dy) = scroll_delta(direction, amount);
    let (ctx, report) = run_tab_action(connection, params, cancel.as_ref(), cx, move |page| {
        page.scroll_by(dx, dy).map_err(trouble)
    })
    .await?;
    let msg = crate::agent::scroll_settle::describe(None, direction, amount, report);
    with_optional_snapshot(connection, ctx.tab, params, msg, None, cancel, cx).await
}

pub(super) async fn select(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let wanted: Vec<String> = params
        .get("values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if wanted.is_empty() {
        return Err(bad_request(
            "`values` lists the options to choose, by value or label.",
        ));
    }
    let (ctx, chosen) = run_element_action(
        connection,
        params,
        cancel.as_ref(),
        true,
        true,
        cx,
        move |page, el| match el.ref_target.clone() {
            RefTarget::Renderer {
                frame_id, node_id, ..
            } => page.select_renderer_node(&el.bridge, &frame_id, node_id, &wanted),
            RefTarget::Cdp {
                node,
                child_session,
            } => page.select_in(child_session.as_deref(), node, &wanted),
        },
    )
    .await?;
    let receipt = collect_action_receipt(
        connection,
        &ctx.target,
        &ctx.before_tabs,
        PopupWatch::Never,
        cx,
    )
    .await;
    let msg = format!("Chose {} in {}.", chosen.join(", "), ctx.called);
    with_optional_snapshot(connection, ctx.tab, params, msg, receipt, cancel, cx).await
}

pub(super) async fn hover(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (ctx, at) = run_element_action(
        connection,
        params,
        cancel.as_ref(),
        true,
        true,
        cx,
        move |page, el| match el.ref_target.clone() {
            RefTarget::Renderer {
                frame_id,
                node_id,
                frame_offset,
            } => page.hover_renderer_node(&el.bridge, &frame_id, node_id, frame_offset),
            RefTarget::Cdp {
                node,
                child_session,
            } => page.hover_node_in(child_session.as_deref(), node),
        },
    )
    .await?;
    points(connection, at, false, cx);
    Ok(json!({ "text": format!("The pointer is over {}.", ctx.called) }))
}

pub(super) fn parse_dialog_params(params: &Value) -> (bool, Option<String>) {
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

pub(super) async fn dialog_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (accept, prompt_text) = parse_dialog_params(params);
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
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

pub(super) fn parse_paste_params(params: &Value) -> Result<(String, Option<String>), Error> {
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

pub(super) async fn paste(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (text, html) = parse_paste_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab_mutex = tab_lock(ph.tab);
    let _tab_guard = tab_mutex.lock().await;
    let bridge = ph.bridge;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .paste(&text, html.as_deref())
            .map_err(trouble)
    })
    .await?;
    bridge.bump_dirty();
    Ok(json!({ "text": "Pasted." }))
}

pub(super) fn parse_upload_files(params: &Value) -> Result<Vec<String>, Error> {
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

pub(super) async fn upload(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let files = parse_upload_files(params)?;
    let count = files.len();
    if params.get("ref").is_some() {
        let el = element(connection, params, cancel.as_ref(), cx).await?;
        let tab = el.tab;
        let tab_mutex = tab_lock(tab);
        let _tab_guard = tab_mutex.lock().await;
        let name = el.called;
        let bridge = Arc::clone(&el.bridge);
        let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
        let outcome = off_main(cx, move || {
            let page = attach_to_act(&el.target, el.ffi, &live)?;
            if let Some(ref doc) = el.document {
                check_document(&page, doc, &el.ref_name)?;
            }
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
        with_optional_snapshot(connection, tab, params, msg, None, cancel, cx).await
    } else {
        let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
        let tab = ph.tab;
        let tab_mutex = tab_lock(tab);
        let _tab_guard = tab_mutex.lock().await;
        let bridge = ph.bridge;
        let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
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
        with_optional_snapshot(connection, tab, params, msg, None, cancel, cx).await
    }
}

pub(super) fn downloads_tool(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    crate::agent::native_tools::downloads(connection, params, cancel, cx)
}

pub(super) fn parse_wait_for_download_params(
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
        Some(Value::String(s)) => Some(validate_write_path(s)?),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`save_as` must be a file or directory path string.",
            ));
        }
    };
    Ok((Duration::from_millis(timeout_ms), since_key, save_as))
}

pub(super) fn default_download_dir_override() -> PathBuf {
    let dir = crate::dev::var_os("ORBIT_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .or_else(|| crate::settings::current().downloads_dir.clone())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads")))
        .unwrap_or_else(std::env::temp_dir);
    let mut path = dir.into_os_string();
    let sep = std::path::MAIN_SEPARATOR.to_string();
    if !path.to_string_lossy().ends_with(&sep) {
        path.push(&sep);
    }
    PathBuf::from(path)
}

/// RAII guard that clears an armed `save_as` download override if
/// `wait_for_download` times out, errors, is cancelled, or is dropped before a
/// new download consumes it.
struct SaveAsResetGuard {
    webview: Option<gpui::WeakEntity<Webview>>,
    cx: AsyncApp,
}

impl SaveAsResetGuard {
    fn new(webview: &Entity<Webview>, cx: &AsyncApp) -> Self {
        Self {
            webview: Some(webview.downgrade()),
            cx: cx.clone(),
        }
    }

    fn disarm(&mut self) {
        self.webview = None;
    }

    fn reset_now(&mut self, cx: &mut AsyncApp) {
        if let Some(weak) = self.webview.take() {
            let fallback = default_download_dir_override();
            cx.update(|cx| {
                if let Some(webview) = weak.upgrade() {
                    webview.read(cx).set_next_download_path(&fallback);
                }
            });
        }
    }
}

impl Drop for SaveAsResetGuard {
    fn drop(&mut self) {
        if let Some(weak) = self.webview.take() {
            let fallback = default_download_dir_override();
            self.cx
                .spawn(async move |cx| {
                    cx.update(|cx| {
                        if let Some(webview) = weak.upgrade() {
                            webview.read(cx).set_next_download_path(&fallback);
                        }
                    });
                })
                .detach();
        }
    }
}

pub(super) async fn wait_for_download(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (timeout, since_key, save_as) = parse_wait_for_download_params(params)?;
    let mut save_as_guard = if let Some(ref dest) = save_as {
        let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
        let _live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
        cx.update(|cx| ph.webview.read(cx).set_next_download_path(dest));
        Some(SaveAsResetGuard::new(&ph.webview, cx))
    } else {
        None
    };

    let (baseline_max, active_keys) = cx.update(|cx| {
        let downloads = crate::downloads::Downloads::global(cx);
        let list = downloads.read(cx).list();
        let max_key = list.max_key();
        let active: HashSet<u64> = list
            .items()
            .iter()
            .filter(|item| item.is_active())
            .map(|item| item.key)
            .collect();
        (max_key, active)
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Err(err) = acting(connection, cancel.as_ref(), cx) {
            if let Some(guard) = save_as_guard.as_mut() {
                guard.reset_now(cx);
            }
            return Err(err);
        }
        let found = cx.update(|cx| {
            let downloads = crate::downloads::Downloads::global(cx);
            let list = downloads.read(cx).list();
            for item in list.items() {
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
                        return Some((
                            item.key,
                            Ok(json!({
                                "key": item.key,
                                "name": name,
                                "url": item.url,
                                "path": path,
                                "state": "complete",
                                "received": item.received,
                                "total": item.total,
                                "text": format!("Downloaded {name} to {path} ({} bytes).", item.received),
                            })),
                        ));
                    }
                    DownloadState::Failed => {
                        return Some((
                            item.key,
                            Err(failed(format!("Download failed: {}.", item.name()))),
                        ));
                    }
                    DownloadState::Cancelled => {
                        return Some((
                            item.key,
                            Err(failed(format!("Download cancelled: {}.", item.name()))),
                        ));
                    }
                    DownloadState::InProgress | DownloadState::Paused => {}
                }
            }
            None
        });

        if let Some((matched_key, outcome)) = found {
            if let Some(guard) = save_as_guard.as_mut() {
                if !active_keys.contains(&matched_key) {
                    guard.disarm();
                } else {
                    guard.reset_now(cx);
                }
            }
            return outcome;
        }
        if std::time::Instant::now() >= deadline {
            if let Some(guard) = save_as_guard.as_mut() {
                guard.reset_now(cx);
            }
            return Err(failed("Timed out waiting for download."));
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct MouseParams {
    pub(super) action: String,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) button: String,
    pub(super) double: bool,
    pub(super) delta_x: f64,
    pub(super) delta_y: f64,
    pub(super) modifiers: Vec<String>,
}

pub(super) fn parse_mouse_params(params: &Value) -> Result<MouseParams, Error> {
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
            ));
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

pub(super) async fn mouse_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let mp = parse_mouse_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab = ph.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let bridge = ph.bridge;
    let target_for_receipt = ph.target.clone();
    let before_tabs = snapshot_space_tabs(connection, cx);
    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
    let action_label = mp.action.clone();
    let at = (mp.x, mp.y);
    points(
        connection,
        at,
        mp.action == "click" || mp.action == "down",
        cx,
    );
    let may_popup = mp.action == "click" || mp.action == "up";
    let before_popups = bridge.popup_requests();
    let button = mp.button.clone();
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
    let receipt = collect_action_receipt(
        connection,
        &target_for_receipt,
        &before_tabs,
        if !may_popup {
            PopupWatch::Never
        } else if button == "left" {
            popup_watch_counted(&bridge, before_popups)
        } else {
            PopupWatch::Linger
        },
        cx,
    )
    .await;
    let msg = format!("Mouse {action_label} at ({:.0}, {:.0}).", at.0, at.1);
    with_optional_snapshot(connection, tab, params, msg, receipt, cancel, cx).await
}

#[derive(Debug, PartialEq)]
pub(super) enum DragEndpoint {
    Ref(String),
    Coords(f64, f64),
}

#[derive(Debug, PartialEq)]
pub(super) struct DragParams {
    pub(super) source: DragEndpoint,
    pub(super) target: DragEndpoint,
    pub(super) steps: usize,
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

pub(super) fn parse_drag_and_drop_params(params: &Value) -> Result<DragParams, Error> {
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
        let refs = lock_refs(&agent.refs);
        let refs = refs.get(&tab)?;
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

pub(super) async fn drag_and_drop_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let dp = parse_drag_and_drop_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab = ph.tab;
    let tab_mutex = tab_lock(tab);
    let _tab_guard = tab_mutex.lock().await;
    let bridge = Arc::clone(&ph.bridge);
    let target_for_receipt = ph.target.clone();
    let before_tabs = snapshot_space_tabs(connection, cx);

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

    let live = acting_on(connection, tab, cancel.as_ref(), cx)?;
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
    let receipt = collect_action_receipt(
        connection,
        &target_for_receipt,
        &before_tabs,
        PopupWatch::Never,
        cx,
    )
    .await;
    let msg = format!(
        "Dragged from ({:.0}, {:.0}) to ({:.0}, {:.0}).",
        start.0, start.1, end.0, end.1
    );
    with_optional_snapshot(connection, tab, params, msg, receipt, cancel, cx).await
}
