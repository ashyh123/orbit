//! What each of an agent's tools does: the window's part on the main thread,
//! the page's part ([`super::page`]) off it, and the answer the agent reads.
//!
//! A tool takes as long as its page does, so each call runs as a task of its
//! own and answers when it is done.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use futures::FutureExt as _;
use gpui::{App, AsyncApp};
use orbit_agent::protocol::{code, Error, Request};
use serde_json::Value;

use crate::agent::Agents;

mod auth;
mod batch;
mod common;
mod eval;
mod guardrails;
mod input;
mod network;
mod snapshot;
mod tabs;
mod tasks;
#[cfg(test)]
mod tests;
mod wait;
mod workspace;

pub(crate) use self::auth::is_tab_auth_sealed;
#[allow(unused_imports)]
pub(crate) use self::common::validate_write_path;
pub use self::common::TabRefs;
#[allow(unused_imports)]
pub(super) use self::common::{
    bad_request, check_cancel, failed, gone, named_tab, opt_str, parse_tab_id, req_str, tab_name,
    touch_call_from_fast_router,
};
pub(crate) use self::common::{evict_tab_lock, tab_is_locked};
pub(super) use self::eval::run_eval_blocking;
pub(super) use self::network::run_network_list_or_body_blocking;
pub(super) use self::snapshot::{run_read_blocking, run_snapshot_with_refs};
pub(super) use self::wait::run_wait_blocking;

use self::auth::auth_tool;
use self::batch::batch;
use self::common::{may_act, note_call, off_main, refuse_while_dialog_open, says, tell_woken};
use self::eval::{cdp_tool, eval_js};
use self::guardrails::{
    check_guardrails, guardrails_of, hold_to_guardrails, refuse_if_stopped_or_closed,
};
use self::input::{
    click, dialog_tool, downloads_tool, drag_and_drop_tool, hover, mouse_tool, paste, press,
    scroll, select, type_text, upload, wait_for_download,
};
use self::network::{console_tool, cookies_tool, fetch_url, network_tool};
use self::snapshot::{pdf_tool, read_page, screenshot, snapshot};
use self::tabs::{close_tab, navigate, open, set_audio_muted_tool, tabs};
use self::tasks::task_tool;
use self::wait::wait;
use self::workspace::{hand_off, release, switch_space, take_over, wait_for_control, workspace_of};

/// Runs `request`, one of the tools that takes a window, and answers it.
pub fn start(
    connection: u64,
    request: Request,
    slow_guard: Option<crate::agent::fast_router::SlowPendingGuard>,
    cx: &mut App,
) {
    let allowed = if request.method == "wait_for_control" {
        refuse_if_stopped_or_closed(connection, true, cx)
    } else {
        may_act(connection, cx).map(|_| ())
    };
    if let Err(stopped) = allowed {
        drop(slow_guard);
        crate::agent::reply(connection, request.id, Err(stopped), cx);
        return;
    }
    hold_to_guardrails(connection, cx);
    let cancel = Arc::new(AtomicBool::new(false));
    cx.global_mut::<Agents>()
        .in_flight
        .insert((connection, request.id), Arc::clone(&cancel));
    says(connection, doing(&request.method), cx);
    note_call(connection, cx);
    let began = std::time::Instant::now();
    cx.spawn(async move |cx| {
        let outcome = run(
            connection,
            &request.method,
            &request.params,
            Some(cancel),
            cx,
        )
        .await;
        let (outcome, audit_rec) = cx.update(|cx| {
            cx.global_mut::<Agents>()
                .in_flight
                .remove(&(connection, request.id));
            says(connection, "Idle", cx);
            note_call(connection, cx);
            let outcome = outcome.map(|value| tell_woken(connection, value, cx));
            let audit_rec = super::audit::prepare(
                connection,
                &request.method,
                &request.params,
                &outcome,
                began.elapsed(),
                cx,
            );
            (outcome, audit_rec)
        });
        if let Some(rec) = audit_rec {
            let _ = off_main(cx, move || {
                super::audit::write_prepared(rec);
                Ok(())
            })
            .await;
        }
        drop(slow_guard);
        cx.update(|cx| crate::agent::reply(connection, request.id, outcome, cx));
    })
    .detach();
}

