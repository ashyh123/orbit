use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use gpui::{App, AsyncApp, WindowHandle};
use orbit_agent::{
    protocol::{code, Error},
    scope::Scope as Guardrails,
};
use serde_json::{json, Value};

use crate::agent::{
    page::{Page, Wait},
    Agents, PersistentTask, TaskState,
};
use crate::browser::{profiles::AgentProfileMode, BrowserWindow, Go};

use super::common::{
    acting, acting_on, attach, cancelled_error, check_cancel, failed, forget_refs, lock_refs,
    named_tab, no_tab, off_main, page_of, tab_name, LOAD,
};
use super::guardrails::{
    adopt_guardrails, guardrails_of, hold_to_guardrails, inherit_task_guardrails,
    sync_task_guardrails,
};
use super::snapshot::{read_page, same_address, snapshot, wants_read, wants_snapshot};
use super::workspace::{
    attach_space_for_connection, detach_current_workspace, no_window, workspace_of,
    workspace_or_new, SwitchOutcome,
};

pub(super) fn web_address(params: &Value) -> Result<String, Error> {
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
            Some(
                "about"
                    | "data"
                    | "javascript"
                    | "file"
                    | "blob"
                    | "view-source"
                    | "orbit"
                    | "chrome"
                    | "chrome-extension"
                    | "devtools"
            )
        );
    let url = if has_scheme {
        given.to_string()
    } else if given.starts_with("localhost") || given.starts_with("127.0.0.1") {
        // A server on this Mac seldom has a certificate.
        format!("http://{given}")
    } else {
        format!("https://{given}")
    };
    Ok(url)
}

fn parse_profile_mode(params: &Value) -> Result<Option<AgentProfileMode>, Error> {
    let Some(mode_str) = params
        .get("profile_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    match mode_str {
        "ephemeral" => Ok(Some(AgentProfileMode::Ephemeral)),
        "persistent" => Ok(Some(AgentProfileMode::Persistent)),
        "clone_space" => {
            let src_id = match params.get("source_space_id") {
                Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
                Some(v) => v.as_u64(),
                None => None,
            }
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "`source_space_id` is required when `profile_mode` is \"clone_space\".",
                )
            })?;
            Ok(Some(AgentProfileMode::CloneSpace(src_id)))
        }
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `profile_mode`. Use \"ephemeral\", \"persistent\", \
                 or \"clone_space\"."
            ),
        )),
    }
}

fn attach_or_create_persistent_task(
    connection: u64,
    task_id: &str,
    label: Option<String>,
    profile: Option<String>,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, Option<u64>), Error> {
    let already_mine = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .is_some_and(|a| a.task_id.as_deref() == Some(task_id));
    if already_mine {
        if let Some(ws) = workspace_of(connection, cx) {
            return Ok(ws);
        }
    }
    let existing = cx.global::<Agents>().tasks.get(task_id).cloned();
    if let Some(task) = existing {
        if let Some(other) = task.owner_connection {
            if other != connection && cx.global::<Agents>().agents.contains_key(&other) {
                return Err(Error::new(
                    code::FAILED,
                    format!("Task {task_id:?} is currently owned by another active connection."),
                ));
            }
        }
        let still_open = task
            .window
            .read(cx)
            .ok()
            .is_some_and(|w| w.has_space(task.space_id));
        if still_open {
            detach_current_workspace(connection, cx);
            let agent_name = cx
                .global::<Agents>()
                .agents
                .get(&connection)
                .and_then(|a| a.name.clone())
                .unwrap_or_else(|| "An agent".to_string());
            let reclaimed = task
                .window
                .update(cx, |this, _, cx| {
                    this.agent_reclaim_task_space(task.space_id, connection, agent_name, cx)
                })
                .unwrap_or(false);
            if reclaimed {
                let agents = cx.global_mut::<Agents>();
                if let Some(t) = agents.tasks.get_mut(task_id) {
                    t.owner_connection = Some(connection);
                    t.state = TaskState::Active;
                    t.hand_off_reason = None;
                }
                agents.fast_router.clear_tabs(connection);
                if let Some(agent) = agents.agents.get_mut(&connection) {
                    agent.window = Some(task.window);
                    agent.space_id = Some(task.space_id);
                    agent.claimed_user_space = false;
                    agent.task_id = Some(task_id.to_string());
                    agent.last_delivered_space_id = None;
                    lock_refs(&agent.refs).clear();
                }
                return Ok((task.window, Some(task.space_id)));
            }
        }
        cx.global_mut::<Agents>().tasks.remove(task_id);
    }

    detach_current_workspace(connection, cx);
    let task_label = label.unwrap_or_else(|| task_id.to_string());
    let (window, space_id) = workspace_or_new(connection, Some(task_label.clone()), profile, cx)?;
    if let Some(sid) = space_id {
        let scope = guardrails_of(connection, cx);
        let agents = cx.global_mut::<Agents>();
        agents.tasks.insert(PersistentTask {
            task_id: task_id.to_string(),
            label: task_label,
            window,
            space_id: sid,
            state: TaskState::Active,
            owner_connection: Some(connection),
            hand_off_reason: None,
            scope,
        });
        if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.task_id = Some(task_id.to_string());
        }
    }
    Ok((window, space_id))
}

