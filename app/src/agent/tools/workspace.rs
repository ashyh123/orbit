use std::{
    collections::HashSet,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use gpui::{App, AsyncApp, WindowHandle};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{Agents, TaskState};
use crate::browser::{BrowserWindow, FinishOutcome, Keep, WindowStart};

use super::common::{acting, check_cancel, gone, lock_refs, parse_tab_id, tab_name};
use super::guardrails::{
    hold_to_guardrails, refuse_if_stopped_or_closed, reset_agent_workspace, set_agent_workspace,
    WorkspaceSnapshot,
};

// The workspace (ephemeral Agent Space inside the host Orbit window, or
// borrowed / fallback window)

/// An agent's active `(window, space_id)`, if still open.
pub(super) fn workspace_of(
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

pub(super) fn no_window() -> Error {
    Error::new(
        code::FAILED,
        "You have no workspace yet. Call `open` with an address first.",
    )
}

fn clear_last_delivered_space(connection: u64, cx: &mut App) {
    if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
        agent.last_delivered_space_id = None;
    }
}

/// An agent's workspace: creates a task Space inside the existing normal Orbit
/// window, falling back to a standalone agent window only when no normal Orbit
/// window is open.
pub(super) fn workspace_or_new(
    connection: u64,
    space_name: Option<String>,
    profile: Option<String>,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, Option<u64>), Error> {
    if let Some((window, space_id)) = workspace_of(connection, cx) {
        if let (Some(sid), Some(title)) = (
            space_id,
            space_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            window
                .update(cx, |this, _, cx| {
                    this.set_agent_task_title(sid, title.to_string(), true, cx)
                })
                .ok();
        }
        return Ok((window, space_id));
    }
    let name = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .and_then(|agent| agent.name.clone())
        .unwrap_or_else(|| "An agent".to_string());
    if let Some(host) = crate::browser::frontmost_window(cx) {
        if let Ok(space_id) = host.update(cx, |this, _, cx| {
            this.create_task_space(
                connection,
                name.clone(),
                space_name.clone(),
                profile.clone(),
                cx,
            )
        }) {
            set_agent_workspace(connection, host, Some(space_id), false, None, cx);
            clear_last_delivered_space(connection, cx);
            return Ok((host, Some(space_id)));
        }
    }
    if let Some(host) = crate::open_window(WindowStart::quiet_home(), cx) {
        if let Ok(space_id) = host.update(cx, |this, _, cx| {
            this.create_task_space(connection, name.clone(), space_name, profile, cx)
        }) {
            set_agent_workspace(connection, host, Some(space_id), false, None, cx);
            clear_last_delivered_space(connection, cx);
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
        .update(cx, |this, _, _| this.set_agent_connection(connection))
        .ok();
    if !crate::settings::current().agents_quiet {
        window
            .update(cx, |_, window, cx| {
                crate::window_chrome::show_behind(window, front, cx)
            })
            .ok();
    }
    set_agent_workspace(connection, window, None, false, None, cx);
    clear_last_delivered_space(connection, cx);
    Ok((window, None))
}

pub(super) fn parse_release_keep(params: &Value) -> Result<Keep, Error> {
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

pub(super) fn parse_release_present(
    params: &Value,
) -> Result<crate::browser::DeliverPresent, Error> {
    use crate::browser::DeliverPresent;
    match params.get("present") {
        None | Some(Value::Null) => Ok(DeliverPresent::Notify),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "notify" => Ok(DeliverPresent::Notify),
            "switch" => Ok(DeliverPresent::Switch),
            "silent" => Ok(DeliverPresent::Silent),
            other => Err(Error::new(
                code::BAD_REQUEST,
                format!(
                    "{other:?} is not valid for `present`. Pass \"notify\", \"switch\", or \"silent\"."
                ),
            )),
        },
        Some(_) => Err(Error::new(
            code::BAD_REQUEST,
            "`present` must be \"notify\", \"switch\", or \"silent\".",
        )),
    }
}

pub(super) fn parse_release_name(params: &Value) -> Result<Option<String>, Error> {
    match params.get("name") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(Error::new(
            code::BAD_REQUEST,
            "`name` must be a string when provided.",
        )),
    }
}

fn present_label(present: crate::browser::DeliverPresent) -> &'static str {
    match present {
        crate::browser::DeliverPresent::Notify => "notify",
        crate::browser::DeliverPresent::Switch => "switch",
        crate::browser::DeliverPresent::Silent => "silent",
    }
}

pub(super) fn format_release_text(claimed: bool, destroyed: bool, kept_tabs: &[u64]) -> String {
    if destroyed {
        return "Done. Space closed.".to_string();
    }
    if claimed {
        return if kept_tabs.is_empty() {
            "Done. Detached from space.".to_string()
        } else {
            let kept_str = kept_tabs
                .iter()
                .map(|id| tab_name(*id))
                .collect::<Vec<_>>()
                .join(", ");
            format!("Done. Detached from space (kept {kept_str}).")
        };
    }
    if kept_tabs.is_empty() {
        "Done. Space handed to the person.".to_string()
    } else {
        let kept_str = kept_tabs
            .iter()
            .map(|id| tab_name(*id))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Done. Space handed to the person (kept {kept_str}).")
    }
}

pub(super) fn update_task_on_release<W>(
    tasks: &mut crate::agent::TaskRegistry<W>,
    task_id: &str,
    keep: &Keep,
) {
    if matches!(keep, Keep::None) {
        tasks.remove(task_id);
    } else if let Some(task) = tasks.get_mut(task_id) {
        task.owner_connection = None;
        task.state = TaskState::Detached;
    }
}

pub(super) fn release(connection: u64, params: &Value, cx: &mut AsyncApp) -> Result<Value, Error> {
    let keep = parse_release_keep(params)?;
    let present = parse_release_present(params)?;
    let name = parse_release_name(params)?;
    let deliver = crate::browser::DeliverOptions { name, present };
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
            "delivered": false,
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
                        "delivered": false,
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
        cx.update(|cx| {
            if let Some(WorkspaceSnapshot {
                task_id: Some(tid), ..
            }) = reset_agent_workspace(connection, true, false, cx)
            {
                update_task_on_release(&mut cx.global_mut::<Agents>().tasks, &tid, &keep);
            }
        });
        let outcome = window
            .update(cx, |this, win, cx| {
                this.finish_agent_space_with_options(sid, keep, deliver, false, win, cx)
            })
            .unwrap_or(FinishOutcome {
                destroyed: false,
                closed_tabs: Vec::new(),
                kept_tabs: Vec::new(),
            });
        cx.update(|cx| {
            if let Some(agent) = cx.global_mut::<Agents>().agents.get_mut(&connection) {
                agent.last_delivered_space_id = (!outcome.destroyed).then_some(sid);
            }
        });
        let delivered = !outcome.destroyed && !claimed;
        let space_name = if outcome.destroyed {
            None
        } else {
            window
                .update(cx, |this, _, _| {
                    this.agent_space_info(sid).and_then(|info| {
                        info.get("name").and_then(Value::as_str).map(str::to_string)
                    })
                })
                .ok()
                .flatten()
        };
        let text = format_release_text(claimed, outcome.destroyed, &outcome.kept_tabs);
        return Ok(json!({
            "text": text,
            "space_id": sid.to_string(),
            "space_name": space_name,
            "closed": outcome.destroyed,
            "destroyed": outcome.destroyed,
            "detached": !outcome.destroyed,
            "delivered": delivered,
            "present": delivered.then_some(present_label(present)),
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
        reset_agent_workspace(connection, true, false, cx);
        clear_last_delivered_space(connection, cx);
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

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TakeOverParams {
    pub(super) reason: String,
    pub(super) space_filter: Option<String>,
    pub(super) window_number: Option<isize>,
    pub(super) tab_id: Option<u64>,
    pub(super) title: Option<String>,
}

fn parse_window_id(name: &str) -> Result<isize, Error> {
    let trimmed = name.trim();
    let digits = trimmed
        .strip_prefix('w')
        .or_else(|| trimmed.strip_prefix('W'))
        .unwrap_or(trimmed);
    digits
        .parse::<isize>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                format!("{name:?} is not a window id. `spaces` lists open windows, such as w1."),
            )
        })
}

pub(super) fn parse_take_over_params(params: &Value) -> Result<TakeOverParams, Error> {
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
    let space_id = params
        .get("space_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let space = params
        .get("space")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let window_number = params
        .get("window_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_window_id)
        .transpose()?;
    let tab_id = params
        .get("tab_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_tab_id)
        .transpose()?;
    let title = params
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(TakeOverParams {
        reason,
        space_filter: space_id.or(space),
        window_number,
        tab_id,
        title,
    })
}

fn find_human_window(
    space_filter: Option<&str>,
    window_number_filter: Option<isize>,
    caller_connection: Option<u64>,
    cx: &mut App,
) -> Option<(WindowHandle<BrowserWindow>, u64, String, Option<String>)> {
    let allow_private =
        crate::agent::policy::allow_private_windows(&crate::settings::current().agent_policy());
    cx.window_stack()
        .unwrap_or_else(|| cx.windows())
        .into_iter()
        .filter_map(|window| window.downcast::<BrowserWindow>())
        .find_map(|window| {
            window
                .update(cx, |this, win, _| {
                    if !allow_private && this.is_private() {
                        return None;
                    }
                    let win_num = crate::window_chrome::window_number(win);
                    if let Some(target_num) = window_number_filter {
                        if win_num != Some(target_num) {
                            return None;
                        }
                    }
                    let (space_id, space_name) =
                        this.can_claim_space(space_filter, caller_connection)?;
                    let win_id = win_num.map(|n| format!("w{n}"));
                    Some((window, space_id, space_name, win_id))
                })
                .ok()
                .flatten()
        })
}

/// Cleanly releases any existing workspace owned by `connection` before
/// claiming or switching to another space.
pub(super) fn detach_current_workspace(connection: u64, cx: &mut App) {
    let Some(WorkspaceSnapshot {
        window,
        space_id,
        claimed_user_space,
        task_id,
    }) = reset_agent_workspace(connection, true, false, cx)
    else {
        return;
    };
    if claimed_user_space {
        if let (Some(win), Some(sid)) = (window, space_id) {
            crate::agent::teardown_agent_space(win, sid, Keep::All, false, cx);
        }
        return;
    }

    if let Some(tid) = task_id {
        let task_info = {
            let agents = cx.global_mut::<Agents>();
            agents.tasks.get_mut(&tid).map(|task| {
                task.owner_connection = None;
                if task.state == TaskState::Active {
                    task.state = TaskState::Detached;
                }
                (task.window, task.space_id)
            })
        };
        if let Some((win, sid)) = task_info {
            win.update(cx, |this, _, cx| {
                this.agent_detach_task_space(sid, cx);
            })
            .ok();
        }
        return;
    }

    if let Some(win) = window {
        if let Some(sid) = space_id {
            let keep_warm = win
                .read(cx)
                .ok()
                .is_some_and(|this| this.space_is_keep_warm(sid));
            crate::agent::teardown_agent_space(
                win,
                sid,
                crate::agent::teardown_keep_for_disconnect(false, keep_warm),
                false,
                cx,
            );
        } else {
            win.update(cx, |this, win, cx| this.agent_close_window(win, cx))
                .ok();
        }
    }
}

fn take_over_not_found_error(
    space_filter: Option<&str>,
    window_number_filter: Option<isize>,
) -> Error {
    let message = match (space_filter, window_number_filter) {
        (Some(wanted), Some(win_num)) => format!(
            "No eligible open browser space was found matching {wanted:?} in window w{win_num}. Spaces already used by an agent cannot be taken over."
        ),
        (Some(wanted), None) => format!(
            "No eligible open browser space was found matching {wanted:?}. Spaces already used by an agent cannot be taken over."
        ),
        (None, Some(win_num)) => format!(
            "No eligible open browser space was found in window w{win_num}. Spaces already used by an agent cannot be taken over."
        ),
        (None, None) => "No eligible open browser space was found. Spaces already used by an agent cannot be taken over."
            .to_string(),
    };
    Error::new(code::FAILED, message)
}

fn format_take_over_response(
    space_name: &str,
    space_id: u64,
    window_id: Option<String>,
    tabs: &[(u64, String, String, bool, bool)],
    windowed: bool,
) -> Value {
    let mut lines = vec![format!(
        "Attached to the person's window in {space_name} ({} tab{}). Tabs you act on here are \
         signed in as the person is. Call `release` when done to detach without closing their \
         window.",
        tabs.len(),
        if tabs.len() == 1 { "" } else { "s" }
    )];
    for (id, title, url, loading, showing) in tabs {
        let mut marks = Vec::new();
        if *showing {
            marks.push("showing");
        }
        if *loading {
            marks.push("loading");
        }
        let marks = if marks.is_empty() {
            String::new()
        } else {
            format!(" ({})", marks.join(", "))
        };
        let display_title = if title.is_empty() {
            "(no title)"
        } else {
            title.as_str()
        };
        lines.push(format!(
            "- {}{marks}: {display_title} — {url}",
            tab_name(*id),
        ));
    }
    let tab_list: Vec<Value> = tabs
        .iter()
        .map(|(id, title, url, loading, showing)| {
            json!({
                "id": tab_name(*id),
                "title": title,
                "url": url,
                "loading": loading,
                "showing": showing,
            })
        })
        .collect();
    let mut response = json!({
        "text": lines.join("\n"),
        "space": space_name,
        "space_id": space_id.to_string(),
        "tabs": tab_list,
        "windowed": windowed,
    });
    if let Some(wid) = window_id {
        response["window_id"] = Value::String(wid);
    }
    response
}

pub(super) async fn take_over(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let parsed = parse_take_over_params(params)?;
    let _ = parsed.reason;
    let space_filter = parsed.space_filter;
    let window_number_filter = parsed.window_number;
    let target_tab_id = parsed.tab_id;
    let (prev_window, prev_space_id, prev_claimed, agent_name) = cx.update(|cx| {
        let agent = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .ok_or_else(gone)?;
        Ok::<_, Error>((
            agent.window,
            agent.space_id,
            agent.claimed_user_space,
            agent.name.clone().unwrap_or_else(|| "An agent".to_string()),
        ))
    })?;
    let (window, space_id, space_name, window_id) = cx
        .update(|cx| {
            find_human_window(
                space_filter.as_deref(),
                window_number_filter,
                Some(connection),
                cx,
            )
        })
        .ok_or_else(|| take_over_not_found_error(space_filter.as_deref(), window_number_filter))?;
    if let Some(tab_id) = target_tab_id {
        let has_tab = window
            .update(cx, |this, _, _| this.space_has_tab(space_id, tab_id))
            .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
        if !has_tab {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!(
                    "Tab {} was not found in space {space_name}.",
                    tab_name(tab_id)
                ),
            ));
        }
    }
    acting(connection, cancel.as_ref(), cx)?;
    let already_same_claimed =
        prev_claimed && prev_window == Some(window) && prev_space_id == Some(space_id);
    if !already_same_claimed {
        if prev_claimed || prev_window.is_some() {
            cx.update(|cx| detach_current_workspace(connection, cx));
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
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.clear_tabs(connection);
            if let Some(agent) = agents.agents.get_mut(&connection) {
                agent.window = Some(window);
                agent.space_id = Some(space_id);
                agent.claimed_user_space = true;
                agent.last_delivered_space_id = None;
                lock_refs(&agent.refs).clear();
            }
        });
    }
    let (tabs, windowed) = window
        .update(cx, |this, win, cx| {
            if let Some(title) = parsed.title.as_deref() {
                this.set_agent_task_title(space_id, title.to_string(), true, cx);
            }
            if let Some(tab_id) = target_tab_id {
                this.agent_page(Some(space_id), tab_id, win, cx);
            }
            this.sync_takeover_overlay(Some(space_id), win, cx);
            let tabs: Vec<(u64, String, String, bool, bool)> = this
                .agent_tabs(Some(space_id), cx)
                .into_iter()
                .map(|t| (t.id, t.title, t.url, t.loading, t.showing))
                .collect();
            (tabs, this.agent_window_is_windowed(cx))
        })
        .map_err(|_| Error::new(code::FAILED, "The browser window was closed."))?;
    Ok(format_take_over_response(
        &space_name,
        space_id,
        window_id,
        &tabs,
        windowed,
    ))
}

// Spaces

pub(super) fn resolve_switch_space_target(
    wanted: &str,
    load_spaces: impl FnOnce() -> Vec<crate::prefs::SavedSpace>,
) -> Result<Option<crate::prefs::SavedSpace>, Error> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` is the name or id of a space from `spaces`.",
        ));
    }
    if wanted.eq_ignore_ascii_case("agents") {
        return Ok(None);
    }
    load_spaces()
        .into_iter()
        .find(|space| {
            space.id.to_string() == wanted || space.name.trim().eq_ignore_ascii_case(wanted)
        })
        .map(Some)
        .ok_or_else(|| {
            Error::new(
                code::REFUSED,
                format!("There is no space called {wanted:?}. `spaces` lists them."),
            )
        })
}

enum WindowSpaceLookup {
    Claimable {
        window: WindowHandle<BrowserWindow>,
        space_id: u64,
        space_name: String,
    },
    Busy {
        space_name: String,
    },
    NotFound,
}

fn find_switch_space_in_windows(
    wanted: &str,
    caller_connection: u64,
    cx: &mut App,
) -> WindowSpaceLookup {
    let allow_private =
        crate::agent::policy::allow_private_windows(&crate::settings::current().agent_policy());
    let mut busy: Option<String> = None;
    let windows = cx.window_stack().unwrap_or_else(|| cx.windows());
    for window in windows
        .into_iter()
        .filter_map(|w| w.downcast::<BrowserWindow>())
    {
        let Ok(check) = window.update(cx, |this, _, _| {
            if !allow_private && this.is_private() {
                return Ok(None);
            }
            this.check_switch_space_target(wanted, caller_connection)
                .into_claim_result()
        }) else {
            continue;
        };
        match check {
            Ok(Some((space_id, space_name))) => {
                return WindowSpaceLookup::Claimable {
                    window,
                    space_id,
                    space_name,
                };
            }
            Err(space_name) => {
                if busy.is_none() {
                    busy = Some(space_name);
                }
            }
            Ok(None) => {}
        }
    }
    match busy {
        Some(space_name) => WindowSpaceLookup::Busy { space_name },
        None => WindowSpaceLookup::NotFound,
    }
}

pub(super) enum SwitchOutcome {
    Agents {
        window: WindowHandle<BrowserWindow>,
        space_id: Option<u64>,
    },
    UserSpace {
        window: WindowHandle<BrowserWindow>,
        window_space_id: Option<u64>,
        space_id: u64,
        space_name: String,
    },
}

pub(super) fn attach_space_for_connection(
    connection: u64,
    wanted: &str,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<SwitchOutcome, Error> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`space` is the name or id of a space from `spaces`.",
        ));
    }

    if wanted.eq_ignore_ascii_case("agents") {
        cx.update(|cx| {
            let claimed = cx
                .global::<Agents>()
                .agents
                .get(&connection)
                .is_some_and(|agent| agent.claimed_user_space);
            if claimed {
                detach_current_workspace(connection, cx);
            }
        });
        let (window, space_id) = cx.update(|cx| {
            workspace_or_new(
                connection,
                Some("Agents".to_string()),
                Some("agents".to_string()),
                cx,
            )
        })?;
        let changed = window
            .update(cx, |this, window, cx| {
                this.agent_enters(space_id, None, window, cx)
            })
            .map_err(|_| no_window())?;
        cx.update(|cx| {
            let agents = cx.global_mut::<Agents>();
            agents.fast_router.clear_tabs(connection);
            agents.fast_router.set_space_name(connection, None);
            if changed {
                if let Some(agent) = agents.agents.get_mut(&connection) {
                    lock_refs(&agent.refs).clear();
                }
            }
        });
        return Ok(SwitchOutcome::Agents { window, space_id });
    }

    match cx.update(|cx| find_switch_space_in_windows(wanted, connection, cx)) {
        WindowSpaceLookup::Busy { space_name } => {
            return Err(Error::new(
                code::FAILED,
                format!("Space {space_name} is currently in use by another agent."),
            ));
        }
        WindowSpaceLookup::Claimable {
            window,
            space_id,
            space_name,
        } => {
            acting(connection, cancel, cx)?;
            let (prev_window, prev_space_id, prev_claimed, agent_name) = cx.update(|cx| {
                let agent = cx
                    .global::<Agents>()
                    .agents
                    .get(&connection)
                    .ok_or_else(gone)?;
                Ok::<_, Error>((
                    agent.window,
                    agent.space_id,
                    agent.claimed_user_space,
                    agent.name.clone().unwrap_or_else(|| "An agent".to_string()),
                ))
            })?;
            let already_same_claimed =
                prev_claimed && prev_window == Some(window) && prev_space_id == Some(space_id);
            if !already_same_claimed {
                if prev_claimed || prev_window.is_some() {
                    cx.update(|cx| detach_current_workspace(connection, cx));
                }
                let claimed = window
                    .update(cx, |this, _, cx| {
                        this.claim_space(space_id, connection, agent_name, cx)
                    })
                    .map_err(|_| no_window())?;
                if !claimed {
                    return Err(Error::new(
                        code::FAILED,
                        format!(
                            "Could not claim space {space_name}; it may already be in use or closed."
                        ),
                    ));
                }
                cx.update(|cx| {
                    let agents = cx.global_mut::<Agents>();
                    agents.fast_router.set_paused(connection, false);
                    agents.fast_router.clear_tabs(connection);
                    agents
                        .fast_router
                        .set_space_name(connection, Some(space_name.clone()));
                    if let Some(agent) = agents.agents.get_mut(&connection) {
                        agent.window = Some(window);
                        agent.space_id = Some(space_id);
                        agent.claimed_user_space = true;
                        agent.last_delivered_space_id = None;
                        lock_refs(&agent.refs).clear();
                    }
                    hold_to_guardrails(connection, cx);
                });
            }
            window
                .update(cx, |this, win, cx| {
                    this.sync_takeover_overlay(Some(space_id), win, cx)
                })
                .ok();
            return Ok(SwitchOutcome::UserSpace {
                window,
                window_space_id: Some(space_id),
                space_id,
                space_name,
            });
        }
        WindowSpaceLookup::NotFound => {}
    }

    let Some(saved) = resolve_switch_space_target(wanted, || crate::prefs::spaces().0)? else {
        unreachable!("`agents` case handled above");
    };
    acting(connection, cancel, cx)?;
    cx.update(|cx| {
        let claimed = cx
            .global::<Agents>()
            .agents
            .get(&connection)
            .is_some_and(|agent| agent.claimed_user_space);
        if claimed {
            detach_current_workspace(connection, cx);
        }
    });
    let (window, space_id) = cx.update(|cx| {
        workspace_or_new(
            connection,
            Some(saved.name.clone()),
            saved.profile.clone(),
            cx,
        )
    })?;
    let changed = window
        .update(cx, |this, window, cx| {
            this.agent_enters(space_id, Some(&saved), window, cx)
        })
        .map_err(|_| no_window())?;
    cx.update(|cx| {
        let agents = cx.global_mut::<Agents>();
        agents.fast_router.clear_tabs(connection);
        agents
            .fast_router
            .set_space_name(connection, Some(saved.name.clone()));
        if changed {
            if let Some(agent) = agents.agents.get_mut(&connection) {
                lock_refs(&agent.refs).clear();
            }
        }
    });
    Ok(SwitchOutcome::UserSpace {
        window,
        window_space_id: space_id,
        space_id: saved.id,
        space_name: saved.name,
    })
}

/// Moves an agent's window into one of the person's spaces, or back to the
/// Agents space.
pub(super) async fn switch_space(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let wanted = params
        .get("space")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match attach_space_for_connection(connection, wanted, cancel.as_ref(), cx)? {
        SwitchOutcome::Agents { .. } => Ok(json!({
            "text": "Your workspace is back in the Agents space, signed in nowhere.",
            "current": "agents",
        })),
        SwitchOutcome::UserSpace {
            space_id,
            space_name,
            ..
        } => Ok(json!({
            "text": format!(
                "Your workspace is now in {space_name}. Tabs you open from here are placed in {space_name} and signed in as the person is there."
            ),
            "current": space_id.to_string(),
            "space_id": space_id.to_string(),
            "space": space_name,
        })),
    }
}

// Tabs

pub(super) fn parse_hand_off_reason(params: &Value) -> Result<String, Error> {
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

pub(super) async fn hand_off(
    connection: u64,
    params: &Value,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let reason = parse_hand_off_reason(params)?;
    let kind = params
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tab = super::named_tab(params)?;
    let non_blocking = params
        .get("non_blocking")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    window
        .update(cx, |this, win, cx| {
            if let Some(tab_id) = tab {
                if let Some(resolved) = this.agent_tab(space_id, Some(tab_id)) {
                    let _ = this.agent_page(space_id, resolved, win, cx);
                }
            }
            this.agent_handoff(space_id, reason.clone(), win, cx);
            if let Some(sid) = space_id {
                this.note_agent_step(sid, reason.clone(), None, None, cx);
            }
        })
        .map_err(|_| no_window())?;
    if non_blocking {
        let task_id = cx.update(|cx| {
            let agents = cx.global_mut::<Agents>();
            let tid = agents
                .agents
                .get(&connection)
                .and_then(|a| a.task_id.clone());
            if let Some(ref tid) = tid {
                if let Some(task) = agents.tasks.get_mut(tid) {
                    task.state = TaskState::HandedOff;
                    task.hand_off_reason = Some(reason.clone());
                }
            }
            tid
        });
        let mut out = if let Some(tid) = task_id {
            json!({
                "text": format!(
                    "Handed off task {tid} to the person (non-blocking). They can take over and \
                     you can later claim it again."
                ),
                "task_id": tid,
                "state": TaskState::HandedOff.as_str(),
            })
        } else {
            json!({
                "text": "Handed off to the person (non-blocking).",
                "state": TaskState::HandedOff.as_str(),
            })
        };
        if let Some(ref kind) = kind {
            out["kind"] = Value::String(kind.clone());
        }
        return Ok(out);
    }
    let mut out = json!({
        "text": "Handed off. Ask the user to complete the step, click Resume Agent (交回 Agent) and reply. Take a fresh snapshot when control returns.",
    });
    if let Some(ref kind) = kind {
        out["kind"] = Value::String(kind.clone());
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaitForControlConfig {
    pub(super) max_checks: Option<u32>,
    pub(super) poll_interval: Duration,
    pub(super) timeout: Duration,
}

pub(super) fn parse_wait_for_control_timeout(params: &Value) -> Duration {
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(300_000)
        .clamp(1_000, 600_000);
    Duration::from_millis(timeout_ms)
}

pub(super) fn parse_wait_for_control_config(params: &Value) -> WaitForControlConfig {
    let has_timeout = params.get("timeout_ms").and_then(Value::as_u64).is_some();
    let max_checks = if let Some(v) = params.get("max_checks").and_then(Value::as_u64) {
        Some(v.clamp(1, 300) as u32)
    } else if has_timeout {
        None
    } else {
        Some(20)
    };
    let poll_interval_ms = params
        .get("poll_interval_ms")
        .and_then(Value::as_u64)
        .unwrap_or(1_000)
        .clamp(100, 10_000);
    WaitForControlConfig {
        max_checks,
        poll_interval: Duration::from_millis(poll_interval_ms),
        timeout: parse_wait_for_control_timeout(params),
    }
}

fn check_control_paused(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<bool, Error> {
    check_cancel(cancel)?;
    cx.update(|cx| refuse_if_stopped_or_closed(connection, true, cx))?;
    let (window, space_id) = cx
        .update(|cx| workspace_of(connection, cx))
        .ok_or_else(no_window)?;
    window
        .update(cx, |this, _, _| this.agent_is_paused(space_id))
        .map_err(|_| no_window())
}

pub(super) fn format_wait_for_control_exhausted(checks: u32, max_checks: Option<u32>) -> Value {
    match max_checks {
        Some(limit) => json!({
            "text": format!(
                "Control was not handed back after {limit} checks. Do not call wait_for_control again; report the blocker to the user and stop so they can respond."
            ),
            "resumed": false,
            "should_stop": true,
            "checks": checks,
            "max_checks": limit,
        }),
        None => json!({
            "text": "Timed out waiting for the person to hand control back. Do not call wait_for_control again; report the blocker to the user and stop so they can respond.",
            "resumed": false,
            "should_stop": true,
            "checks": checks,
        }),
    }
}

pub(super) async fn wait_for_control(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let config = parse_wait_for_control_config(params);
    let explicit_timeout = params.get("timeout_ms").and_then(Value::as_u64).is_some();
    let deadline = std::time::Instant::now() + config.timeout;
    let mut checks: u32 = 0;

    if let Some(limit) = config.max_checks {
        loop {
            checks += 1;
            if !check_control_paused(connection, cancel.as_ref(), cx)? {
                return Ok(json!({
                    "text": "The person handed control back. Take a new snapshot before you go on.",
                    "resumed": true,
                    "checks": checks,
                    "max_checks": limit,
                }));
            }
            if checks >= limit {
                return Ok(format_wait_for_control_exhausted(checks, Some(limit)));
            }
            if explicit_timeout && std::time::Instant::now() >= deadline {
                return Ok(format_wait_for_control_exhausted(checks, None));
            }
            let next_check = std::time::Instant::now() + config.poll_interval;
            loop {
                let now = std::time::Instant::now();
                if now >= next_check {
                    break;
                }
                let slice = (next_check - now).min(Duration::from_millis(100));
                cx.background_executor().timer(slice).await;
                if !check_control_paused(connection, cancel.as_ref(), cx)? {
                    return Ok(json!({
                        "text": "The person handed control back. Take a new snapshot before you go on.",
                        "resumed": true,
                        "checks": checks,
                        "max_checks": limit,
                    }));
                }
                if explicit_timeout && std::time::Instant::now() >= deadline {
                    return Ok(format_wait_for_control_exhausted(checks, None));
                }
            }
        }
    }

    loop {
        checks = checks.saturating_add(1);
        if !check_control_paused(connection, cancel.as_ref(), cx)? {
            return Ok(json!({
                "text": "The person handed control back. Take a new snapshot before you go on.",
                "resumed": true,
                "checks": checks,
            }));
        }
        if std::time::Instant::now() >= deadline {
            return Ok(format_wait_for_control_exhausted(checks, None));
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}
