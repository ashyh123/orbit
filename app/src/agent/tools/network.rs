use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
};

use crate::agent::sanitizer::sanitize_json_strings;
use gpui::AsyncApp;
use gpui_cef::devtools::DevToolsFfi;
use orbit_agent::protocol::{code, Error};
use serde_json::{json, Value};

use crate::agent::{
    page::{FetchRequest, MockRule},
    Live,
};

use super::common::{
    acting_on, attach_to_act, failed, off_main, page_of, trouble, validate_write_path,
};
use super::guardrails::{absolute_fetch_address, guardrails_of};

#[derive(Debug)]
pub(super) enum FetchParams {
    Single {
        url: String,
        method: String,
        headers: Value,
        body: Option<String>,
        save_as: Option<String>,
    },
    Batch {
        requests: Vec<FetchRequest>,
        concurrency: usize,
    },
}

pub(super) fn parse_fetch_params(params: &Value) -> Result<FetchParams, Error> {
    if let Some(raw_requests) = params.get("requests").filter(|v| !v.is_null()) {
        let arr = raw_requests
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "`requests` must be a non-empty array of request objects.",
                )
            })?;
        let mut requests = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} is missing a non-empty `url`.", idx + 1),
                    )
                })?
                .to_string();
            let method = match item.get("method") {
                None | Some(Value::Null) => "GET".to_string(),
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} `method` must be a non-empty string.", idx + 1),
                    ));
                }
            };
            let headers = match item.get("headers") {
                None | Some(Value::Null) => json!({}),
                Some(v) if v.is_object() => v.clone(),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} `headers` must be an object.", idx + 1),
                    ));
                }
            };
            let body = match item.get("body") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        format!("Request {} `body` must be a string.", idx + 1),
                    ));
                }
            };
            requests.push(FetchRequest {
                url,
                method,
                headers,
                body,
            });
        }
        let concurrency = params
            .get("concurrency")
            .and_then(Value::as_u64)
            .unwrap_or(6)
            .clamp(1, 16) as usize;
        return Ok(FetchParams::Batch {
            requests,
            concurrency,
        });
    }

    let url = params
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(code::BAD_REQUEST, "`url` is the URL to fetch."))?
        .to_string();
    let method = params
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_string();
    let headers = params.get("headers").cloned().unwrap_or_else(|| json!({}));
    let body = params
        .get("body")
        .and_then(Value::as_str)
        .map(str::to_string);
    let save_as = match params.get("save_as") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(validate_write_path(s)?.to_string_lossy().into_owned()),
        Some(_) => {
            return Err(Error::new(
                code::BAD_REQUEST,
                "`save_as` must be a file path string.",
            ));
        }
    };
    Ok(FetchParams::Single {
        url,
        method,
        headers,
        body,
        save_as,
    })
}

pub(super) async fn fetch_url(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    match parse_fetch_params(params)? {
        FetchParams::Single {
            url,
            method,
            headers,
            body,
            save_as,
        } => {
            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
            let mut result = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .fetch(&url, &method, &headers, body.as_deref(), save_as.as_deref())
                    .map_err(trouble)
            })
            .await?;

            let status = result["status"].as_u64().unwrap_or(0);
            let res_url = result["url"].as_str().unwrap_or_default();
            let text = if let Some(path) = result["path"].as_str() {
                let bytes = result["bytes"].as_u64().unwrap_or(0);
                format!("HTTP {status} {res_url} — saved {bytes} bytes to {path}.")
            } else {
                let body_str = result["body"].as_str().unwrap_or_default();
                let preview: String = body_str.chars().take(60_000).collect();
                format!("HTTP {status} {res_url}\n\n{preview}")
            };
            if let Some(obj) = result.as_object_mut() {
                obj.insert("text".to_string(), Value::String(text));
            }
            Ok(result)
        }
        FetchParams::Batch {
            requests,
            concurrency,
        } => {
            let guardrails = cx.update(|cx| guardrails_of(connection, cx));
            if !guardrails.is_unrestricted() {
                for req in &requests {
                    if let Some(addr) = absolute_fetch_address(&req.url) {
                        guardrails.check_address(&addr, "`fetch`")?;
                    }
                }
            }
            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
            let results = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .fetch_all(&requests, concurrency)
                    .map_err(trouble)
            })
            .await?;
            let count = results.len();
            let ok_count = results
                .iter()
                .filter(|r| r["ok"].as_bool().unwrap_or(false))
                .count();
            let text = format!("Fetched {count} requests ({ok_count} ok).");
            Ok(json!({
                "text": text,
                "results": results,
                "count": count,
            }))
        }
    }
}

