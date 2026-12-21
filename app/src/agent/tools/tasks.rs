use std::collections::HashSet;

use gpui::{App, AsyncApp, WindowHandle};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{Agents, Live, PersistentTask, TaskState};
use crate::browser::{BrowserWindow, FinishOutcome};

use super::common::{lock_refs, next_task_id, tab_name};
use super::guardrails::{
    guardrails_of, hold_to_guardrails, inherit_task_guardrails, sync_task_guardrails,
};
use super::workspace::{detach_current_workspace, parse_release_keep, workspace_or_new};

fn task_tabs_json(window: WindowHandle<BrowserWindow>, space_id: u64, cx: &mut App) -> Vec<Value> {
    window
        .update(cx, |this, _, cx| this.agent_tabs(Some(space_id), cx))
        .unwrap_or_default()
        .into_iter()
        .map(|tab| {
            json!({
                "id": tab_name(tab.id),
                "title": tab.title,
                "url": tab.url,
                "loading": tab.loading,
                "showing": tab.showing,
            })
        })
        .collect()
}

fn resolve_task_id_param(
    connection: u64,
    params: &Value,
    missing_code: &'static str,
    missing_msg: &str,
    cx: &mut AsyncApp,
) -> Result<String, Error> {
    if let Some(tid) = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(tid.to_string());
    }
    cx.update(|cx| {
        cx.global::<Agents>()
            .agents
            .get(&connection)
            .and_then(|a| a.task_id.clone())
    })
    .ok_or_else(|| Error::new(missing_code, missing_msg))
}

fn task_create(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let task_id = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(next_task_id);
    let label = params
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| task_id.clone());
    let (space_id, task_id_out) = cx.update(|cx| {
        if cx.global::<Agents>().tasks.contains(&task_id) {
            return Err(Error::new(
                code::FAILED,
                format!(
                    "Task {task_id:?} already exists. Use `task(action=\"claim\")` to attach to it."
                ),
            ));
        }
        detach_current_workspace(connection, cx);
        let (window, space_id) = workspace_or_new(connection, Some(label.clone()), None, cx)?;
        let sid = space_id.ok_or_else(|| {
            Error::new(
                code::FAILED,
                "Persistent tasks require an Orbit host window with Spaces.",
            )
        })?;
        let scope = guardrails_of(connection, cx);
        let agents = cx.global_mut::<Agents>();
        agents.tasks.insert(PersistentTask {
            task_id: task_id.clone(),
            label: label.clone(),
            window,
            space_id: sid,
            state: TaskState::Active,
            owner_connection: Some(connection),
            hand_off_reason: None,
            scope,
        });
        if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.task_id = Some(task_id.clone());
        }
        hold_to_guardrails(connection, cx);
        Ok((sid, task_id))
    })?;
    Ok(json!({
        "text": format!("Created persistent task {task_id_out} (space {space_id})."),
        "task_id": task_id_out,
        "space_id": space_id.to_string(),
        "state": TaskState::Active.as_str(),
    }))
}

fn task_list(cx: &mut AsyncApp) -> Result<Value, Error> {
    let tasks_json: Vec<Value> = cx.update(|cx| {
        let live_set: HashSet<String> = cx
            .global::<Agents>()
            .tasks
            .values()
            .filter(|t| {
                t.window
                    .read(cx)
                    .ok()
                    .is_some_and(|w| w.has_space(t.space_id))
            })
            .map(|t| t.task_id.clone())
            .collect();
        cx.global_mut::<Agents>()
            .tasks
            .retain(|id, _| live_set.contains(id));

        let mut snapshot_tasks: Vec<PersistentTask> =
            cx.global::<Agents>().tasks.values().cloned().collect();
        snapshot_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        snapshot_tasks
            .into_iter()
            .map(|t| {
                let tabs = task_tabs_json(t.window, t.space_id, cx);
                json!({
                    "task_id": t.task_id,
                    "label": t.label,
                    "space_id": t.space_id.to_string(),
                    "state": t.state.as_str(),
                    "tabs": tabs,
                    "hand_off_reason": t.hand_off_reason,
                })
            })
            .collect()
    });
    let text = if tasks_json.is_empty() {
        "No persistent tasks.".to_string()
    } else {
        tasks_json
            .iter()
            .map(|t| {
                let id = t["task_id"].as_str().unwrap_or_default();
                let label = t["label"].as_str().unwrap_or_default();
                let state = t["state"].as_str().unwrap_or_default();
                let tab_count = t["tabs"].as_array().map_or(0, Vec::len);
                format!("- {id} ({label}; {state}; {tab_count} tab(s))")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(json!({ "text": text, "tasks": tasks_json }))
}

fn task_claim(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let task_id = params
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`task_id` is required when `action` is \"claim\".",
            )
        })?
        .to_string();
    let (space_id, tab_list) = cx.update(|cx| {
        let task = cx
            .global::<Agents>()
            .tasks
            .get(&task_id)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    code::FAILED,
                    format!("No persistent task {task_id:?} found."),
                )
            })?;
        if task.owner_connection.is_some_and(|other| {
            other != connection && cx.global::<Agents>().agents.contains_key(&other)
        }) {
            return Err(Error::new(
                code::FAILED,
                format!("Task {task_id:?} is currently owned by another active connection."),
            ));
        }
        let still_open = task
            .window
            .read(cx)
            .ok()
            .is_some_and(|w| w.has_space(task.space_id));
        if !still_open {
            cx.global_mut::<Agents>().tasks.remove(&task_id);
            return Err(Error::new(
                code::FAILED,
                format!("Task {task_id:?} is no longer open."),
            ));
        }
        inherit_task_guardrails(connection, &task_id, cx)?;
        let already_same_task = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|a| {
                a.task_id.as_deref() == Some(task_id.as_str())
                    && a.window == Some(task.window)
                    && a.space_id == Some(task.space_id)
            });
        if !already_same_task {
            detach_current_workspace(connection, cx);
        }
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
        if !reclaimed {
            cx.global_mut::<Agents>().tasks.remove(&task_id);
            return Err(Error::new(
                code::FAILED,
                format!("Task {task_id:?} is no longer open."),
            ));
        }
        let agents = cx.global_mut::<Agents>();
        agents.fast_router.clear_tabs(connection);
        if let Some(t) = agents.tasks.get_mut(&task_id) {
            t.owner_connection = Some(connection);
            t.state = TaskState::Active;
            t.hand_off_reason = None;
        }
        if let Some(agent) = agents.agents.get_mut(&connection) {
            agent.window = Some(task.window);
            agent.space_id = Some(task.space_id);
            agent.claimed_user_space = false;
            agent.task_id = Some(task_id.clone());
            agent.last_delivered_space_id = None;
            lock_refs(&agent.refs).clear();
        }
        sync_task_guardrails(connection, cx);
        hold_to_guardrails(connection, cx);
        let tabs = task_tabs_json(task.window, task.space_id, cx);
        Ok((task.space_id, tabs))
    })?;
    Ok(json!({
        "text": format!(
            "Claimed task {task_id} (space {space_id}, {} tab(s)).",
            tab_list.len()
        ),
        "task_id": task_id,
        "space_id": space_id.to_string(),
        "state": TaskState::Active.as_str(),
        "tabs": tab_list,
    }))
}

