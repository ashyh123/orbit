use gpui::{App, WindowHandle};
use orbit_agent::{
    protocol::{code, Error},
    scope::Scope as Guardrails,
};
use serde_json::Value;

use crate::agent::{Agents, Live};
use crate::browser::BrowserWindow;

use super::common::{gone, lock_refs};
use super::tabs::web_address;

/// The guardrails `connection` declared with `open`, if any.
pub(super) fn guardrails_of(connection: u64, cx: &App) -> Guardrails {
    cx.global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| agent.scope.clone())
        .unwrap_or_default()
}

/// Takes on the guardrails `open` asked for: see [`Guardrails::adopt`].
pub(super) fn adopt_guardrails(
    connection: u64,
    requested: Option<Guardrails>,
    cx: &mut App,
) -> Result<Guardrails, Error> {
    let agents = cx.global_mut::<Agents>();
    let agent = agents.agents.get_mut(&connection).ok_or_else(gone)?;
    agent.scope = agent.scope.adopt(requested)?;
    let scope = agent.scope.clone();
    agents.fast_router.set_scope(connection, scope.clone());
    Ok(scope)
}

/// Takes on the guardrails of persistent task `task_id`, if it has any, so
/// that claiming it again does not get out of them.
pub(super) fn inherit_task_guardrails(
    connection: u64,
    task_id: &str,
    cx: &mut App,
) -> Result<(), Error> {
    let agents = cx.global::<Agents>();
    let Some(task) = agents.tasks.get(task_id) else {
        return Ok(());
    };
    let owned_by_another = task
        .owner_connection
        .is_some_and(|other| other != connection && agents.agents.contains_key(&other));
    if owned_by_another || task.scope.is_unrestricted() {
        return Ok(());
    }
    let scope = task.scope.clone();
    adopt_guardrails(connection, Some(scope), cx).map(|_| ())
}

/// Gives the agent's persistent task, if it has one, its guardrails.
pub(super) fn sync_task_guardrails(connection: u64, cx: &mut App) {
    let agents = cx.global_mut::<Agents>();
    let Some(agent) = agents.agents.get(&connection) else {
        return;
    };
    let (task_id, scope) = (agent.task_id.clone(), agent.scope.clone());
    if let Some(task) = task_id.and_then(|tid| agents.tasks.get_mut(&tid)) {
        task.scope = scope;
    }
}

/// Holds the agent's tabs to its `allowed_domains` in the browser itself,
/// so a link, script or redirect does not take them elsewhere between calls.
pub(super) fn hold_to_guardrails(connection: u64, cx: &mut App) {
    let Some(agent) = cx.global::<Agents>().agents.get(&connection) else {
        return;
    };
    let (window, space_id) = (agent.window, agent.space_id);
    let allowed = agent.scope.allowed_domains.clone();
    let blocked =
        crate::agent::policy::effective_blocked_domains(&crate::settings::current().agent_policy());
    if let Some(window) = window {
        window
            .update(cx, |this, _, cx| {
                this.agent_hold_to_domains(space_id, allowed.as_ref(), &blocked, cx)
            })
            .ok();
    }
}

/// Refuses a call the agent's guardrails rule out: one that acts while it is
/// read-only, or one that sends a page outside its `allowed_domains`. `open`
/// checks its address itself, once it has taken on what it declares.
pub(super) fn check_guardrails(
    guardrails: &Guardrails,
    method: &str,
    params: &Value,
) -> Result<(), Error> {
    if method == "open" || guardrails.is_unrestricted() {
        return Ok(());
    }
    guardrails.check_call(method, params)?;
    let target = match method {
        "navigate" if params.get("action").and_then(Value::as_str).is_none() => {
            web_address(params).ok()
        }
        "fetch" => {
            if let Some(url) = params
                .get("url")
                .and_then(Value::as_str)
                .and_then(absolute_fetch_address)
            {
                guardrails.check_address(&url, "`fetch`")?;
            }
            if let Some(requests) = params.get("requests").and_then(Value::as_array) {
                for req in requests {
                    if let Some(url) = req
                        .get("url")
                        .and_then(Value::as_str)
                        .and_then(absolute_fetch_address)
                    {
                        guardrails.check_address(&url, "`fetch`")?;
                    }
                }
            }
            return Ok(());
        }
        "cdp" => params
            .pointer("/params/url")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    };
    match target {
        Some(url) => guardrails.check_address(&url, &format!("`{method}`")),
        None => Ok(()),
    }
}