pub(super) fn parse_log_params(params: &Value) -> (bool, usize) {
    let clear = params
        .get("clear")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    (clear, limit)
}

pub(super) async fn console_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let (clear, limit) = parse_log_params(params);
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let _live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    let raw = cx.update(|cx| ph.webview.read(cx).console_logs(clear, limit));
    let entries: Vec<Value> = raw
        .into_iter()
        .map(|e| {
            json!({
                "type": e.level,
                "text": e.text,
                "source": e.source,
                "line": e.line,
                "timestamp": e.timestamp,
            })
        })
        .collect();
    let text = if entries.is_empty() {
        "No console messages.".to_string()
    } else {
        entries
            .iter()
            .map(|e| {
                let kind = e["type"].as_str().unwrap_or("log");
                let msg = e["text"].as_str().unwrap_or_default();
                format!("[{kind}] {msg}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut val = json!({ "text": text, "entries": entries });
    let nonce = cx.update(|cx| crate::agent::connection_nonce(connection, cx));
    let mode = crate::settings::current().agent_security_mode;
    if mode != crate::settings::AgentSecurityMode::Unrestricted {
        sanitize_json_strings(&mut val, mode, &nonce);
    }
    Ok(val)
}

#[derive(Debug, PartialEq)]
pub(super) enum NetworkAction {
    List {
        clear: bool,
        limit: usize,
    },
    Body {
        request_id: String,
    },
    Apis {
        filter: Option<String>,
        limit: usize,
    },
    Har {
        save_as: Option<PathBuf>,
    },
    Block {
        urls: Vec<String>,
    },
    Mock {
        rules: Vec<MockRule>,
    },
    ClearRules,
}

pub(super) fn parse_network_params(params: &Value) -> Result<NetworkAction, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");
    match action {
        "list" => {
            let (clear, limit) = parse_log_params(params);
            Ok(NetworkAction::List { clear, limit })
        }
        "body" => {
            let request_id = params
                .get("request_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`request_id` is required when `action` is \"body\".",
                    )
                })?
                .to_string();
            Ok(NetworkAction::Body { request_id })
        }
        "apis" => {
            let filter = params
                .get("filter")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 200) as usize;
            Ok(NetworkAction::Apis { filter, limit })
        }
        "har" => {
            let save_as = match params.get("save_as") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.trim().is_empty() => None,
                Some(Value::String(s)) => Some(validate_write_path(s)?),
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        "`save_as` must be a file path string.",
                    ));
                }
            };
            Ok(NetworkAction::Har { save_as })
        }
        "block" => {
            let arr = params
                .get("urls")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`urls` array is required when `action` is \"block\".",
                    )
                })?;
            let mut urls = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Error::new(
                            code::BAD_REQUEST,
                            "`urls` entries must be non-empty URL pattern strings.",
                        )
                    })?;
                urls.push(s.to_string());
            }
            Ok(NetworkAction::Block { urls })
        }
        "mock" => {
            let arr = params
                .get("rules")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`rules` array is required when `action` is \"mock\".",
                    )
                })?;
            let mut rules = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let url_pattern = item
                    .get("url_pattern")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Error::new(
                            code::BAD_REQUEST,
                            format!("Rule {} is missing a non-empty `url_pattern`.", idx + 1),
                        )
                    })?
                    .to_string();
                let status_u64 = item
                    .get("status")
                    .and_then(Value::as_u64)
                    .filter(|&s| (100..=599).contains(&s))
                    .ok_or_else(|| {
                        Error::new(
                            code::BAD_REQUEST,
                            format!(
                                "Rule {} `status` must be an HTTP status (100-599).",
                                idx + 1
                            ),
                        )
                    })?;
                let mut headers = Vec::new();
                if let Some(hdrs) = item.get("headers") {
                    if !hdrs.is_null() {
                        let map = hdrs.as_object().ok_or_else(|| {
                            Error::new(
                                code::BAD_REQUEST,
                                format!("Rule {} `headers` must be an object.", idx + 1),
                            )
                        })?;
                        for (k, v) in map {
                            let val = v
                                .as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| v.to_string());
                            headers.push((k.clone(), val));
                        }
                    }
                }
                let body = item
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                rules.push(MockRule {
                    url_pattern,
                    status: status_u64 as u16,
                    headers,
                    body,
                });
            }
            Ok(NetworkAction::Mock { rules })
        }
        "clear_rules" => Ok(NetworkAction::ClearRules),
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `action`. Use \"list\", \"body\", \"apis\", \"har\", \
                 \"block\", \"mock\", or \"clear_rules\"."
            ),
        )),
    }
}

