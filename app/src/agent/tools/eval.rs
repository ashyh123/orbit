use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use gpui::AsyncApp;
use gpui_cef::{devtools::DevToolsFfi, RendererBridge};
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{page::Trouble, Live};

use super::common::{acting_on, attach_to_act, cancelled_error, off_main, page_of, trouble};

pub(super) fn parse_eval_params(params: &Value) -> Result<(String, Duration), Error> {
    let expression = params
        .get("expression")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`expression` is the JavaScript expression to evaluate.",
            )
        })?
        .to_string();
    let timeout_ms = params
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(10_000)
        .clamp(100, 60_000);
    Ok((expression, Duration::from_millis(timeout_ms)))
}

pub(super) async fn eval_js(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let _ = parse_eval_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let params = params.clone();
    off_main(cx, move || {
        run_eval_blocking(&ph.target, ph.ffi, &ph.bridge, &live, &params)
    })
    .await
}

pub(super) fn eval_trouble(err: Trouble, cancel: &AtomicBool) -> Error {
    if cancel.load(Ordering::SeqCst) {
        return cancelled_error();
    }
    if let Trouble::Failed(ref msg) = err {
        if msg.eq_ignore_ascii_case("cancelled.") || msg.eq_ignore_ascii_case("cancelled") {
            return cancelled_error();
        }
    }
    trouble(err)
}

pub(in crate::agent) fn run_eval_blocking(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    bridge: &RendererBridge,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    let (expression, timeout) = parse_eval_params(params)?;
    let page = attach_to_act(target, ffi, live)?;
    let outcome = match live.cancel_flag() {
        Some(flag) => page
            .eval_cancellable(&expression, timeout, &flag)
            .map_err(|err| eval_trouble(err, &flag)),
        None => {
            let never = AtomicBool::new(false);
            page.eval_cancellable(&expression, timeout, &never)
                .map_err(|err| eval_trouble(err, &never))
        }
    };
    bridge.bump_dirty();
    let val = outcome?;
    let text = match &val {
        Value::Null => "null".to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    Ok(json!({ "text": text, "value": val }))
}

pub(super) async fn cdp_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let method = params
        .get("method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`method` must be a non-empty CDP method name such as \"Page.getLayoutMetrics\".",
            )
        })?
        .to_string();
    let cdp_params = match params.get("params") {
        None | Some(Value::Null) => json!({}),
        Some(obj @ Value::Object(_)) => obj.clone(),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`params` must be a JSON object.",
            ));
        }
    };
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let bridge = Arc::clone(&ph.bridge);
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let outcome = off_main(cx, move || {
        attach_to_act(&ph.target, ph.ffi, &live)?
            .cdp_raw(&method, cdp_params, Duration::from_secs(30))
            .map_err(trouble)
    })
    .await;
    bridge.bump_dirty();
    let res = outcome?;
    let text = serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string());
    Ok(json!({ "text": text, "result": res }))
}