/// The address `fetch` is given, when it names where it goes rather than a
/// path on the page's own site. A scheme without a host, such as
/// `http:evil.net`, counts, and is refused for want of a host.
pub(super) fn absolute_fetch_address(url: &str) -> Option<String> {
    let url = url.trim();
    if url.starts_with("//") {
        return Some(format!("https:{url}"));
    }
    let before_path = url.split(['/', '?', '#']).next().unwrap_or_default();
    before_path.contains(':').then(|| url.to_string())
}

/// Refuses an agent whose workspace the person has taken over, with the button
/// or Esc there, until they hand it back; one whose space/window they closed,
/// for good; and one that is no longer on the list at all.
pub(super) struct WorkspaceSnapshot {
    pub(super) window: Option<WindowHandle<BrowserWindow>>,
    pub(super) space_id: Option<u64>,
    pub(super) claimed_user_space: bool,
    pub(super) task_id: Option<String>,
}

pub(super) fn reset_agent_workspace(
    connection: u64,
    rotate_live: bool,
    stop: bool,
    cx: &mut App,
) -> Option<WorkspaceSnapshot> {
    let agents = cx.global_mut::<Agents>();
    if stop {
        agents.fast_router.set_stopped(connection, true);
    } else {
        agents.fast_router.set_paused(connection, false);
    }
    agents.fast_router.clear_tabs(connection);
    let agent = agents.agents.get_mut(&connection)?;
    let state = WorkspaceSnapshot {
        window: agent.window,
        space_id: agent.space_id,
        claimed_user_space: agent.claimed_user_space,
        task_id: agent.task_id.take(),
    };
    if stop {
        agent.stopped = true;
    }
    agent.window = None;
    agent.space_id = None;
    agent.claimed_user_space = false;
    lock_refs(&agent.refs).clear();
    if rotate_live {
        agent.live.end();
        agent.live = Live::new();
        let new_live = agent.live.clone();
        agents.fast_router.set_live(connection, new_live);
    }
    Some(state)
}

pub(super) fn set_agent_workspace(
    connection: u64,
    window: WindowHandle<BrowserWindow>,
    space_id: Option<u64>,
    claimed_user_space: bool,
    task_id: Option<String>,
    cx: &mut App,
) {
    let agents = cx.global_mut::<Agents>();
    agents.fast_router.set_paused(connection, false);
    agents.fast_router.clear_tabs(connection);
    if let Some(agent) = agents.agents.get_mut(&connection) {
        agent.window = Some(window);
        agent.space_id = space_id;
        agent.claimed_user_space = claimed_user_space;
        if let Some(tid) = task_id {
            agent.task_id = Some(tid);
        }
        lock_refs(&agent.refs).clear();
    }
}

pub(super) fn refuse_if_stopped(connection: u64, cx: &mut App) -> Result<(), Error> {
    refuse_if_stopped_or_closed(connection, false, cx)
}

pub(super) fn refuse_if_stopped_or_closed(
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
            reset_agent_workspace(connection, false, true, cx);
            Err(Error::new(
                code::STOPPED,
                "The person disconnected you from their space, which stops you.",
            ))
        }
        Ok(Some((_, false))) => {
            cx.global::<Agents>()
                .fast_router
                .set_paused(connection, false);
            Ok(())
        }
        Ok(Some((_, true))) if allow_paused => {
            cx.global::<Agents>()
                .fast_router
                .set_paused(connection, true);
            Ok(())
        }
        Ok(Some((_, true))) => {
            cx.global::<Agents>()
                .fast_router
                .set_paused(connection, true);
            Err(Error::new(
                code::PAUSED,
                "The person has taken over your workspace and is using it. Tell them what you were \
                 doing, and wait until they hand it back. Then take a new snapshot before you go \
                 on: they may have changed the page.",
            ))
        }
        Ok(None) | Err(_) => {
            reset_agent_workspace(connection, false, true, cx);
            Err(closed())
        }
    }
}