fn tool_label(method: &str) -> Option<&'static str> {
    Some(match method {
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
        "switch_space" => "Changing space",
        "take_over" => "Taking over window",
        "paste" => "Pasting text",
        "upload" => "Uploading files",
        "downloads" => "Managing downloads",
        "wait_for_download" => "Waiting for a download",
        "mouse" => "Moving the mouse",
        "drag_and_drop" => "Dragging and dropping",
        "hand_off" => "Handing off to you",
        "wait_for_control" => "Waiting for you",
        "cdp" => "Running CDP command",
        "cookies" => "Managing cookies",
        "auth" => "Using credential vault",
        "pdf" => "Saving PDF",
        "set_audio_muted" => "Toggling tab audio",
        "task" => "Managing tasks",
        "release" => "Releasing workspace",
        "space" => "Managing spaces",
        "split" => "Managing split view",
        "pins" => "Managing pins",
        "history" => "Browsing history",
        "extensions" => "Managing extensions",
        _ => return None,
    })
}

/// What the strip says while a tool runs.
pub(super) fn doing(method: &str) -> &'static str {
    tool_label(method).unwrap_or("Working")
}

/// Whether `method` is a tool this file does.
pub fn does(method: &str) -> bool {
    tool_label(method).is_some()
}

/// Whether `method` with `params` hits a page and therefore hangs until
/// timeout if a JavaScript modal dialog is open on that tab.
fn hits_page_while_dialog_open(method: &str, params: &Value) -> bool {
    match method {
        "read" | "snapshot" | "click" | "type" | "press" | "scroll" | "select" | "hover"
        | "wait" | "screenshot" | "eval" | "fetch" | "paste" | "upload" | "mouse"
        | "drag_and_drop" | "pdf" | "navigate" => true,
        "cookies" => matches!(
            params.get("action").and_then(Value::as_str),
            Some("export_state" | "import_state")
        ),
        "auth" => matches!(
            params.get("action").and_then(Value::as_str),
            Some("login" | "fill")
        ),
        _ => false,
    }
}

fn target_tab_id_for_call(connection: u64, params: &Value, cx: &mut AsyncApp) -> Option<u64> {
    let named = named_tab(params).ok()?;
    let (window, space_id) = cx.update(|cx| workspace_of(connection, cx))?;
    window
        .update(cx, |this, _, _| this.agent_tab(space_id, named))
        .ok()
        .flatten()
}

/// Returns the DevTools target id of the tab `params` addresses if it already
/// has a live webview, without waiting for navigation or sleeping tabs.
fn live_target_for_call(connection: u64, params: &Value, cx: &mut AsyncApp) -> Option<String> {
    let named = named_tab(params).ok()?;
    let (window, space_id) = cx.update(|cx| workspace_of(connection, cx))?;
    window
        .update(cx, |this, _, cx| {
            let tab = this.agent_tab(space_id, named)?;
            this.agent_tab_target(tab, cx)
        })
        .ok()
        .flatten()
}

