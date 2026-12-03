//! Consolidated native Orbit control tools (`space`, `split`, `pins`,
//! `history`, `extensions`, and extended `downloads`).

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use gpui::{App, AsyncApp, WindowHandle};
use gpui_cef::DownloadAction;
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use super::Agents;
use crate::browser::BrowserWindow;
use crate::downloads::{state_name, Downloads};
use crate::history::{now_ms, rank, History};

fn check_cancel(cancel: Option<&Arc<AtomicBool>>) -> Result<(), Error> {
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        Err(Error::new(code::REFUSED, "Cancelled."))
    } else {
        Ok(())
    }
}

fn ensure_connected(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<(), Error> {
    check_cancel(cancel)?;
    cx.update(|cx| {
        super::check_space(connection, cx)?;
        let agents = cx.global::<Agents>();
        let agent = agents
            .agents
            .get(&connection)
            .ok_or_else(|| Error::new(code::STOPPED, "Agent is no longer connected."))?;
        if agent.stopped {
            return Err(Error::new(code::STOPPED, "Agent has stopped."));
        }
        agent.live.check()
    })
}

fn workspace_window(
    connection: u64,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, Option<u64>), Error> {
    if let Some(agent) = cx.global::<Agents>().agents.get(&connection) {
        if let Some(window) = agent.window {
            if window.read(cx).is_ok() {
                return Ok((window, agent.space_id));
            }
        }
    }
    let window = crate::browser::frontmost_window(cx)
        .or_else(|| {
            cx.windows().into_iter().find_map(|w| {
                let bw = w.downcast::<BrowserWindow>()?;
                bw.read(cx)
                    .is_ok_and(|this| this.is_normal_human_window())
                    .then_some(bw)
            })
        })
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|w| w.downcast::<BrowserWindow>())
        })
        .ok_or_else(|| {
            Error::new(
                code::FAILED,
                "No Orbit browser window is open. Call `open` first.",
            )
        })?;
    Ok((window, None))
}

fn normal_window_for_space_create(cx: &mut App) -> Result<WindowHandle<BrowserWindow>, Error> {
    crate::browser::frontmost_window(cx)
        .or_else(|| {
            cx.windows().into_iter().find_map(|w| {
                let bw = w.downcast::<BrowserWindow>()?;
                bw.read(cx)
                    .is_ok_and(|this| this.is_normal_human_window())
                    .then_some(bw)
            })
        })
        .ok_or_else(|| Error::new(code::FAILED, "No normal Orbit browser window is open."))
}

fn window_for_space_query(
    connection: u64,
    space_arg: Option<&str>,
    cx: &mut App,
) -> Result<(WindowHandle<BrowserWindow>, u64), Error> {
    let (window, agent_space_id) = workspace_window(connection, cx)?;
    let Some(arg) = space_arg else {
        let id = agent_space_id
            .or_else(|| window.read(cx).ok().map(|this| this.current_space_id()))
            .ok_or_else(|| failed("Window closed."))?;
        return Ok((window, id));
    };
    if let Ok(Some(id)) = window
        .read(cx)
        .map(|this| this.agent_resolve_space(Some(arg)))
    {
        return Ok((window, id));
    }
    for w in cx.windows() {
        let Some(bw) = w.downcast::<BrowserWindow>() else {
            continue;
        };
        if let Ok(Some(id)) = bw.read(cx).map(|this| this.agent_resolve_space(Some(arg))) {
            return Ok((bw, id));
        }
    }
    Err(failed("Space not found."))
}

fn parse_tab_id(name: &str) -> Result<u64, Error> {
    name.rsplit('t')
        .next()
        .and_then(|digits| digits.parse().ok())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                format!("{name:?} is not a tab id. `tabs` lists yours, such as t3."),
            )
        })
}

fn parse_u64_id(val: &Value, field: &str) -> Result<u64, Error> {
    match val {
        Value::Number(n) => n.as_u64().ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                format!("`{field}` must be a non-negative integer."),
            )
        }),
        Value::String(s) => s.trim().parse::<u64>().map_err(|_| {
            Error::new(
                code::BAD_REQUEST,
                format!("`{field}` must be a non-negative integer."),
            )
        }),
        _ => Err(Error::new(
            code::BAD_REQUEST,
            format!("`{field}` is required."),
        )),
    }
}

