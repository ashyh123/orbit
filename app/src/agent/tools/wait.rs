use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use gpui::AsyncApp;
use gpui_cef::{devtools::DevToolsFfi, RendererBridge};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{
    page::{SelectorState, Wait, WatchCondition},
    Live,
};

use super::common::{acting_on, attach_to_act, off_main, page_of};
use super::tabs::wait_error;

#[derive(Debug)]
pub(super) struct WaitParams {
    pub(super) what: Wait,
    pub(super) value: String,
    pub(super) arg: Value,
    pub(super) conditions: Option<Vec<WatchCondition>>,
    pub(super) timeout: Duration,
}

fn parse_watch_conditions(params: &Value) -> Result<Vec<WatchCondition>, Error> {
    let arr = params
        .get("conditions")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`conditions` must be a non-empty array when `for` is \"watch\".",
            )
        })?;
    let mut conditions = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let kind = item
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| matches!(*s, "selector" | "text" | "url" | "attribute" | "network"))
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "Condition {} `kind` must be selector, text, url, attribute, or network.",
                        idx + 1
                    ),
                )
            })?
            .to_string();
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    format!("Condition {} is missing a non-empty `value`.", idx + 1),
                )
            })?
            .to_string();
        let state = match item.get("state") {
            None | Some(Value::Null) => None,
            Some(Value::String(s))
                if matches!(s.as_str(), "attached" | "visible" | "hidden" | "detached") =>
            {
                Some(s.clone())
            }
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "Condition {} `state` must be attached, visible, hidden, or detached.",
                        idx + 1
                    ),
                ));
            }
        };
        let attribute = match item.get("attribute") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!(
                        "Condition {} `attribute` must be a non-empty string.",
                        idx + 1
                    ),
                ));
            }
        };
        if kind == "attribute" && attribute.is_none() {
            return Err(Error::new(
                code::BAD_REQUEST,
                format!(
                    "Condition {} with kind \"attribute\" requires `attribute`.",
                    idx + 1
                ),
            ));
        }
        let expected = match item.get("expected") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    format!("Condition {} `expected` must be a string.", idx + 1),
                ));
            }
        };
        conditions.push(WatchCondition {
            kind,
            value,
            state,
            attribute,
            expected,
        });
    }
    Ok(conditions)
}

pub(super) fn parse_wait_params(params: &Value) -> Result<WaitParams, Error> {
    let state = match params.get("state") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(match s.as_str() {
            "attached" => SelectorState::Attached,
            "visible" => SelectorState::Visible,
            "hidden" => SelectorState::Hidden,
            "detached" => SelectorState::Detached,
            _ => {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    "`state` must be attached, visible, hidden, or detached.",
                ));
            }
        }),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`state` must be attached, visible, hidden, or detached.",
            ));
        }
    };
    let timeout = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000);
    let timeout = Duration::from_millis(timeout.min(60_000));
    if params.get("for").and_then(Value::as_str) == Some("watch") {
        let conditions = parse_watch_conditions(params)?;
        return Ok(WaitParams {
            what: Wait::Load,
            value: String::new(),
            arg: Value::Null,
            conditions: Some(conditions),
            timeout,
        });
    }
    let what = match params.get("for").and_then(Value::as_str) {
        Some("load") => Wait::Load,
        Some("text") => Wait::Text,
        Some("url") => Wait::Url,
        Some("selector") => match state {
            Some(st) => Wait::SelectorState(st),
            None => Wait::Selector,
        },
        Some("networkidle") => Wait::NetworkIdle,
        Some("function") => Wait::Function,
        _ => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`for` is load, text, url, selector, networkidle, function, or watch.",
            ));
        }
    };
    let value = params
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if value.is_empty() && !matches!(what, Wait::Load | Wait::NetworkIdle) {
        return Err(Error::new(
            code::BAD_REQUEST,
            "`value` is the text, url fragment, CSS selector or JS predicate function to wait for.",
        ));
    }
    let arg = params.get("arg").cloned().unwrap_or(Value::Null);
    Ok(WaitParams {
        what,
        value,
        arg,
        conditions: None,
        timeout,
    })
}

pub(super) async fn wait(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let _ = parse_wait_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let params = params.clone();
    off_main(cx, move || {
        run_wait_blocking(&ph.target, ph.ffi, &ph.bridge, &live, &params)
    })
    .await
}

pub(in crate::agent) fn run_wait_blocking(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: &RendererBridge,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    let WaitParams {
        what,
        value,
        arg,
        conditions,
        timeout,
    } = parse_wait_params(params)?;
    let cancel_flag = live.cancel_flag();
    let page = attach_to_act(target, ffi, live)?;
    if let Some(conditions) = conditions {
        let hit = page
            .wait_watch(&conditions, timeout, cancel_flag.as_ref(), Some(bridge))
            .map_err(wait_error)?;
        return match hit {
            Some(h) => Ok(json!({
                "text": format!("Matched condition {} ({}: {}).", h.matched_index, h.kind, h.value),
                "happened": true,
                "matched_index": h.matched_index,
                "kind": h.kind,
                "value": h.value,
                "detail": h.detail,
            })),
            None => Ok(json!({
                "text": "It did not happen in time.",
                "happened": false,
            })),
        };
    }
    if what == Wait::Function {
        let (came, result_val) = page
            .wait_for_function(&value, &arg, timeout, cancel_flag.as_ref())
            .map_err(wait_error)?;
        let text = if came {
            format!("It happened. Value: {result_val}")
        } else {
            "It did not happen in time.".to_string()
        };
        return Ok(json!({ "text": text, "happened": came, "value": result_val }));
    }
    let came = page
        .wait_cancellable_with_bridge(what, &value, timeout, cancel_flag.as_ref(), Some(bridge))
        .map_err(wait_error)?;
    let text = match came {
        true => "It happened.",
        false => "It did not happen in time.",
    };
    Ok(json!({ "text": text, "happened": came }))
}
