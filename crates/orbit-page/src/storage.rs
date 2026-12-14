//! Cookies and storage-state export/import.

use serde_json::{json, Value};

use crate::{Page, Trouble};

fn collect_origin_storage_pairs(origins: &[Value], current_origin: &str) -> Vec<Value> {
    origins
        .iter()
        .filter(|entry| entry["origin"].as_str() == Some(current_origin))
        .filter_map(|entry| entry["localStorage"].as_array())
        .flatten()
        .filter_map(|item| {
            let name = item["name"].as_str()?;
            let value = item["value"].as_str()?;
            Some(json!({ "name": name, "value": value }))
        })
        .collect()
}

impl Page {
    /// Returns cookies visible to this page (optionally filtered to `urls`).
    pub fn get_cookies(&self, urls: Option<&[String]>) -> Result<Vec<Value>, Trouble> {
        let params = match urls {
            Some(list) if !list.is_empty() => json!({ "urls": list }),
            _ => json!({}),
        };
        let res = self.call("Network.getCookies", params)?;
        Ok(res["cookies"].as_array().cloned().unwrap_or_default())
    }

    /// Sets one or more cookies via `Network.setCookies`.
    pub fn set_cookies(&self, cookies: &[Value]) -> Result<(), Trouble> {
        self.call("Network.setCookies", json!({ "cookies": cookies }))?;
        Ok(())
    }

    /// Deletes cookies matching `name` and optional `url`, `domain`, `path`.
    pub fn delete_cookies(
        &self,
        name: &str,
        url: Option<&str>,
        domain: Option<&str>,
        path: Option<&str>,
    ) -> Result<(), Trouble> {
        let mut params = json!({ "name": name });
        if let Some(u) = url.filter(|s| !s.is_empty()) {
            params["url"] = json!(u);
        }
        if let Some(d) = domain.filter(|s| !s.is_empty()) {
            params["domain"] = json!(d);
        }
        if let Some(p) = path.filter(|s| !s.is_empty()) {
            params["path"] = json!(p);
        }
        self.call("Network.deleteCookies", params)?;
        Ok(())
    }

    /// Clears all browser cookies in the current profile/context.
    pub fn clear_cookies(&self) -> Result<(), Trouble> {
        self.call("Network.clearBrowserCookies", json!({}))?;
        Ok(())
    }

    /// Exports cookies and current-origin `localStorage` in Playwright-compatible
    /// `storageState` JSON format.
    pub fn export_storage_state(&self) -> Result<Value, Trouble> {
        let cookies = self.get_cookies(None)?;
        let ls = self
            .ask(
                "(() => {
                    const origin = location.origin || '';
                    const items = [];
                    try {
                        for (let i = 0; i < localStorage.length; i++) {
                            const name = localStorage.key(i);
                            if (name !== null) {
                                items.push({ name, value: localStorage.getItem(name) ?? '' });
                            }
                        }
                    } catch (_) {}
                    return { origin, localStorage: items };
                })()",
            )
            .unwrap_or_else(|_| json!({ "origin": "", "localStorage": [] }));
        let origin = ls["origin"].as_str().unwrap_or_default();
        let origins = if !origin.is_empty() && origin != "null" {
            vec![json!({
                "origin": origin,
                "localStorage": ls["localStorage"].as_array().cloned().unwrap_or_default(),
            })]
        } else {
            Vec::new()
        };
        Ok(json!({
            "cookies": cookies,
            "origins": origins,
        }))
    }

    /// Imports cookies and matching current-origin `localStorage` entries from a
    /// `storageState` JSON payload.
    pub fn import_storage_state(&self, state: &Value) -> Result<Value, Trouble> {
        let cookies_set = match state["cookies"].as_array() {
            Some(cookies) if !cookies.is_empty() => {
                self.set_cookies(cookies)?;
                cookies.len()
            }
            _ => 0,
        };
        let local_storage_set = match state["origins"].as_array() {
            Some(origins) if !origins.is_empty() => self.import_origin_local_storage(origins),
            _ => 0,
        };
        Ok(json!({
            "cookies_set": cookies_set,
            "local_storage_set": local_storage_set,
        }))
    }

    fn import_origin_local_storage(&self, origins: &[Value]) -> usize {
        let current_origin = self
            .ask("location.origin || ''")
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if current_origin.is_empty() || current_origin == "null" {
            return 0;
        }
        let pairs = collect_origin_storage_pairs(origins, &current_origin);
        if pairs.is_empty() {
            return 0;
        }
        let pairs_json = Value::Array(pairs).to_string();
        let expr = format!(
            "(() => {{
                const items = {pairs_json};
                let count = 0;
                for (const item of items) {{
                    try {{
                        localStorage.setItem(item.name, item.value);
                        count++;
                    }} catch (_) {{}}
                }}
                return count;
            }})()"
        );
        self.ask(&expr).ok().and_then(|v| v.as_u64()).unwrap_or(0) as usize
    }
}