fn required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, Error> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, format!("`{key}` is required.")))
}

fn bad_request(msg: impl Into<String>) -> Error {
    Error::new(code::BAD_REQUEST, msg.into())
}

fn failed(msg: impl Into<String>) -> Error {
    Error::new(code::FAILED, msg.into())
}

// ---------------------------------------------------------------------------
// 1. `space`
// ---------------------------------------------------------------------------

pub(super) fn space(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("info");
    let space_arg = params.get("space").and_then(Value::as_str);

    match action {
        "info" => {
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, _, cx| {
                    let mut info = this
                        .agent_space_info(id)
                        .ok_or_else(|| failed("Space not found."))?;
                    let (adblock_enabled, adblock_blocked_count) = this.space_adblock_state(id, cx);
                    if let Some(obj) = info.as_object_mut() {
                        obj.insert("adblock_enabled".into(), json!(adblock_enabled));
                        obj.insert(
                            "adblock_blocked_count".into(),
                            json!(adblock_blocked_count),
                        );
                    }
                    let name = info["name"].as_str().unwrap_or("");
                    let count = info["tab_count"].as_u64().unwrap_or(0);
                    Ok(json!({
                        "space": info,
                        "text": format!("Space {id} ({name}): {count} tab(s), adblock={adblock_enabled} (blocked {adblock_blocked_count})."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "list_tabs" => {
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, _, cx| {
                    let tabs = this.space_tabs(id, cx);
                    let items: Vec<Value> = tabs
                        .iter()
                        .map(|t| {
                            json!({
                                "tab": format!("t{}", t.id),
                                "id": t.id,
                                "title": t.title,
                                "url": t.url,
                                "loading": t.loading,
                                "showing": t.showing,
                            })
                        })
                        .collect();
                    let lines: Vec<String> = tabs
                        .iter()
                        .map(|t| {
                            let mark = if t.showing { "*" } else { " " };
                            format!("{mark} t{} — {} ({})", t.id, t.title, t.url)
                        })
                        .collect();
                    let text = if lines.is_empty() {
                        format!("Space {id} has no tabs.")
                    } else {
                        lines.join("\n")
                    };
                    Ok(json!({
                        "space_id": id,
                        "tabs": items,
                        "count": items.len(),
                        "text": text,
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "create" => {
            let name = required_str(params, "name")?.to_string();
            let profile = params
                .get("profile")
                .and_then(Value::as_str)
                .map(str::to_string);
            let theme = params.get("theme").and_then(Value::as_str);
            let window = cx.update(normal_window_for_space_create)?;
            window
                .update(cx, |this, _, cx| {
                    let info = this
                        .agent_space_create(name, profile, theme, cx)
                        .map_err(bad_request)?;
                    let id = info["id"].as_u64().unwrap_or(0);
                    let space_name = info["name"].as_str().unwrap_or("");
                    Ok(json!({
                        "space": info,
                        "text": format!("Created space {id} ({space_name})."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "rename" => {
            let name = required_str(params, "name")?.to_string();
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, _, cx| {
                    this.agent_space_rename(id, name.clone(), cx)
                        .map_err(bad_request)?;
                    Ok(json!({
                        "space_id": id,
                        "name": name,
                        "text": format!("Renamed space {id} to {name}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "delete" => {
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, window, cx| {
                    this.agent_space_delete(id, window, cx).map_err(failed)?;
                    Ok(json!({
                        "space_id": id,
                        "deleted": true,
                        "text": format!("Deleted space {id}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "set_theme" => {
            let theme = required_str(params, "theme")?;
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, _, cx| {
                    this.agent_space_set_theme(id, theme, cx)
                        .map_err(bad_request)?;
                    Ok(json!({
                        "space_id": id,
                        "theme": theme,
                        "text": format!("Set theme of space {id} to {theme}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "suspend" => {
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, _, cx| {
                    let slept = this.agent_space_suspend(id, cx);
                    Ok(json!({
                        "space_id": id,
                        "suspended": slept,
                        "text": format!("Suspended {slept} background tab(s) in space {id}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "wake" => {
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, window, cx| {
                    let woken = this.agent_space_wake(id, window, cx);
                    Ok(json!({
                        "space_id": id,
                        "woken": woken,
                        "text": format!("Woke {woken} tab(s) in space {id}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "set_adblock" => {
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| bad_request("`enabled` (boolean) is required for set_adblock."))?;
            let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
            window
                .update(cx, |this, _, cx| {
                    if this.agent_space_info(id).is_none() {
                        return Err(failed("Space not found."));
                    }
                    this.set_space_adblock(id, enabled, cx);
                    let (adblock_enabled, adblock_blocked_count) = this.space_adblock_state(id, cx);
                    Ok(json!({
                        "space_id": id,
                        "adblock_enabled": adblock_enabled,
                        "adblock_blocked_count": adblock_blocked_count,
                        "text": format!("Set adblock for space {id} to {adblock_enabled}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        other => Err(bad_request(format!("Unknown `space` action {other:?}."))),
    }
}

// ---------------------------------------------------------------------------
// 2. `split`
// ---------------------------------------------------------------------------

pub(super) fn split(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status");

    let (window, _) = cx.update(|cx| workspace_window(connection, cx))?;

    match action {
        "status" => window
            .update(cx, |this, _, _| {
                let status = this.agent_split_status();
                let layout = status["layout"].as_str().unwrap_or("single");
                let count = status["pane_count"].as_u64().unwrap_or(1);
                Ok(json!({
                    "split": status,
                    "text": format!("Split layout: {layout} ({count} pane(s))."),
                }))
            })
            .map_err(|_| failed("Window closed."))?,

        "join" => {
            let tab_a = parse_tab_id(required_str(params, "tab")?)?;
            let tab_b = parse_tab_id(required_str(params, "other_tab")?)?;
            let side = params.get("side").and_then(Value::as_str);
            window
                .update(cx, |this, window, cx| {
                    let status = this
                        .agent_split_join(tab_a, tab_b, side, window, cx)
                        .map_err(bad_request)?;
                    Ok(json!({
                        "split": status,
                        "text": format!("Joined t{tab_a} and t{tab_b} in split view."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "add" => {
            let tab_id = parse_tab_id(required_str(params, "tab")?)?;
            window
                .update(cx, |this, window, cx| {
                    let status = this
                        .agent_split_add(tab_id, window, cx)
                        .map_err(bad_request)?;
                    Ok(json!({
                        "split": status,
                        "text": format!("Added t{tab_id} to split view."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "remove" => {
            let tab_id = parse_tab_id(required_str(params, "tab")?)?;
            window
                .update(cx, |this, _, cx| {
                    let status = this.agent_split_remove(tab_id, cx).map_err(bad_request)?;
                    Ok(json!({
                        "split": status,
                        "text": format!("Removed t{tab_id} from split view."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "set_layout" => {
            let layout = required_str(params, "layout")?;
            window
                .update(cx, |this, window, cx| {
                    let status = this
                        .agent_split_set_layout(layout, window, cx)
                        .map_err(bad_request)?;
                    Ok(json!({
                        "split": status,
                        "text": format!("Set split layout to {layout}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "separate" => {
            let tab_id = match params.get("tab").and_then(Value::as_str) {
                Some(t) => Some(parse_tab_id(t)?),
                None => None,
            };
            window
                .update(cx, |this, _, cx| {
                    let status = this.agent_split_separate(tab_id, cx).map_err(bad_request)?;
                    Ok(json!({
                        "split": status,
                        "text": "Separated split view.",
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        other => Err(bad_request(format!("Unknown `split` action {other:?}."))),
    }
}

// ---------------------------------------------------------------------------
// 3. `pins`
// ---------------------------------------------------------------------------

pub(super) fn pins(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");
    let space_arg = params.get("space").and_then(Value::as_str);

    let (window, agent_space_id) = cx.update(|cx| workspace_window(connection, cx))?;

    match action {
        "list" => window
            .update(cx, |this, _, cx| {
                let space_id = match space_arg {
                    Some(_) => this
                        .agent_resolve_space(space_arg)
                        .ok_or_else(|| failed("Space not found."))?,
                    None => agent_space_id.unwrap_or_else(|| this.current_space_id()),
                };
                let data = this
                    .agent_pins_list(space_id, cx)
                    .ok_or_else(|| failed("Space not found."))?;
                let fav_count = data["favorites"].as_array().map_or(0, Vec::len);
                let pin_count = data["pinned"].as_array().map_or(0, Vec::len);
                let folder_count = data["folders"].as_array().map_or(0, Vec::len);
                Ok(json!({
                    "space_id": space_id,
                    "favorites": data["favorites"],
                    "pinned": data["pinned"],
                    "folders": data["folders"],
                    "text": format!("Space {space_id}: {fav_count} favorite(s), {pin_count} pinned tab(s), {folder_count} folder(s)."),
                }))
            })
            .map_err(|_| failed("Window closed."))?,

        "pin" | "unpin" => {
            let tab_id = parse_tab_id(required_str(params, "tab")?)?;
            let pinned = action == "pin";
            window
                .update(cx, |this, _, cx| {
                    let space_id = match space_arg {
                        Some(_) => this
                            .agent_resolve_space(space_arg)
                            .ok_or_else(|| failed("Space not found."))?,
                        None => agent_space_id.unwrap_or_else(|| this.current_space_id()),
                    };
                    this.agent_set_pin(space_id, tab_id, pinned, cx)
                        .map_err(failed)?;
                    Ok(json!({
                        "space_id": space_id,
                        "tab": format!("t{tab_id}"),
                        "pinned": pinned,
                        "text": if pinned {
                            format!("Pinned t{tab_id}.")
                        } else {
                            format!("Unpinned t{tab_id}.")
                        },
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "favorite" | "unfavorite" => {
            let tab_id = parse_tab_id(required_str(params, "tab")?)?;
            let favorite = action == "favorite";
            window
                .update(cx, |this, _, cx| {
                    let space_id = match space_arg {
                        Some(_) => this
                            .agent_resolve_space(space_arg)
                            .ok_or_else(|| failed("Space not found."))?,
                        None => agent_space_id.unwrap_or_else(|| this.current_space_id()),
                    };
                    this.agent_set_favorite(space_id, tab_id, favorite, cx)
                        .map_err(failed)?;
                    Ok(json!({
                        "space_id": space_id,
                        "tab": format!("t{tab_id}"),
                        "favorite": favorite,
                        "text": if favorite {
                            format!("Added t{tab_id} to favorites.")
                        } else {
                            format!("Removed t{tab_id} from favorites.")
                        },
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "folder_create" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("New folder")
                .to_string();
            let parent = match params.get("folder_id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(parse_u64_id(v, "folder_id")?),
            };
            window
                .update(cx, |this, _, cx| {
                    let space_id = match space_arg {
                        Some(_) => this
                            .agent_resolve_space(space_arg)
                            .ok_or_else(|| failed("Space not found."))?,
                        None => agent_space_id.unwrap_or_else(|| this.current_space_id()),
                    };
                    let folder = this
                        .agent_folder_create(space_id, name, parent, cx)
                        .map_err(failed)?;
                    let fid = folder["id"].as_u64().unwrap_or(0);
                    let fname = folder["name"].as_str().unwrap_or("");
                    Ok(json!({
                        "folder": folder,
                        "text": format!("Created folder {fid} ({fname})."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "folder_move" => {
            let tab_id = parse_tab_id(required_str(params, "tab")?)?;
            let folder_id = match params.get("folder_id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(parse_u64_id(v, "folder_id")?),
            };
            window
                .update(cx, |this, _, cx| {
                    let space_id = match space_arg {
                        Some(_) => this
                            .agent_resolve_space(space_arg)
                            .ok_or_else(|| failed("Space not found."))?,
                        None => agent_space_id.unwrap_or_else(|| this.current_space_id()),
                    };
                    this.agent_folder_move_tab(space_id, tab_id, folder_id, cx)
                        .map_err(failed)?;
                    Ok(json!({
                        "space_id": space_id,
                        "tab": format!("t{tab_id}"),
                        "folder_id": folder_id,
                        "text": match folder_id {
                            Some(fid) => format!("Moved t{tab_id} into folder {fid}."),
                            None => format!("Moved t{tab_id} out of folder."),
                        },
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "folder_delete" => {
            let fid = parse_u64_id(
                params.get("folder_id").unwrap_or(&Value::Null),
                "folder_id",
            )?;
            window
                .update(cx, |this, _, cx| {
                    let space_id = match space_arg {
                        Some(_) => this
                            .agent_resolve_space(space_arg)
                            .ok_or_else(|| failed("Space not found."))?,
                        None => agent_space_id.unwrap_or_else(|| this.current_space_id()),
                    };
                    this.agent_folder_delete(space_id, fid, cx)
                        .map_err(failed)?;
                    Ok(json!({
                        "space_id": space_id,
                        "folder_id": fid,
                        "deleted": true,
                        "text": format!("Deleted folder {fid}."),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        other => Err(bad_request(format!("Unknown `pins` action {other:?}."))),
    }
}

// ---------------------------------------------------------------------------
// 4. `history`
// ---------------------------------------------------------------------------

pub(super) fn history(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("recent");
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 200) as usize;

    let profile = cx.update(|cx| {
        workspace_window(connection, cx)
            .ok()
            .and_then(|(win, _)| {
                win.read_with(cx, |this, _| this.extensions_profile().map(str::to_string))
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| crate::extensions::MAIN_PROFILE.to_string())
    });

    match action {
        "recent" => {
            let entries = cx.update(|cx| {
                let history = History::global(cx);
                history
                    .read(cx)
                    .recent(&profile, limit)
                    .into_iter()
                    .map(|e| {
                        json!({
                            "url": e.url,
                            "title": e.title,
                            "visits": e.visits,
                            "typed": e.typed,
                            "last_visit": e.last_visit,
                        })
                    })
                    .collect::<Vec<_>>()
            });
            let text = if entries.is_empty() {
                "No recent history.".to_string()
            } else {
                entries
                    .iter()
                    .map(|e| {
                        format!(
                            "- {} ({})",
                            e["title"].as_str().unwrap_or(""),
                            e["url"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(json!({
                "entries": entries,
                "count": entries.len(),
                "text": text,
            }))
        }

        "search" => {
            let query = required_str(params, "query")?.to_string();
            let entries = cx.update(|cx| {
                let history = History::global(cx);
                let h = history.read(cx);
                let all = h.entries(&profile);
                rank(&query, all, now_ms(), limit)
                    .into_iter()
                    .map(|e| {
                        json!({
                            "url": e.url,
                            "title": e.title,
                            "visits": e.visits,
                            "typed": e.typed,
                            "last_visit": e.last_visit,
                        })
                    })
                    .collect::<Vec<_>>()
            });
            let text = if entries.is_empty() {
                format!("No history matches {query:?}.")
            } else {
                entries
                    .iter()
                    .map(|e| {
                        format!(
                            "- {} ({})",
                            e["title"].as_str().unwrap_or(""),
                            e["url"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(json!({
                "query": query,
                "entries": entries,
                "count": entries.len(),
                "text": text,
            }))
        }

        "forget" => {
            let url = required_str(params, "url")?.to_string();
            cx.update(|cx| {
                let history = History::global(cx);
                history.update(cx, |h, cx| h.forget(&profile, &url, cx));
            });
            Ok(json!({
                "url": url,
                "forgotten": true,
                "text": format!("Forgot {url} from history."),
            }))
        }

        other => Err(bad_request(format!("Unknown `history` action {other:?}."))),
    }
}

// ---------------------------------------------------------------------------
// 5. `extensions`
// ---------------------------------------------------------------------------

pub(super) fn extensions(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");

    let (window, _) = cx.update(|cx| workspace_window(connection, cx))?;

    match action {
        "list" => window
            .update(cx, |this, _, cx| {
                let items = this.agent_extensions_list(cx);
                let text = if items.is_empty() {
                    "No extensions installed.".to_string()
                } else {
                    items
                        .iter()
                        .map(|e| {
                            format!(
                                "- [{}] {} v{} ({})",
                                e["id"].as_str().unwrap_or(""),
                                e["name"].as_str().unwrap_or(""),
                                e["version"].as_str().unwrap_or(""),
                                if e["enabled"].as_bool().unwrap_or(false) {
                                    "enabled"
                                } else {
                                    "disabled"
                                }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(json!({
                    "extensions": items,
                    "count": items.len(),
                    "text": text,
                }))
            })
            .map_err(|_| failed("Window closed."))?,

        "info" => {
            let id = required_str(params, "id")?;
            window
                .update(cx, |this, _, cx| {
                    let info = this
                        .agent_extension_info(id, cx)
                        .ok_or_else(|| failed(format!("Extension {id:?} not found.")))?;
                    let name = info["name"].as_str().unwrap_or("");
                    let ver = info["version"].as_str().unwrap_or("");
                    Ok(json!({
                        "extension": info,
                        "text": format!("{name} v{ver} ({id})"),
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "set_enabled" => {
            let id = required_str(params, "id")?;
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| bad_request("`enabled` (boolean) is required for set_enabled."))?;
            window
                .update(cx, |this, _, cx| {
                    this.agent_extension_set_enabled(id, enabled, cx)
                        .map_err(failed)?;
                    Ok(json!({
                        "id": id,
                        "enabled": enabled,
                        "text": if enabled {
                            format!("Enabled extension {id}.")
                        } else {
                            format!("Disabled extension {id}.")
                        },
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        "pin" => {
            let id = required_str(params, "id")?;
            let pinned = params
                .get("pinned")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            window
                .update(cx, |this, _, cx| {
                    this.agent_extension_pin(id, pinned, cx).map_err(failed)?;
                    Ok(json!({
                        "id": id,
                        "pinned": pinned,
                        "text": if pinned {
                            format!("Pinned extension {id}.")
                        } else {
                            format!("Unpinned extension {id}.")
                        },
                    }))
                })
                .map_err(|_| failed("Window closed."))?
        }

        other => Err(bad_request(format!(
            "Unknown `extensions` action {other:?}."
        ))),
    }
}

// ---------------------------------------------------------------------------
// 6. `downloads` (extended)
// ---------------------------------------------------------------------------

pub(super) fn downloads(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");

    if action == "list" {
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
            let downloads = Downloads::global(cx);
            let list = downloads.read(cx).list();
            let active_count = list.items().iter().filter(|item| item.is_active()).count();
            let mut items = Vec::new();
            let mut lines = Vec::new();
            for item in list
                .items()
                .iter()
                .filter(|item| !active_only || item.is_active())
                .take(limit)
            {
                let name = item.name();
                let path = item.path.to_string_lossy().into_owned();
                let state = state_name(item.state);
                lines.push(format!("- [{}] {} ({}, {})", item.key, name, state, path));
                items.push(json!({
                    "id": item.key,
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
        return Ok(json!({
            "downloads": items,
            "count": items.len(),
            "active": active_count,
            "text": text,
        }));
    }

    let key = parse_u64_id(params.get("id").unwrap_or(&Value::Null), "id")?;
    match action {
        "pause" | "resume" | "cancel" => {
            let dl_action = match action {
                "pause" => DownloadAction::Pause,
                "resume" => DownloadAction::Resume,
                _ => DownloadAction::Cancel,
            };
            cx.update(|cx| {
                let downloads = Downloads::global(cx);
                downloads.update(cx, |d, cx| {
                    if d.list().item(key).is_none() {
                        return Err(failed(format!("Download {key} not found.")));
                    }
                    d.control(key, dl_action, cx);
                    Ok(())
                })
            })?;
            Ok(json!({
                "id": key,
                "action": action,
                "text": format!("Download {key}: {action} requested."),
            }))
        }
        "reveal" => {
            cx.update(|cx| {
                let downloads = Downloads::global(cx);
                let d = downloads.read(cx);
                if d.list().item(key).is_none() {
                    return Err(failed(format!("Download {key} not found.")));
                }
                d.reveal(key, cx);
                Ok(())
            })?;
            Ok(json!({
                "id": key,
                "action": "reveal",
                "text": format!("Revealed download {key} in Finder."),
            }))
        }
        "forget" => {
            cx.update(|cx| {
                let downloads = Downloads::global(cx);
                downloads.update(cx, |d, cx| {
                    if d.list().item(key).is_none() {
                        return Err(failed(format!("Download {key} not found.")));
                    }
                    d.forget(key, cx);
                    Ok(())
                })
            })?;
            Ok(json!({
                "id": key,
                "action": "forget",
                "text": format!("Forgot download {key}."),
            }))
        }
        other => Err(bad_request(format!(
            "Unknown `downloads` action {other:?}."
        ))),
    }
}