pub(super) fn format_api_endpoints_reply(apis: Vec<Value>) -> Value {
    let text = if apis.is_empty() {
        "No API endpoints observed.".to_string()
    } else {
        apis.iter()
            .map(|a| {
                let method = a["method"].as_str().unwrap_or("GET");
                let origin = a["origin"].as_str().unwrap_or_default();
                let template = a["template"].as_str().unwrap_or_default();
                let url = if !origin.is_empty() || !template.is_empty() {
                    format!("{origin}{template}")
                } else {
                    a["sample_url"].as_str().unwrap_or_default().to_string()
                };
                let count = a["count"].as_u64().unwrap_or(1);
                let mut extras = Vec::new();
                if let Some(op) = a["graphql_op"].as_str().filter(|s| !s.is_empty()) {
                    extras.push(format!("op={op}"));
                }
                if let Some(params) = a["pagination_params"].as_array().filter(|p| !p.is_empty()) {
                    let list: Vec<&str> = params.iter().filter_map(Value::as_str).collect();
                    if !list.is_empty() {
                        extras.push(format!("pagination=[{}]", list.join(",")));
                    }
                }
                if let Some(hdrs) = a["auth_headers"].as_array().filter(|h| !h.is_empty()) {
                    let list: Vec<&str> = hdrs.iter().filter_map(Value::as_str).collect();
                    if !list.is_empty() {
                        extras.push(format!("auth=[{}]", list.join(",")));
                    }
                }
                if extras.is_empty() {
                    format!("{method} {url} ({count}x)")
                } else {
                    format!("{method} {url} ({count}x; {})", extras.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    json!({ "text": text, "apis": apis })
}

pub(in crate::agent) fn run_network_list_or_body_blocking(
    target: &str,
    ffi: Option<Arc<DevToolsFfi>>,
    live: &Live,
    params: &Value,
) -> Result<Value, Error> {
    match parse_network_params(params)? {
        NetworkAction::List { clear, limit } => {
            let entries = attach_to_act(target, ffi, live)?.network_logs(clear, limit);
            let text = if entries.is_empty() {
                "No network requests.".to_string()
            } else {
                entries
                    .iter()
                    .map(|e| {
                        let method = e["method"].as_str().unwrap_or("GET");
                        let url = e["url"].as_str().unwrap_or_default();
                        let id_prefix = e["request_id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|id| format!("id={id} "))
                            .unwrap_or_default();
                        if let Some(status) = e["status"].as_u64() {
                            format!("{id_prefix}{method} {status} {url}")
                        } else if let Some(err) = e["error"].as_str() {
                            format!("{id_prefix}{method} ERR({err}) {url}")
                        } else {
                            format!("{id_prefix}{method} - {url}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(json!({ "text": text, "entries": entries, "requests": entries }))
        }
        NetworkAction::Body { request_id } => {
            let res = attach_to_act(target, ffi, live)?
                .network_response_body(&request_id)
                .map_err(trouble)?;
            let body_str = res["body"].as_str().unwrap_or_default();
            let preview: String = body_str.chars().take(60_000).collect();
            Ok(json!({
                "text": preview,
                "request_id": res["request_id"],
                "body": res["body"],
                "base64_encoded": res["base64_encoded"],
            }))
        }
        NetworkAction::Apis { filter, limit } => {
            let apis = attach_to_act(target, ffi, live)?.api_endpoints(filter.as_deref(), limit);
            Ok(format_api_endpoints_reply(apis))
        }
        _ => Err(failed("Unsupported fast-path network action.".to_string())),
    }
}

pub(super) async fn network_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let action = parse_network_params(params)?;
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    match action {
        NetworkAction::List { .. } | NetworkAction::Body { .. } | NetworkAction::Apis { .. } => {
            let params = params.clone();
            let mut val = off_main(cx, move || {
                run_network_list_or_body_blocking(&ph.target, ph.ffi, &live, &params)
            })
            .await?;
            let nonce = cx.update(|cx| crate::agent::connection_nonce(connection, cx));
            let mode = crate::settings::current().agent_security_mode;
            if mode != crate::settings::AgentSecurityMode::Unrestricted {
                sanitize_json_strings(&mut val, mode, &nonce);
            }
            Ok(val)
        }
        NetworkAction::Har { save_as } => {
            let har = off_main(cx, move || {
                Ok(attach_to_act(&ph.target, ph.ffi, &live)?.export_har())
            })
            .await?;
            if let Some(dest) = save_as {
                let bytes = off_main(cx, move || write_har_file(dest, &har)).await?;
                Ok(json!({
                    "text": format!("Saved HAR to {} ({} bytes).", bytes.0.display(), bytes.1),
                    "path": bytes.0.to_string_lossy(),
                    "bytes": bytes.1,
                }))
            } else {
                let text = serde_json::to_string(&har).unwrap_or_else(|_| har.to_string());
                let mut val = json!({ "text": text, "har": har });
                let nonce = cx.update(|cx| crate::agent::connection_nonce(connection, cx));
                let mode = crate::settings::current().agent_security_mode;
                if mode != crate::settings::AgentSecurityMode::Unrestricted {
                    sanitize_json_strings(&mut val, mode, &nonce);
                }
                Ok(val)
            }
        }
        NetworkAction::Block { urls } => {
            let urls_bg = urls.clone();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .set_blocked_urls(&urls_bg)
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({
                "text": format!("Blocking {} URL pattern(s).", urls.len()),
                "urls": urls,
            }))
        }
        NetworkAction::Mock { rules } => {
            let count = rules.len();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .set_mock_rules(rules)
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({
                "text": format!("Installed {} mock rule(s).", count),
                "count": count,
            }))
        }
        NetworkAction::ClearRules => {
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .clear_network_rules()
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": "Cleared all network block and mock rules." }))
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum CookiesAction {
    Get {
        urls: Option<Vec<String>>,
    },
    Set {
        cookies: Vec<Value>,
    },
    Delete {
        name: String,
        url: Option<String>,
        domain: Option<String>,
        path: Option<String>,
    },
    Clear,
    Domains {
        profile: Option<String>,
        domain: Option<String>,
        limit: Option<usize>,
    },
    ExportState,
    ImportState {
        state: Value,
    },
}

pub(super) fn parse_cookies_params(params: &Value) -> Result<CookiesAction, Error> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Error::new(
                code::BAD_REQUEST,
                "`action` must be get, set, delete, clear, domains, export_state, or import_state.",
            )
        })?;
    match action {
        "get" => {
            let urls = match params.get("urls") {
                None | Some(Value::Null) => None,
                Some(Value::Array(arr)) => {
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                Error::new(
                                    code::BAD_REQUEST,
                                    "`urls` entries must be non-empty strings.",
                                )
                            })?;
                        out.push(s.to_string());
                    }
                    Some(out)
                }
                Some(_) => {
                    return Err(Error::new(
                        code::BAD_REQUEST,
                        "`urls` must be an array of URL strings.",
                    ));
                }
            };
            Ok(CookiesAction::Get { urls })
        }
        "set" => {
            let arr = params
                .get("cookies")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`cookies` array is required when `action` is \"set\".",
                    )
                })?;
            if arr.iter().any(|item| !item.is_object()) {
                return Err(Error::new(
                    code::BAD_REQUEST,
                    "Every entry in `cookies` must be a JSON object.",
                ));
            }
            Ok(CookiesAction::Set {
                cookies: arr.clone(),
            })
        }
        "delete" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`name` is required when `action` is \"delete\".",
                    )
                })?
                .to_string();
            let opt_str = |key: &str| {
                params
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            Ok(CookiesAction::Delete {
                name,
                url: opt_str("url"),
                domain: opt_str("domain"),
                path: opt_str("path"),
            })
        }
        "clear" => Ok(CookiesAction::Clear),
        "domains" => {
            let opt_str = |key: &str| {
                params
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX));
            Ok(CookiesAction::Domains {
                profile: opt_str("profile"),
                domain: opt_str("domain"),
                limit,
            })
        }
        "export_state" => Ok(CookiesAction::ExportState),
        "import_state" => {
            let state = params
                .get("state")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`state` object is required when `action` is \"import_state\".",
                    )
                })?;
            Ok(CookiesAction::ImportState { state })
        }
        other => Err(Error::new(
            code::BAD_REQUEST,
            format!(
                "{other:?} is not valid for `action`. Use get, set, delete, clear, domains, \
                 export_state, or import_state."
            ),
        )),
    }
}

