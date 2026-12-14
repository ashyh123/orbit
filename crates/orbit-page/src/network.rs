//! Network fetch, log/API index access, HAR export, URL blocking, and mocks.

use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::{json, Value};

use crate::{FetchRequest, MockRule, Page, Trouble};

/// Matches a request `url` against a [`MockRule`] `pattern` using `*` wildcard
/// globbing when `pattern` contains `*`, or substring matching otherwise.
pub fn mock_rule_matches(pattern: &str, url: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') {
        return url.contains(pattern);
    }
    let p: Vec<char> = pattern.chars().collect();
    let u: Vec<char> = url.chars().collect();
    let (mut pi, mut ui) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None::<usize>, 0usize);
    while ui < u.len() {
        if pi < p.len() && p[pi] == u[ui] {
            pi += 1;
            ui += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ui;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ui = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn headers_value_to_har(headers: &Value) -> Vec<Value> {
    let Some(map) = headers.as_object() else {
        return Vec::new();
    };
    let mut pairs: Vec<(&String, &Value)> = map.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs
        .into_iter()
        .map(|(k, v)| {
            let val = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            json!({ "name": k, "value": val })
        })
        .collect()
}

fn format_iso8601_utc(epoch_secs: f64) -> String {
    if !epoch_secs.is_finite() || epoch_secs <= 0.0 {
        return "1970-01-01T00:00:00.000Z".to_string();
    }
    let total_ms = (epoch_secs * 1000.0).round() as i64;
    let secs = total_ms.div_euclid(1000);
    let millis = total_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    let (year, m, d) = orbit_agent_core::audit::civil_from_days(days);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Builds a standard HAR 1.2 JSON object from captured `TabState::network_logs`.
pub fn build_har_from_logs(logs: &[Value]) -> Value {
    let entries: Vec<Value> = logs
        .iter()
        .map(|entry| {
            let method = entry["method"].as_str().unwrap_or("GET");
            let url = entry["url"].as_str().unwrap_or_default();
            let status = entry["status"].as_i64().unwrap_or(0);
            let mime = entry["mime"].as_str().unwrap_or_default();
            let timestamp = entry["timestamp"].as_f64().unwrap_or(0.0);
            let req_headers = headers_value_to_har(&entry["request_headers"]);
            let resp_headers = headers_value_to_har(&entry["response_headers"]);
            let post_data = entry["post_data"].as_str();
            let body_size = post_data.map_or(0, str::len) as i64;

            let mut request = json!({
                "method": method,
                "url": url,
                "httpVersion": "HTTP/1.1",
                "headers": req_headers,
                "queryString": [],
                "headersSize": -1,
                "bodySize": body_size,
            });
            if let Some(text) = post_data {
                request["postData"] = json!({
                    "mimeType": "",
                    "text": text,
                });
            }

            let mut har_entry = json!({
                "startedDateTime": format_iso8601_utc(timestamp),
                "time": 0,
                "request": request,
                "response": {
                    "status": status,
                    "statusText": "",
                    "httpVersion": "HTTP/1.1",
                    "headers": resp_headers,
                    "content": {
                        "size": 0,
                        "mimeType": mime,
                    },
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": -1,
                },
                "cache": {},
                "timings": { "send": 0, "wait": 0, "receive": 0 },
            });
            if let Some(rt) = entry["resource_type"].as_str() {
                har_entry["_resourceType"] = json!(rt);
            }
            har_entry
        })
        .collect();

    json!({
        "log": {
            "version": "1.2",
            "creator": {
                "name": "Orbit",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "entries": entries,
        }
    })
}

impl Page {
    /// Performs an in-page `window.fetch` with `credentials: 'include'`.
    /// When `save_as` is provided, decodes the response body directly to disk.
    pub fn fetch(
        &self,
        url: &str,
        method: &str,
        headers: &Value,
        body: Option<&str>,
        save_as: Option<&str>,
    ) -> Result<Value, Trouble> {
        let url_js = Value::from(url).to_string();
        let method_js = Value::from(method).to_string();
        let headers_js = if headers.is_object() {
            headers.to_string()
        } else {
            "{}".to_string()
        };
        let body_js = match body {
            Some(b) => Value::from(b).to_string(),
            None => "undefined".to_string(),
        };
        let as_binary = save_as.is_some();

        let expression = format!(
            "(async () => {{
                const opts = {{
                    method: {method_js},
                    headers: {headers_js},
                    credentials: 'include'
                }};
                const reqBody = {body_js};
                if (reqBody !== undefined && opts.method.toUpperCase() !== 'GET' && opts.method.toUpperCase() !== 'HEAD') {{
                    opts.body = reqBody;
                }}
                const resp = await window.fetch({url_js}, opts);
                const content_type = resp.headers.get('content-type') || '';
                if ({as_binary}) {{
                    const buf = new Uint8Array(await resp.arrayBuffer());
                    let bin = '';
                    const chunk = 8192;
                    for (let i = 0; i < buf.length; i += chunk) {{
                        bin += String.fromCharCode.apply(null, buf.subarray(i, i + chunk));
                    }}
                    return {{
                        status: resp.status,
                        ok: resp.ok,
                        url: resp.url,
                        content_type,
                        b64: btoa(bin)
                    }};
                }}
                const text = await resp.text();
                return {{
                    status: resp.status,
                    ok: resp.ok,
                    url: resp.url,
                    content_type,
                    body: text
                }};
            }})()"
        );

        let result = self.eval(&expression, Duration::from_secs(30))?;

        if let Some(path) = save_as {
            let b64 = result["b64"].as_str().unwrap_or_default();
            let raw = BASE64
                .decode(b64)
                .map_err(|e| Trouble::Failed(format!("could not decode fetched body: {e}")))?;
            std::fs::write(path, &raw)
                .map_err(|e| Trouble::Failed(format!("could not write {path}: {e}")))?;
            Ok(json!({
                "status": result["status"],
                "ok": result["ok"],
                "url": result["url"],
                "content_type": result["content_type"],
                "path": path,
                "bytes": raw.len(),
            }))
        } else {
            Ok(result)
        }
    }

    /// Executes a batch of in-page `window.fetch` requests using a bounded
    /// `Promise.all` worker pool (`concurrency` clamped to `1..=16`).
    pub fn fetch_all(
        &self,
        requests: &[FetchRequest],
        concurrency: usize,
    ) -> Result<Vec<Value>, Trouble> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let limit = concurrency.clamp(1, 16);
        let reqs_json: Vec<Value> = requests
            .iter()
            .map(|r| {
                let headers = if r.headers.is_object() {
                    r.headers.clone()
                } else {
                    json!({})
                };
                json!({
                    "url": r.url,
                    "method": r.method,
                    "headers": headers,
                    "body": r.body,
                })
            })
            .collect();
        let reqs_literal = Value::Array(reqs_json).to_string();
        let expression = format!(
            "(async () => {{
                const reqs = {reqs_literal};
                const limit = {limit};
                const results = new Array(reqs.length);
                let next = 0;
                async function worker() {{
                    while (next < reqs.length) {{
                        const idx = next++;
                        const r = reqs[idx];
                        try {{
                            const opts = {{
                                method: r.method || 'GET',
                                headers: (r.headers && typeof r.headers === 'object') ? r.headers : {{}},
                                credentials: 'include'
                            }};
                            const m = String(opts.method).toUpperCase();
                            if (r.body !== null && r.body !== undefined && m !== 'GET' && m !== 'HEAD') {{
                                opts.body = r.body;
                            }}
                            const resp = await window.fetch(r.url, opts);
                            const content_type = resp.headers.get('content-type') || '';
                            const body = await resp.text();
                            results[idx] = {{
                                index: idx,
                                status: resp.status,
                                ok: resp.ok,
                                url: resp.url,
                                content_type,
                                body
                            }};
                        }} catch (err) {{
                            results[idx] = {{
                                index: idx,
                                status: 0,
                                ok: false,
                                url: r.url,
                                content_type: '',
                                body: '',
                                error: String(err && err.message ? err.message : err)
                            }};
                        }}
                    }}
                }}
                const workers = [];
                const n = Math.min(limit, reqs.length);
                for (let i = 0; i < n; i++) workers.push(worker());
                await Promise.all(workers);
                return results;
            }})()"
        );

        let result = self.eval(&expression, Duration::from_secs(60))?;
        match result {
            Value::Array(arr) => Ok(arr),
            other => Err(Trouble::Failed(format!(
                "fetch_all expected array result, got {other}"
            ))),
        }
    }

    /// Returns up to `limit` most recent network log entries, optionally
    /// clearing the buffer.
    pub fn network_logs(&self, clear: bool, limit: usize) -> Vec<Value> {
        let mut st = self.lock_state();
        let len = st.network_logs.len();
        let skip = len.saturating_sub(limit);
        let out: Vec<Value> = st.network_logs.iter().skip(skip).cloned().collect();
        if clear {
            st.network_logs.clear();
        }
        out
    }

    /// Returns up to `limit` most recently observed JSON/GraphQL API endpoints.
    pub fn api_endpoints(&self, filter: Option<&str>, limit: usize) -> Vec<Value> {
        let st = self.lock_state();
        st.api_index.list(filter, limit)
    }

    /// Fetches the response body for a captured `request_id` via
    /// `Network.getResponseBody`.
    pub fn network_response_body(&self, request_id: &str) -> Result<Value, Trouble> {
        let res = self.call(
            "Network.getResponseBody",
            json!({ "requestId": request_id }),
        )?;
        Ok(json!({
            "request_id": request_id,
            "body": res["body"],
            "base64_encoded": res["base64Encoded"].as_bool().unwrap_or(false),
        }))
    }

    /// Exports captured `network_logs` as a standard HAR 1.2 JSON object.
    pub fn export_har(&self) -> Value {
        let logs: Vec<Value> = {
            let st = self.lock_state();
            st.network_logs.iter().cloned().collect()
        };
        build_har_from_logs(&logs)
    }

    /// Blocks network requests matching any URL pattern in `urls` via
    /// `Network.setBlockedURLs`.
    pub fn set_blocked_urls(&self, urls: &[String]) -> Result<(), Trouble> {
        self.call("Network.setBlockedURLs", json!({ "urls": urls }))?;
        self.with_state(|st| st.blocks_urls = !urls.is_empty());
        Ok(())
    }

    /// Installs request interception mock rules via CDP `Fetch.enable` and
    /// stores them in `TabState` for the background event pump to fulfill.
    pub fn set_mock_rules(&self, rules: Vec<MockRule>) -> Result<(), Trouble> {
        let empty = rules.is_empty();
        {
            let mut st = self.lock_state();
            st.mock_rules = rules;
        }
        if empty {
            let _ = self.call("Fetch.disable", json!({}));
        } else {
            self.call(
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*" }] }),
            )?;
        }
        Ok(())
    }

    /// Clears all URL block patterns and mock interception rules, disabling
    /// CDP `Fetch` interception.
    pub fn clear_network_rules(&self) -> Result<(), Trouble> {
        {
            let mut st = self.lock_state();
            st.mock_rules.clear();
        }
        let _ = self.call("Fetch.disable", json!({}));
        self.call("Network.setBlockedURLs", json!({ "urls": [] }))?;
        self.with_state(|st| st.blocks_urls = false);
        Ok(())
    }
}