pub(super) fn parse_open_space_arg(params: &Value) -> Result<Option<String>, Error> {
    match params.get("space") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(Error::new(code::BAD_REQUEST, "`space` must not be empty."))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(Value::Number(n)) => n.as_u64().map(|id| Some(id.to_string())).ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`space` must be a non-empty string or non-negative integer.",
            )
        }),
        _ => Err(Error::new(
            code::BAD_REQUEST,
            "`space` must be a non-empty string or non-negative integer.",
        )),
    }
}

pub(super) fn validate_open_space_combination(
    space: Option<&str>,
    task_id: Option<&str>,
    profile: Option<&str>,
    has_profile_mode: bool,
) -> Result<(), Error> {
    let Some(space) = space else {
        return Ok(());
    };
    if task_id.is_some() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` and `task_id` cannot be combined.",
        ));
    }
    if !space.trim().eq_ignore_ascii_case("agents") && (profile.is_some() || has_profile_mode) {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`profile` and `profile_mode` cannot be combined with an existing user `space`.",
        ));
    }
    Ok(())
}

pub(super) fn should_reuse_open_tab(params: &Value, picked_profile_mode: bool) -> bool {
    params.get("new_tab").is_none() && params.get("profile").is_none() && !picked_profile_mode
}

pub(super) async fn open(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let url = web_address(params)?;
    let requested = Guardrails::requested(params)?;
    let new_tab = params
        .get("new_tab")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let space_arg = parse_open_space_arg(params)?;
    let explicit_title = params
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let space_name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| explicit_title.clone());
    let mut profile = params
        .get("profile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let task_id = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let profile_mode = parse_profile_mode(params)?;
    let vault_read_only = match params.get("vault") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.trim() {
            "none" => Some(false),
            "read_only" => Some(true),
            other => {
                return Err(super::bad_request(format!(
                    "{other:?} is not valid for `vault`. Use \"none\" or \"read_only\"."
                )));
            }
        },
        Some(_) => {
            return Err(super::bad_request(
                "`vault` must be \"none\" or \"read_only\".",
            ));
        }
    };
    if vault_read_only.is_some() && !matches!(profile_mode, Some(AgentProfileMode::CloneSpace(_))) {
        return Err(super::bad_request(
            "`vault` is only valid when `profile_mode` is \"clone_space\".",
        ));
    }
    validate_open_space_combination(
        space_arg.as_deref(),
        task_id.as_deref(),
        profile.as_deref(),
        profile_mode.is_some(),
    )?;
    if profile.is_none()
        && profile_mode.is_none()
        && space_arg
            .as_deref()
            .is_none_or(|s| s.eq_ignore_ascii_case("agents"))
        && crate::settings::current().agent_security_mode
            == crate::settings::AgentSecurityMode::Strict
    {
        profile = Some("ephemeral".to_string());
    }

    // Guardrails are taken on before anything opens, and kept even if this
    // address is refused.
    let guardrails = cx.update(|cx| {
        adopt_guardrails(connection, requested, cx)?;
        if let Some(tid) = task_id.as_deref() {
            inherit_task_guardrails(connection, tid, cx)?;
        }
        Ok::<_, Error>(guardrails_of(connection, cx))
    })?;
    guardrails.check_address(&url, "`open`")?;

    let (window, space_id) = if let Some(space_wanted) = space_arg.as_deref() {
        match attach_space_for_connection(connection, space_wanted, cancel.as_ref(), cx)? {
            SwitchOutcome::Agents { window, space_id } => (window, space_id),
            SwitchOutcome::UserSpace {
                window,
                window_space_id,
                ..
            } => (window, window_space_id),
        }
    } else {
        cx.update(|cx| match task_id.as_deref() {
            Some(tid) => attach_or_create_persistent_task(connection, tid, space_name, profile, cx),
            None => workspace_or_new(connection, space_name, profile, cx),
        })?
    };
    // Before its first tab is made, so that tab starts out held.
    cx.update(|cx| {
        sync_task_guardrails(connection, cx);
        hold_to_guardrails(connection, cx);
    });
    if let (Some(title), Some(sid)) = (explicit_title.as_deref(), space_id) {
        window
            .update(cx, |this, _, cx| {
                this.set_agent_task_title(sid, title.to_string(), true, cx)
            })
            .ok();
    }

    let picked_profile_mode = profile_mode.is_some();
    if let (Some(mode), Some(sid)) = (profile_mode, space_id) {
        window
            .update(cx, |this, _, cx| {
                this.agent_set_space_profile_mode(sid, mode, cx)
            })
            .map_err(|_| no_window())?
            .map_err(failed)?;
        if let Some(read_only) = vault_read_only {
            window
                .update(cx, |this, _, _| {
                    this.set_agent_vault_read_only(Some(sid), read_only)
                })
                .map_err(|_| no_window())?;
        }
    }

    // Agents repeat their opening line in every script; opening an address
    // one of their tabs already shows would only pile up duplicates.
    let plain = should_reuse_open_tab(params, picked_profile_mode);
    let showing = if plain {
        window
            .update(cx, |this, _, cx| this.agent_tabs(space_id, cx))
            .map_err(|_| no_window())?
            .into_iter()
            .find(|listed| same_address(&listed.url, &url))
    } else {
        None
    };

    let (tab, loaded, did) = if let Some(listed) = showing {
        (listed.id, !listed.loading, "Already open in")
    } else {
        // In the tab showing, what was there before is another document.
        let before = match new_tab {
            true => None,
            false => current_document(connection, cancel.as_ref(), cx).await,
        };
        acting(connection, cancel.as_ref(), cx)?;
        let tab = window
            .update(cx, |this, window, cx| {
                this.agent_open(space_id, &url, new_tab, window, cx)
            })
            .map_err(|_| no_window())?
            .ok_or_else(no_window)?;
        forget_refs(connection, tab, cx);
        let loaded = match arrive(connection, tab, before, cancel.as_ref(), cx).await {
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
                forget_refs(connection, tab, cx);
                return Err(error);
            }
        };
        (tab, loaded, "Opened")
    };
    let mut opened = describe_tab(window, space_id, tab, did, loaded, cx)?;
    if let Some(sid) = space_id {
        let page_title = window
            .update(cx, |this, _, cx| {
                this.agent_tabs(Some(sid), cx)
                    .into_iter()
                    .find(|listed| listed.id == tab)
                    .map(|listed| (listed.title, listed.url))
            })
            .ok()
            .flatten();
        let (title, page_url) = page_title.unwrap_or_else(|| (String::new(), url.clone()));
        let step_label = if title.trim().is_empty() {
            format!("{did} {page_url}")
        } else {
            format!("{did} {}", title.trim())
        };
        window
            .update(cx, |this, _, cx| {
                this.note_agent_step(
                    sid,
                    step_label,
                    Some(title.as_str()),
                    Some(page_url.as_str()),
                    cx,
                )
            })
            .ok();
    }
    if did != "Opened" {
        opened["reused"] = Value::Bool(true);
    }
    if let Some(sid) = space_id {
        opened["space_id"] = Value::String(sid.to_string());
    }
    if !guardrails.is_unrestricted() {
        opened["guardrails"] = Value::String(guardrails.describe());
    }
    // Most opens are followed by a look at the page; answering with it saves the agent a turn.
    let view = json!({ "tab": tab_name(tab) });
    for (wanted, key) in [
        (wants_snapshot(params), "snapshot"),
        (wants_read(params), "read"),
    ] {
        if !wanted || !loaded {
            continue;
        }
        let got = match key {
            "snapshot" => snapshot(connection, &view, cancel.clone(), cx).await?,
            _ => read_page(connection, &view, cancel.clone(), cx).await?,
        };
        let mut got_text = got["text"].as_str().unwrap_or_default().to_string();
        if key == "read" {
            got_text = clip_read(&got_text, OPEN_READ_MAX_CHARS);
            // What there is to act on, so a read needs no snapshot after it.
            if !wants_snapshot(params) {
                let acts = snapshot(connection, &view, cancel.clone(), cx).await?;
                got_text.push_str(&actionable_tail(acts["text"].as_str().unwrap_or_default()));
            }
        }
        let text = opened["text"].as_str().unwrap_or_default().to_string();
        opened["text"] = Value::String(format!("{text}\n\n{got_text}"));
        opened[key] = Value::String(got_text);
    }
    Ok(opened)
}

/// The most of a page's text `open` with `then_read` answers with: past it,
/// the agent is better served filtering the page in a script.
const OPEN_READ_MAX_CHARS: usize = 12_000;

/// The most of an interactive snapshot `then_read` adds after the text.
const OPEN_ACTS_MAX_BYTES: usize = 3_000;

/// `text` cut to `max` characters, saying how much was left out.
pub(super) fn clip_read(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!(
        "{kept}\n… ({} more characters. Filter the page in a `script` with page.eval rather than reading it all.)",
        total - max
    )
}

/// The element lines of an interactive snapshot, headed for a read, or a
/// note on how many there are when they would not be short.
pub(super) fn actionable_tail(snapshot_text: &str) -> String {
    let lines: Vec<&str> = snapshot_text
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let body = lines.join("\n");
    if body.len() <= OPEN_ACTS_MAX_BYTES {
        format!("\n\nTo click or type in (in a `script`: p.click(\"e1\")):\n{body}")
    } else {
        format!(
            "\n\n({} things to click or type in: take a `snapshot` to see them.)",
            lines.len()
        )
    }
}

pub(super) async fn navigate(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let action = params.get("action").and_then(Value::as_str);
    let url = match action {
        None => Some(web_address(params)?),
        Some(_) => None,
    };
    let explicit_title = params
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(title), Some(sid)) = (explicit_title.as_deref(), space_id) {
        window
            .update(cx, |this, _, cx| {
                this.set_agent_task_title(sid, title.to_string(), true, cx)
            })
            .ok();
    }
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let tab = ph.tab;
    let bridge = ph.bridge;
    let before = off_main(cx, move || document_baseline(&attach(&ph.target, ph.ffi)?))
        .await
        .ok();
    acting(connection, cancel.as_ref(), cx)?;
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
            ));
        }
        Some(false) => return Err(no_tab()),
        Some(true) => {}
    }
    bridge.bump_dirty();
    forget_refs(connection, tab, cx);
    let loaded = arrive(connection, tab, before, cancel.as_ref(), cx).await?;
    bridge.bump_dirty();
    let result = describe_tab(window, space_id, tab, "Now at", loaded, cx)?;
    if let Some(sid) = space_id {
        let page_info = window
            .update(cx, |this, _, cx| {
                this.agent_tabs(Some(sid), cx)
                    .into_iter()
                    .find(|listed| listed.id == tab)
                    .map(|listed| (listed.title, listed.url))
            })
            .ok()
            .flatten();
        let (title, page_url) =
            page_info.unwrap_or_else(|| (String::new(), url.clone().unwrap_or_default()));
        let step_label = match action {
            Some("back") => "Navigated back".to_string(),
            Some("forward") => "Navigated forward".to_string(),
            Some("reload") => "Reloaded page".to_string(),
            _ if !title.trim().is_empty() => format!("Navigated to {}", title.trim()),
            _ => format!("Navigated to {page_url}"),
        };
        window
            .update(cx, |this, _, cx| {
                this.note_agent_step(
                    sid,
                    step_label,
                    Some(title.as_str()),
                    Some(page_url.as_str()),
                    cx,
                )
            })
            .ok();
    }
    Ok(result)
}

/// Where a tab was before it was sent somewhere: the document showing and
/// how many same-document navigations its main frame had made. [`arrive`]
/// waits for either to move.
pub(super) struct DocumentBaseline {
    pub(super) document: String,
    pub(super) same_document_seq: u64,
}

/// Takes a [`DocumentBaseline`] of `page`. Call it before the navigation is
/// issued, so a fast same-document navigation is not missed.
fn document_baseline(page: &Page) -> Result<DocumentBaseline, Error> {
    let same_document_seq = page.same_document_seq();
    let document = page.document().map_err(failed)?;
    Ok(DocumentBaseline {
        document,
        same_document_seq,
    })
}

/// The document showing in the agent's tab, if it has a page to ask.
async fn current_document(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Option<DocumentBaseline> {
    let ph = page_of(connection, &Value::Null, cancel, cx).await.ok()?;
    off_main(cx, move || document_baseline(&attach(&ph.target, ph.ffi)?))
        .await
        .ok()
}

/// Maps an error string from `Page::wait_cancellable` / `Page::wait_for_function`
/// into an `Error`, preserving `code::REFUSED` on cancellation.
pub(super) fn wait_error(message: String) -> Error {
    if message.eq_ignore_ascii_case("cancelled.") || message == "Cancelled" {
        cancelled_error()
    } else {
        failed(message)
    }
}

/// Waits for a tab to have gone where it was sent and loaded: a document
/// other than `before`, if there was one (or a navigation within it), and
/// then that document complete.
/// Says whether it loaded in time.
pub(super) async fn arrive(
    connection: u64,
    tab: u64,
    before: Option<DocumentBaseline>,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<bool, Error> {
    let params = json!({ "tab": tab_name(tab) });
    let ph = page_of(connection, &params, cancel, cx).await?;
    let cancel_bg = cancel.cloned();
    off_main(cx, move || {
        check_cancel(cancel_bg.as_ref())?;
        let page = attach(&ph.target, ph.ffi)?;
        let until = std::time::Instant::now() + LOAD;
        // Going back within a page changes no document, but does count as a
        // same-document navigation, which ends this wait as well. The 3 s cap
        // is only for a navigation that did nothing at all.
        if let Some(before) = before.as_ref() {
            page.wait_for_loader_change(
                &before.document,
                before.same_document_seq,
                Duration::from_secs(3),
                cancel_bg.as_ref(),
            )
            .map_err(wait_error)?;
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        let loaded = page
            .wait_cancellable_with_bridge(
                Wait::Arrival,
                "",
                left,
                cancel_bg.as_ref(),
                Some(&ph.bridge),
            )
            .map_err(wait_error)?;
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

pub(super) fn tabs(connection: u64, cx: &mut AsyncApp) -> Result<Value, Error> {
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

pub(super) fn close_tab(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    let named = named_tab(params)?;
    let tab = window
        .update(cx, |this, _, _| this.agent_tab(space_id, named))
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    // Closing lets go of its page too: one asleep is not woken just to go.
    let closed = window
        .update(cx, |this, window, cx| {
            this.agent_close(space_id, tab, window, cx).then_some(tab)
        })
        .map_err(|_| no_window())?
        .ok_or_else(no_tab)?;
    forget_refs(connection, closed, cx);
    Ok(json!({ "text": format!("Closed {}.", tab_name(closed)) }))
}

// Pages

pub(super) async fn set_audio_muted_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let muted = params
        .get("muted")
        .and_then(Value::as_bool)
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`muted` must be a boolean."))?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let _live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let actual = cx.update(|cx| {
        let wv = ph.webview.read(cx);
        wv.set_audio_muted(muted);
        wv.is_audio_muted()
    });
    Ok(json!({
        "text": format!("Audio muted: {actual}."),
        "muted": actual,
        "tab": tab_name(ph.tab),
    }))
}