fn current_page_url_for_call(connection: u64, params: &Value, cx: &mut AsyncApp) -> Option<String> {
    let named = named_tab(params).ok()?;
    let (window, space_id) = cx.update(|cx| workspace_of(connection, cx))?;
    window
        .update(cx, |this, _, cx| {
            let tab = this.agent_tab(space_id, named)?;
            this.agent_tab_address(space_id, tab, cx)
        })
        .ok()
        .flatten()
        .filter(|url| !url.is_empty())
}
pub(super) async fn run(
    connection: u64,
    method: &str,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    // Here, not in `start`, so each of a batch's steps is checked too.
    let guardrails = cx.update(|cx| guardrails_of(connection, cx));
    check_guardrails(&guardrails, method, params)?;
    let settings = crate::settings::current();
    let current_page_url = current_page_url_for_call(connection, params, cx);
    match crate::agent::policy::evaluate_tool_call(
        &settings.agent_policy(),
        method,
        params,
        current_page_url.as_deref(),
    ) {
        crate::agent::policy::PolicyDecision::Allow => {}
        crate::agent::policy::PolicyDecision::Deny { message, .. } => {
            return Err(Error::new(code::REFUSED, message));
        }
        crate::agent::policy::PolicyDecision::Confirm {
            summary, detail, ..
        } => {
            let target_window = cx.update(|cx| {
                workspace_of(connection, cx)
                    .or_else(|| crate::browser::frontmost_window(cx).map(|w| (w, None)))
            });
            let Some((window, space_id)) = target_window else {
                return Err(Error::new(
                    code::REFUSED,
                    "Approval required but no browser window is available.",
                ));
            };
            let (tx, rx) = futures::channel::oneshot::channel::<bool>();
            if window
                .update(cx, |bw, win, cx| {
                    bw.agent_request_approval(space_id, summary, detail, tx, win, cx);
                })
                .is_err()
            {
                return Err(Error::new(
                    code::REFUSED,
                    "Approval required but no browser window is available.",
                ));
            }
            let mut rx = rx.fuse();
            let mut timer = cx
                .background_executor()
                .timer(Duration::from_secs(60))
                .fuse();
            let approved = loop {
                if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                    break false;
                }
                let mut tick = cx
                    .background_executor()
                    .timer(Duration::from_millis(200))
                    .fuse();
                futures::select_biased! {
                    res = rx => break res.unwrap_or(false),
                    _ = timer => break false,
                    _ = tick => continue,
                }
            };
            if !approved {
                return Err(Error::new(
                    code::REFUSED,
                    "Action denied or approval timed out.",
                ));
            }
        }
    }
    if method != "auth" {
        if let Some(tab_id) = target_tab_id_for_call(connection, params, cx) {
            if is_tab_auth_sealed(tab_id) {
                return Err(Error::new(
                    code::REFUSED,
                    "Tab is temporarily sealed during a credential fill transaction.",
                ));
            }
        }
    }
    if hits_page_while_dialog_open(method, params) {
        if let Some(target) = live_target_for_call(connection, params, cx) {
            refuse_while_dialog_open(&target)?;
        }
    }
    match method {
        "open" => open(connection, params, cancel, cx).await,
        "tabs" => tabs(connection, cx),
        "navigate" => navigate(connection, params, cancel, cx).await,
        "close_tab" => close_tab(connection, params, cx),
        "snapshot" => snapshot(connection, params, cancel, cx).await,
        "read" => read_page(connection, params, cancel, cx).await,
        "click" => click(connection, params, cancel, cx).await,
        "type" => type_text(connection, params, cancel, cx).await,
        "press" => press(connection, params, cancel, cx).await,
        "scroll" => scroll(connection, params, cancel, cx).await,
        "select" => select(connection, params, cancel, cx).await,
        "hover" => hover(connection, params, cancel, cx).await,
        "wait" => wait(connection, params, cancel, cx).await,
        "screenshot" => screenshot(connection, params, cancel, cx).await,
        "batch" => batch(connection, params, cancel, cx).await,
        "eval" => eval_js(connection, params, cancel, cx).await,
        "fetch" => fetch_url(connection, params, cancel, cx).await,
        "console" => console_tool(connection, params, cancel, cx).await,
        "network" => network_tool(connection, params, cancel, cx).await,
        "dialog" => dialog_tool(connection, params, cancel, cx).await,
        "switch_space" => switch_space(connection, params, cancel, cx).await,
        "take_over" => take_over(connection, params, cancel, cx).await,
        "paste" => paste(connection, params, cancel, cx).await,
        "upload" => upload(connection, params, cancel, cx).await,
        "downloads" => downloads_tool(connection, params, cancel.as_ref(), cx),
        "wait_for_download" => wait_for_download(connection, params, cancel, cx).await,
        "mouse" => mouse_tool(connection, params, cancel, cx).await,
        "drag_and_drop" => drag_and_drop_tool(connection, params, cancel, cx).await,
        "hand_off" => hand_off(connection, params, cx).await,
        "wait_for_control" => wait_for_control(connection, params, cancel, cx).await,
        "cdp" => cdp_tool(connection, params, cancel, cx).await,
        "cookies" => cookies_tool(connection, params, cancel, cx).await,
        "auth" => auth_tool(connection, params, cancel, cx).await,
        "pdf" => pdf_tool(connection, params, cancel, cx).await,
        "set_audio_muted" => set_audio_muted_tool(connection, params, cancel, cx).await,
        "task" => task_tool(connection, params, cx).await,
        "release" => release(connection, params, cx),
        "space" => crate::agent::native_tools::space(connection, params, cancel.as_ref(), cx),
        "split" => crate::agent::native_tools::split(connection, params, cancel.as_ref(), cx),
        "pins" => crate::agent::native_tools::pins(connection, params, cancel.as_ref(), cx),
        "history" => crate::agent::native_tools::history(connection, params, cancel.as_ref(), cx),
        "extensions" => {
            crate::agent::native_tools::extensions(connection, params, cancel.as_ref(), cx)
        }
        _ => Err(Error::new(code::UNKNOWN_METHOD, "There is no such tool.")),
    }
}
