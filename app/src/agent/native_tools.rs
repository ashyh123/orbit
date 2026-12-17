//! Consolidated native Orbit control tools (`space`, `split`, `pins`,
//! `history`, `extensions`, and extended `downloads`).

use std::sync::{atomic::AtomicBool, Arc};

use gpui::{App, AsyncApp, Window, WindowHandle};
use gpui_cef::DownloadAction;
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use super::{
    tools::{bad_request, check_cancel, failed, opt_str, parse_tab_id, req_str},
    Agents,
};
use crate::browser::BrowserWindow;
use crate::downloads::{state_name, Downloads};
use crate::history::{now_ms, rank, Entry as HistoryEntry, History};

fn ensure_connected(
    connection: u64,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<(), Error> {
    check_cancel(cancel)?;
    cx.update(|cx| {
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

fn frontmost_normal_window(cx: &App) -> Option<WindowHandle<BrowserWindow>> {
    crate::browser::frontmost_window(cx).or_else(|| {
        cx.windows().into_iter().find_map(|w| {
            let bw = w.downcast::<BrowserWindow>()?;
            bw.read(cx)
                .is_ok_and(|this| this.is_normal_human_window())
                .then_some(bw)
        })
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
    let window = frontmost_normal_window(cx)
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|w| w.downcast::<BrowserWindow>())
        })
        .ok_or_else(|| failed("No Orbit browser window is open. Call `open` first."))?;
    Ok((window, None))
}

fn normal_window_for_space_create(cx: &mut App) -> Result<WindowHandle<BrowserWindow>, Error> {
    frontmost_normal_window(cx).ok_or_else(|| failed("No normal Orbit browser window is open."))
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

fn with_window<T>(
    window: WindowHandle<BrowserWindow>,
    cx: &mut AsyncApp,
    f: impl FnOnce(
        &mut BrowserWindow,
        &mut Window,
        &mut gpui::Context<BrowserWindow>,
    ) -> Result<T, Error>,
) -> Result<T, Error> {
    window.update(cx, f).map_err(|_| failed("Window closed."))?
}

fn with_space<T>(
    connection: u64,
    space_arg: Option<&str>,
    cx: &mut AsyncApp,
    f: impl FnOnce(
        &mut BrowserWindow,
        &mut Window,
        u64,
        &mut gpui::Context<BrowserWindow>,
    ) -> Result<T, Error>,
) -> Result<T, Error> {
    let (window, id) = cx.update(|cx| window_for_space_query(connection, space_arg, cx))?;
    with_window(window, cx, |this, win, cx| f(this, win, id, cx))
}

fn parse_u64_id(val: &Value, field: &str) -> Result<u64, Error> {
    match val {
        Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| bad_request(format!("`{field}` must be a non-negative integer."))),
        Value::String(s) => s
            .trim()
            .parse::<u64>()
            .map_err(|_| bad_request(format!("`{field}` must be a non-negative integer."))),
        _ => Err(bad_request(format!("`{field}` is required."))),
    }
}

fn opt_u64_id(params: &Value, key: &str) -> Result<Option<u64>, Error> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => parse_u64_id(v, key).map(Some),
    }
}

fn req_bool(params: &Value, key: &str, action: &str) -> Result<bool, Error> {
    params
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| bad_request(format!("`{key}` (boolean) is required for {action}.")))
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
    let action = opt_str(params, "action").unwrap_or("info");
    let space_arg = opt_str(params, "space");

    match action {
        "info" => with_space(connection, space_arg, cx, |this, _, id, cx| {
            let mut info = this
                .agent_space_info(id)
                .ok_or_else(|| failed("Space not found."))?;
            let (adblock_enabled, adblock_blocked_count) = this.space_adblock_state(id, cx);
            if let Some(obj) = info.as_object_mut() {
                obj.insert("adblock_enabled".into(), json!(adblock_enabled));
                obj.insert("adblock_blocked_count".into(), json!(adblock_blocked_count));
            }
            let name = info["name"].as_str().unwrap_or("");
            let count = info["tab_count"].as_u64().unwrap_or(0);
            let keep_warm = info["keep_warm"].as_bool().unwrap_or(false);
            Ok(json!({
                "space": info,
                "text": format!("Space {id} ({name}): {count} tab(s), warm={keep_warm}, adblock={adblock_enabled} (blocked {adblock_blocked_count})."),
            }))
        }),

        "list_tabs" => with_space(connection, space_arg, cx, |this, _, id, cx| {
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
        }),

        "create" => {
            let name = req_str(params, "name")?.to_string();
            let profile = opt_str(params, "profile").map(str::to_string);
            let theme = opt_str(params, "theme");
            let window = cx.update(normal_window_for_space_create)?;
            with_window(window, cx, |this, _, cx| {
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
        }

        "rename" => {
            let name = req_str(params, "name")?.to_string();
            with_space(connection, space_arg, cx, |this, _, id, cx| {
                this.agent_space_rename(id, name.clone(), cx)
                    .map_err(bad_request)?;
                Ok(json!({
                    "space_id": id,
                    "name": name,
                    "text": format!("Renamed space {id} to {name}."),
                }))
            })
        }

        "delete" => with_space(connection, space_arg, cx, |this, window, id, cx| {
            this.agent_space_delete(id, window, cx).map_err(failed)?;
            Ok(json!({
                "space_id": id,
                "deleted": true,
                "text": format!("Deleted space {id}."),
            }))
        }),

        "set_theme" => {
            let theme = req_str(params, "theme")?;
            with_space(connection, space_arg, cx, |this, _, id, cx| {
                this.agent_space_set_theme(id, theme, cx)
                    .map_err(bad_request)?;
                Ok(json!({
                    "space_id": id,
                    "theme": theme,
                    "text": format!("Set theme of space {id} to {theme}."),
                }))
            })
        }

        "suspend" => with_space(connection, space_arg, cx, |this, _, id, cx| {
            let slept = this.agent_space_suspend(id, cx);
            Ok(json!({
                "space_id": id,
                "suspended": slept,
                "text": format!("Suspended {slept} background tab(s) in space {id}."),
            }))
        }),

        "wake" => with_space(connection, space_arg, cx, |this, window, id, cx| {
            let woken = this.agent_space_wake(id, window, cx);
            Ok(json!({
                "space_id": id,
                "woken": woken,
                "text": format!("Woke {woken} tab(s) in space {id}."),
            }))
        }),

        "set_adblock" => {
            let enabled = req_bool(params, "enabled", "set_adblock")?;
            with_space(connection, space_arg, cx, |this, _, id, cx| {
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
        }

        "set_warm" => {
            let enabled = req_bool(params, "enabled", "set_warm")?;
            with_space(connection, space_arg, cx, |this, _, id, cx| {
                let keep_warm = this.agent_space_set_warm(id, enabled, cx).map_err(failed)?;
                Ok(json!({
                    "space_id": id,
                    "keep_warm": keep_warm,
                    "text": format!("Set keep_warm for space {id} to {keep_warm}."),
                }))
            })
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
    let action = opt_str(params, "action").unwrap_or("status");
    let (window, _) = cx.update(|cx| workspace_window(connection, cx))?;

    let (status, text) = match action {
        "status" => {
            return with_window(window, cx, |this, _, _| {
                let status = this.agent_split_status();
                let layout = status["layout"].as_str().unwrap_or("single");
                let count = status["pane_count"].as_u64().unwrap_or(1);
                Ok(json!({
                    "split": status,
                    "text": format!("Split layout: {layout} ({count} pane(s))."),
                }))
            })
        }
        "join" => {
            let tab_a = parse_tab_id(req_str(params, "tab")?)?;
            let tab_b = parse_tab_id(req_str(params, "other_tab")?)?;
            let side = opt_str(params, "side");
            let status = with_window(window, cx, |this, window, cx| {
                this.agent_split_join(tab_a, tab_b, side, window, cx)
                    .map_err(bad_request)
            })?;
            (
                status,
                format!("Joined t{tab_a} and t{tab_b} in split view."),
            )
        }
        "add" => {
            let tab_id = parse_tab_id(req_str(params, "tab")?)?;
            let status = with_window(window, cx, |this, window, cx| {
                this.agent_split_add(tab_id, window, cx)
                    .map_err(bad_request)
            })?;
            (status, format!("Added t{tab_id} to split view."))
        }
        "remove" => {
            let tab_id = parse_tab_id(req_str(params, "tab")?)?;
            let status = with_window(window, cx, |this, _, cx| {
                this.agent_split_remove(tab_id, cx).map_err(bad_request)
            })?;
            (status, format!("Removed t{tab_id} from split view."))
        }
        "set_layout" => {
            let layout = req_str(params, "layout")?;
            let status = with_window(window, cx, |this, window, cx| {
                this.agent_split_set_layout(layout, window, cx)
                    .map_err(bad_request)
            })?;
            (status, format!("Set split layout to {layout}."))
        }
        "separate" => {
            let tab_id = opt_str(params, "tab").map(parse_tab_id).transpose()?;
            let status = with_window(window, cx, |this, _, cx| {
                this.agent_split_separate(tab_id, cx).map_err(bad_request)
            })?;
            (status, "Separated split view.".to_string())
        }
        other => return Err(bad_request(format!("Unknown `split` action {other:?}."))),
    };
    Ok(json!({ "split": status, "text": text }))
}

// ---------------------------------------------------------------------------
// 3. `pins`
// ---------------------------------------------------------------------------

fn resolve_pins_space(
    this: &BrowserWindow,
    space_arg: Option<&str>,
    agent_space_id: Option<u64>,
) -> Result<u64, Error> {
    match space_arg {
        Some(_) => this
            .agent_resolve_space(space_arg)
            .ok_or_else(|| failed("Space not found.")),
        None => Ok(agent_space_id.unwrap_or_else(|| this.current_space_id())),
    }
}

pub(super) fn pins(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = opt_str(params, "action").unwrap_or("list");
    let space_arg = opt_str(params, "space");
    let (window, agent_space_id) = cx.update(|cx| workspace_window(connection, cx))?;

    match action {
        "list" => with_window(window, cx, |this, _, cx| {
            let space_id = resolve_pins_space(this, space_arg, agent_space_id)?;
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
        }),

        "pin" | "unpin" => {
            let tab_id = parse_tab_id(req_str(params, "tab")?)?;
            let pinned = action == "pin";
            with_window(window, cx, |this, _, cx| {
                let space_id = resolve_pins_space(this, space_arg, agent_space_id)?;
                this.agent_set_pin(space_id, tab_id, pinned, cx)
                    .map_err(failed)?;
                let verb = if pinned { "Pinned" } else { "Unpinned" };
                Ok(json!({
                    "space_id": space_id,
                    "tab": format!("t{tab_id}"),
                    "pinned": pinned,
                    "text": format!("{verb} t{tab_id}."),
                }))
            })
        }

        "favorite" | "unfavorite" => {
            let tab_id = parse_tab_id(req_str(params, "tab")?)?;
            let favorite = action == "favorite";
            with_window(window, cx, |this, _, cx| {
                let space_id = resolve_pins_space(this, space_arg, agent_space_id)?;
                this.agent_set_favorite(space_id, tab_id, favorite, cx)
                    .map_err(failed)?;
                let text = if favorite {
                    format!("Added t{tab_id} to favorites.")
                } else {
                    format!("Removed t{tab_id} from favorites.")
                };
                Ok(json!({
                    "space_id": space_id,
                    "tab": format!("t{tab_id}"),
                    "favorite": favorite,
                    "text": text,
                }))
            })
        }

        "folder_create" => {
            let name = opt_str(params, "name").unwrap_or("New folder").to_string();
            let parent = opt_u64_id(params, "folder_id")?;
            with_window(window, cx, |this, _, cx| {
                let space_id = resolve_pins_space(this, space_arg, agent_space_id)?;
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
        }

        "folder_move" => {
            let tab_id = parse_tab_id(req_str(params, "tab")?)?;
            let folder_id = opt_u64_id(params, "folder_id")?;
            with_window(window, cx, |this, _, cx| {
                let space_id = resolve_pins_space(this, space_arg, agent_space_id)?;
                this.agent_folder_move_tab(space_id, tab_id, folder_id, cx)
                    .map_err(failed)?;
                let text = match folder_id {
                    Some(fid) => format!("Moved t{tab_id} into folder {fid}."),
                    None => format!("Moved t{tab_id} out of folder."),
                };
                Ok(json!({
                    "space_id": space_id,
                    "tab": format!("t{tab_id}"),
                    "folder_id": folder_id,
                    "text": text,
                }))
            })
        }

        "folder_delete" => {
            let fid = parse_u64_id(params.get("folder_id").unwrap_or(&Value::Null), "folder_id")?;
            with_window(window, cx, |this, _, cx| {
                let space_id = resolve_pins_space(this, space_arg, agent_space_id)?;
                this.agent_folder_delete(space_id, fid, cx)
                    .map_err(failed)?;
                Ok(json!({
                    "space_id": space_id,
                    "folder_id": fid,
                    "deleted": true,
                    "text": format!("Deleted folder {fid}."),
                }))
            })
        }

        other => Err(bad_request(format!("Unknown `pins` action {other:?}."))),
    }
}

// ---------------------------------------------------------------------------
// 4. `history`
// ---------------------------------------------------------------------------

fn format_history_entries<'a>(
    raw: impl IntoIterator<Item = &'a HistoryEntry>,
    empty_msg: String,
) -> (Vec<Value>, String) {
    let entries: Vec<Value> = raw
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
        .collect();
    let text = if entries.is_empty() {
        empty_msg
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
    (entries, text)
}

pub(super) fn history(
    connection: u64,
    params: &Value,
    cancel: Option<&Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    ensure_connected(connection, cancel, cx)?;
    let action = opt_str(params, "action").unwrap_or("recent");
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
            let (entries, text) = cx.update(|cx| {
                let raw = History::global(cx).read(cx).recent(&profile, limit);
                format_history_entries(&raw, "No recent history.".to_string())
            });
            Ok(json!({ "entries": entries, "count": entries.len(), "text": text }))
        }

        "search" => {
            let query = req_str(params, "query")?.to_string();
            let (entries, text) = cx.update(|cx| {
                let history = History::global(cx);
                let h = history.read(cx);
                let raw = rank(&query, h.entries(&profile), now_ms(), limit);
                format_history_entries(raw, format!("No history matches {query:?}."))
            });
            Ok(json!({ "query": query, "entries": entries, "count": entries.len(), "text": text }))
        }

        "forget" => {
            let url = req_str(params, "url")?.to_string();
            cx.update(|cx| {
                History::global(cx).update(cx, |h, cx| h.forget(&profile, &url, cx));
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
    let action = opt_str(params, "action").unwrap_or("list");
    let (window, _) = cx.update(|cx| workspace_window(connection, cx))?;

    match action {
        "list" => with_window(window, cx, |this, _, cx| {
            let items = this.agent_extensions_list(cx);
            let text = if items.is_empty() {
                "No extensions installed.".to_string()
            } else {
                items
                    .iter()
                    .map(|e| {
                        let status = if e["enabled"].as_bool().unwrap_or(false) {
                            "enabled"
                        } else {
                            "disabled"
                        };
                        format!(
                            "- [{}] {} v{} ({status})",
                            e["id"].as_str().unwrap_or(""),
                            e["name"].as_str().unwrap_or(""),
                            e["version"].as_str().unwrap_or(""),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(json!({ "extensions": items, "count": items.len(), "text": text }))
        }),

        "info" => {
            let id = req_str(params, "id")?;
            with_window(window, cx, |this, _, cx| {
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
        }

        "set_enabled" => {
            let id = req_str(params, "id")?;
            let enabled = req_bool(params, "enabled", "set_enabled")?;
            with_window(window, cx, |this, _, cx| {
                this.agent_extension_set_enabled(id, enabled, cx)
                    .map_err(failed)?;
                let verb = if enabled { "Enabled" } else { "Disabled" };
                Ok(json!({
                    "id": id,
                    "enabled": enabled,
                    "text": format!("{verb} extension {id}."),
                }))
            })
        }

        "pin" => {
            let id = req_str(params, "id")?;
            let pinned = params
                .get("pinned")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            with_window(window, cx, |this, _, cx| {
                this.agent_extension_pin(id, pinned, cx).map_err(failed)?;
                let verb = if pinned { "Pinned" } else { "Unpinned" };
                Ok(json!({
                    "id": id,
                    "pinned": pinned,
                    "text": format!("{verb} extension {id}."),
                }))
            })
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
    let action = opt_str(params, "action").unwrap_or("list");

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
            let list = Downloads::global(cx).read(cx).list();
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
    let text = match action {
        "pause" | "resume" | "cancel" => {
            let dl_action = match action {
                "pause" => DownloadAction::Pause,
                "resume" => DownloadAction::Resume,
                _ => DownloadAction::Cancel,
            };
            cx.update(|cx| {
                Downloads::global(cx).update(cx, |d, cx| {
                    if d.list().item(key).is_none() {
                        return Err(failed(format!("Download {key} not found.")));
                    }
                    d.control(key, dl_action, cx);
                    Ok(())
                })
            })?;
            format!("Download {key}: {action} requested.")
        }
        "reveal" => {
            cx.update(|cx| {
                let d = Downloads::global(cx).read(cx);
                if d.list().item(key).is_none() {
                    return Err(failed(format!("Download {key} not found.")));
                }
                d.reveal(key, cx);
                Ok(())
            })?;
            format!("Revealed download {key} in Finder.")
        }
        "forget" => {
            cx.update(|cx| {
                Downloads::global(cx).update(cx, |d, cx| {
                    if d.list().item(key).is_none() {
                        return Err(failed(format!("Download {key} not found.")));
                    }
                    d.forget(key, cx);
                    Ok(())
                })
            })?;
            format!("Forgot download {key}.")
        }
        other => {
            return Err(bad_request(format!(
                "Unknown `downloads` action {other:?}."
            )))
        }
    };
    Ok(json!({ "id": key, "action": action, "text": text }))
}