fn task_detach(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let task_id = resolve_task_id_param(
        connection,
        params,
        code::FAILED,
        "You are not attached to a persistent task.",
        cx,
    )?;
    let new_state = cx.update(|cx| {
        let (window, space_id, new_state) = {
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.clear_tabs(connection);
            let task = agents.tasks.get_mut(&task_id).ok_or_else(|| {
                Error::new(
                    code::FAILED,
                    format!("No persistent task {task_id:?} found."),
                )
            })?;
            if task.owner_connection.is_some_and(|c| c != connection) {
                return Err(Error::new(
                    code::REFUSED,
                    format!("Task {task_id:?} is owned by another connection."),
                ));
            }
            task.owner_connection = None;
            if task.state == TaskState::Active {
                task.state = TaskState::Detached;
            }
            let info = (task.window, task.space_id, task.state);
            if let Some(agent) = agents
                .agents
                .get_mut(&connection)
                .filter(|a| a.task_id.as_deref() == Some(task_id.as_str()))
            {
                agent.window = None;
                agent.space_id = None;
                agent.task_id = None;
                lock_refs(&agent.refs).clear();
            }
            info
        };
        window
            .update(cx, |this, _, cx| {
                this.agent_detach_task_space(space_id, cx);
            })
            .ok();
        Ok(new_state)
    })?;
    Ok(json!({
        "text": format!("Detached from task {task_id}. Its space and tabs remain alive."),
        "task_id": task_id,
        "state": new_state.as_str(),
    }))
}

fn task_close(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let keep = parse_release_keep(params)?;
    let task_id = resolve_task_id_param(
        connection,
        params,
        code::BAD_REQUEST,
        "`task_id` is required when not currently attached to a task.",
        cx,
    )?;
    let removed = cx.update(|cx| {
        let agents = cx.global_mut::<Agents>();
        let task = agents.tasks.remove(&task_id);
        if let Some(owner) = task.as_ref().and_then(|t| t.owner_connection) {
            agents.fast_router.clear_tabs(owner);
            if let Some(agent) = agents
                .agents
                .get_mut(&owner)
                .filter(|a| a.task_id.as_deref() == Some(task_id.as_str()))
            {
                agent.window = None;
                agent.space_id = None;
                agent.claimed_user_space = false;
                agent.task_id = None;
                lock_refs(&agent.refs).clear();
                agent.live.end();
                agent.live = Live::new();
                let new_live = agent.live.clone();
                agents.fast_router.set_live(owner, new_live);
            }
        }
        task
    });
    let Some(task) = removed else {
        return Ok(json!({
            "text": format!("Task {task_id} is already closed."),
            "task_id": task_id,
            "closed": false,
            "destroyed": false,
            "kept_tabs": [],
            "closed_tabs": [],
        }));
    };
    let outcome = task
        .window
        .update(cx, |this, win, cx| {
            this.finish_agent_space(task.space_id, keep, false, win, cx)
        })
        .unwrap_or(FinishOutcome {
            destroyed: false,
            closed_tabs: Vec::new(),
            kept_tabs: Vec::new(),
        });
    let text = if outcome.destroyed {
        format!("Closed task {task_id} and its space.")
    } else {
        format!("Closed task {task_id}; space handed to the person.")
    };
    Ok(json!({
        "text": text,
        "task_id": task_id,
        "closed": outcome.destroyed,
        "destroyed": outcome.destroyed,
        "kept_tabs": outcome.kept_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
        "closed_tabs": outcome.closed_tabs.iter().map(|id| tab_name(*id)).collect::<Vec<_>>(),
    }))
}

pub(super) async fn task_tool(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`action` must be list, create, claim, detach, or close.",
            )
        })?;
    match action {
        "create" => task_create(connection, params, cx),
        "list" => task_list(cx),
        "claim" => task_claim(connection, params, cx),
        "detach" => task_detach(connection, params, cx),
        "close" => task_close(connection, params, cx),
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `action`. Use list, create, claim, detach, or close."
            ),
        )),
    }
}