pub(super) async fn cookies_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let action = parse_cookies_params(params)?;
    if let CookiesAction::Domains {
        profile,
        domain,
        limit,
    } = action
    {
        let isolation = cx
            .update(|cx| super::workspace::workspace_of(connection, cx))
            .and_then(|(window, space_id)| {
                window
                    .update(cx, |this, _, _| this.agent_space_isolation_info(space_id))
                    .ok()
            });
        if profile.is_none()
            && isolation
                .as_ref()
                .is_some_and(|i| i.is_private || i.is_ephemeral || i.is_agent_window)
        {
            return Ok(json!({
                "domains": [],
                "isolated": true,
                "text": serde_json::to_string_pretty(&json!({
                    "domains": [],
                    "isolated": true,
                }))
                .unwrap_or_else(|_| r#"{"domains":[],"isolated":true}"#.to_string()),
            }));
        }
        let profile_dir = if let Some(ref prof_name) = profile {
            let root = crate::prefs::profile_dir()
                .ok_or_else(|| failed("Could not locate browser profile directory."))?;
            if prof_name.eq_ignore_ascii_case("Main") || prof_name.eq_ignore_ascii_case("Default") {
                root.join("Default")
            } else {
                root.join(orbit_core::profiles::folder_name(prof_name))
            }
        } else if let Some(dir) = isolation.and_then(|i| i.profile_dir) {
            dir
        } else {
            crate::prefs::profile_dir()
                .ok_or_else(|| failed("Could not locate browser profile directory."))?
                .join("Default")
        };
        let flush_target = profile.as_deref().and_then(|name| {
            if name.eq_ignore_ascii_case("Main") || name.eq_ignore_ascii_case("Default") {
                None
            } else {
                Some(profile_dir.clone())
            }
        });
        let flushed = cx.update(|cx| {
            cx.try_global::<crate::Engine>()
                .and_then(|engine| engine.0.flush_cookies(flush_target.as_deref()))
        });
        if let Some(done) = flushed {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while !done.load(std::sync::atomic::Ordering::Acquire)
                && std::time::Instant::now() < deadline
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(20))
                    .await;
            }
        }
        let domains = off_main(cx, move || {
            orbit_import::cookies::read_chromium_cookie_domains(
                &profile_dir,
                domain.as_deref(),
                limit.unwrap_or(200),
            )
            .map_err(failed)
        })
        .await?;
        let payload = json!({
            "domains": domains,
            "isolated": false,
        });
        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
        return Ok(json!({
            "domains": payload["domains"],
            "isolated": false,
            "text": text,
        }));
    }
    let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
    let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
    match action {
        CookiesAction::Get { urls } => {
            let cookies = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .get_cookies(urls.as_deref())
                    .map_err(trouble)
            })
            .await?;
            let payload = json!({ "cookies": cookies });
            let text =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            Ok(json!({ "text": text, "cookies": cookies }))
        }
        CookiesAction::Set { cookies } => {
            let count = cookies.len();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .set_cookies(&cookies)
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": format!("Set {count} cookie(s)."), "count": count }))
        }
        CookiesAction::Delete {
            name,
            url,
            domain,
            path,
        } => {
            let name_label = name.clone();
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .delete_cookies(&name, url.as_deref(), domain.as_deref(), path.as_deref())
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": format!("Deleted cookie {name_label:?}.") }))
        }
        CookiesAction::Clear => {
            off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .clear_cookies()
                    .map_err(trouble)
            })
            .await?;
            Ok(json!({ "text": "Cleared all cookies." }))
        }
        CookiesAction::ExportState => {
            let state = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .export_storage_state()
                    .map_err(trouble)
            })
            .await?;
            let text = serde_json::to_string_pretty(&state).unwrap_or_else(|_| state.to_string());
            Ok(json!({ "text": text, "state": state }))
        }
        CookiesAction::ImportState { state } => {
            let summary = off_main(cx, move || {
                attach_to_act(&ph.target, ph.ffi, &live)?
                    .import_storage_state(&state)
                    .map_err(trouble)
            })
            .await?;
            let cookies_set = summary["cookies_set"].as_u64().unwrap_or(0);
            let ls_set = summary["local_storage_set"].as_u64().unwrap_or(0);
            Ok(json!({
                "text": format!("Imported {cookies_set} cookie(s) and {ls_set} localStorage item(s)."),
                "cookies_set": cookies_set,
                "local_storage_set": ls_set,
            }))
        }
        CookiesAction::Domains { .. } => unreachable!("handled before page_of"),
    }
}

fn write_har_file(dest: PathBuf, har: &Value) -> Result<(PathBuf, usize), Error> {
    let serialized = serde_json::to_string_pretty(har)
        .map_err(|e| failed(format!("Could not serialize HAR: {e}")))?;
    let len = serialized.len();
    std::fs::write(&dest, serialized)
        .map_err(|e| failed(format!("Could not write HAR to {}: {e}", dest.display())))?;
    Ok((dest, len))
}
