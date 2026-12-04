//! Pure in-memory bounded LRU index of discovered JSON / GraphQL API endpoints.
//!
//! Populated passively from CDP `Network.responseReceived` events on each tab
//! and never persisted to disk. Header values are strictly redacted: only
//! lowercased header names are retained.

use std::collections::VecDeque;

use serde_json::{json, Value};

/// Maximum number of API endpoints retained per tab.
const MAX_API_ENDPOINTS: usize = 100;

/// Query parameter names recognized as pagination controls.
const PAGINATION_PARAMS: &[&str] = &[
    "page",
    "cursor",
    "offset",
    "after",
    "before",
    "limit",
    "per_page",
    "pageSize",
    "page_size",
];

/// Exact lowercased header names always treated as auth/non-trivial headers.
const AUTH_HEADER_NAMES: &[&str] = &[
    "authorization",
    "x-csrf-token",
    "x-xsrf-token",
    "x-api-key",
    "x-requested-with",
    "x-auth-token",
];

/// A discovered JSON or GraphQL API endpoint on a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiEndpoint {
    pub method: String,
    pub origin: String,
    pub template: String,
    pub sample_url: String,
    pub status: Option<u64>,
    pub count: u64,
    pub mime: String,
    pub pagination_params: Vec<String>,
    pub auth_headers: Vec<String>,
    pub graphql_op: Option<String>,
}

impl ApiEndpoint {
    fn to_json(&self) -> Value {
        json!({
            "method": self.method,
            "origin": self.origin,
            "template": self.template,
            "sample_url": self.sample_url,
            "status": self.status,
            "count": self.count,
            "mime": self.mime,
            "pagination_params": self.pagination_params,
            "auth_headers": self.auth_headers,
            "graphql_op": self.graphql_op,
        })
    }
}

/// Bounded in-memory LRU index of [`ApiEndpoint`]s (most recent at front).
#[derive(Debug, Clone, Default)]
pub struct ApiIndex {
    entries: VecDeque<ApiEndpoint>,
}

impl ApiIndex {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(MAX_API_ENDPOINTS),
        }
    }

    /// Records a completed network response if it looks like a JSON or GraphQL API call.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        method: &str,
        url: &str,
        status: Option<u64>,
        mime: &str,
        resource_type: Option<&str>,
        request_headers: &Value,
        post_data: Option<&str>,
    ) {
        let mime_lower = mime.to_ascii_lowercase();
        let url_lower = url.to_ascii_lowercase();
        let is_json = mime_lower.contains("json");
        let is_graphql = url_lower.contains("/graphql");
        let is_xhr_json = matches!(resource_type, Some("Fetch" | "XHR")) && is_json;
        if !(is_json || is_graphql || is_xhr_json) {
            return;
        }

        let (origin, template, pagination_params) = parse_and_normalize_url(url);
        let auth_headers = extract_auth_header_names(request_headers);
        let graphql_op = extract_graphql_op(post_data);
        let method_upper = if method.trim().is_empty() {
            "GET".to_string()
        } else {
            method.trim().to_ascii_uppercase()
        };

        if let Some(pos) = self.entries.iter().position(|ep| {
            ep.method == method_upper
                && ep.origin == origin
                && ep.template == template
                && ep.graphql_op == graphql_op
        }) {
            let mut ep = self.entries.remove(pos).expect("valid position");
            ep.count = ep.count.saturating_add(1);
            ep.sample_url = url.to_string();
            if status.is_some() {
                ep.status = status;
            }
            if !mime.is_empty() {
                ep.mime = mime.to_string();
            }
            merge_unique(&mut ep.pagination_params, pagination_params);
            merge_unique(&mut ep.auth_headers, auth_headers);
            self.entries.push_front(ep);
            return;
        }

        if self.entries.len() >= MAX_API_ENDPOINTS {
            self.entries.pop_back();
        }
        self.entries.push_front(ApiEndpoint {
            method: method_upper,
            origin,
            template,
            sample_url: url.to_string(),
            status,
            count: 1,
            mime: mime.to_string(),
            pagination_params,
            auth_headers,
            graphql_op,
        });
    }

    /// Lists up to `limit` endpoints, most recent first, optionally filtered by
    /// case-insensitive substring on `template`, `origin`, or `graphql_op`.
    pub fn list(&self, filter: Option<&str>, limit: usize) -> Vec<Value> {
        let filter_lower = filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        self.entries
            .iter()
            .filter(|ep| match filter_lower.as_deref() {
                None => true,
                Some(f) => {
                    ep.template.to_ascii_lowercase().contains(f)
                        || ep.origin.to_ascii_lowercase().contains(f)
                        || ep
                            .graphql_op
                            .as_deref()
                            .is_some_and(|op| op.to_ascii_lowercase().contains(f))
                }
            })
            .take(limit)
            .map(ApiEndpoint::to_json)
            .collect()
    }
}

fn parse_and_normalize_url(raw_url: &str) -> (String, String, Vec<String>) {
    let without_frag = raw_url.split('#').next().unwrap_or(raw_url);
    let (base, query) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };

    let (origin, path) = if let Some(scheme_end) = base.find("://") {
        let after_scheme = scheme_end + 3;
        match base[after_scheme..].find('/') {
            Some(rel_slash) => {
                let split_at = after_scheme + rel_slash;
                (base[..split_at].to_string(), &base[split_at..])
            }
            None => (base.to_string(), "/"),
        }
    } else {
        (String::new(), base)
    };

    let template = normalize_path(path);
    let pagination_params = query.map(extract_pagination_params).unwrap_or_default();
    (origin, template, pagination_params)
}

fn normalize_path(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    let normalized: Vec<&str> = path
        .split('/')
        .map(|seg| if is_id_segment(seg) { "{id}" } else { seg })
        .collect();
    normalized.join("/")
}

fn is_id_segment(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    if seg.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if is_uuid(seg) {
        return true;
    }
    seg.len() >= 16 && seg.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_uuid(seg: &str) -> bool {
    if seg.len() != 36 {
        return false;
    }
    seg.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

fn extract_pagination_params(query: &str) -> Vec<String> {
    let mut found = Vec::new();
    for pair in query.split('&') {
        let key = pair.split('=').next().unwrap_or("").trim();
        if let Some(&canonical) = PAGINATION_PARAMS.iter().find(|&&p| p == key) {
            if !found.iter().any(|existing| existing == canonical) {
                found.push(canonical.to_string());
            }
        }
    }
    found
}

fn extract_auth_header_names(request_headers: &Value) -> Vec<String> {
    let Some(obj) = request_headers.as_object() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for key in obj.keys() {
        let lower = key.to_ascii_lowercase();
        let is_interesting = AUTH_HEADER_NAMES.contains(&lower.as_str())
            || lower.starts_with("x-")
            || lower.starts_with("apollo");
        if is_interesting && !names.iter().any(|existing| existing == &lower) {
            names.push(lower);
        }
    }
    names.sort();
    names
}

fn extract_graphql_op(post_data: Option<&str>) -> Option<String> {
    let raw = post_data?.trim();
    if raw.is_empty() {
        return None;
    }
    let val: Value = serde_json::from_str(raw).ok()?;
    val.get("operationName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn merge_unique(target: &mut Vec<String>, incoming: Vec<String>) {
    for item in incoming {
        if !target.iter().any(|existing| existing == &item) {
            target.push(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_digits_uuids_and_long_hex_segments() {
        let mut idx = ApiIndex::new();
        idx.record(
            "GET",
            "https://api.example.com/v1/users/12345/orders/550e8400-e29b-41d4-a716-446655440000/items/abcdef0123456789abcdef",
            Some(200),
            "application/json",
            Some("Fetch"),
            &json!({}),
            None,
        );
        let list = idx.list(None, 10);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["origin"], "https://api.example.com");
        assert_eq!(list[0]["template"], "/v1/users/{id}/orders/{id}/items/{id}");
    }

    #[test]
    fn extracts_pagination_params_without_duplicates() {
        let mut idx = ApiIndex::new();
        idx.record(
            "GET",
            "http://127.0.0.1:8080/api/items?page=1&limit=5&sort=asc&pageSize=10&cursor=abc",
            Some(200),
            "application/json",
            Some("Fetch"),
            &json!({}),
            None,
        );
        idx.record(
            "GET",
            "http://127.0.0.1:8080/api/items?after=xyz&per_page=20&offset=5&before=prev&page_size=15",
            Some(200),
            "application/json",
            Some("Fetch"),
            &json!({}),
            None,
        );
        let list = idx.list(None, 10);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["count"], 2);
        assert_eq!(
            list[0]["pagination_params"],
            json!([
                "page",
                "limit",
                "pageSize",
                "cursor",
                "after",
                "per_page",
                "offset",
                "before",
                "page_size"
            ])
        );
    }

    #[test]
    fn extracts_graphql_operation_name_even_without_json_mime() {
        let mut idx = ApiIndex::new();
        idx.record(
            "POST",
            "https://example.com/graphql",
            Some(200),
            "text/plain",
            Some("XHR"),
            &json!({ "ApolloGraphQL-Client-Name": "web" }),
            Some(r#"{"operationName":"ListUsers","variables":{}}"#),
        );
        let list = idx.list(Some("ListUsers"), 10);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["graphql_op"], "ListUsers");
        assert_eq!(
            list[0]["auth_headers"],
            json!(["apollographql-client-name"])
        );
    }

    #[test]
    fn strictly_redacts_all_header_values() {
        let mut idx = ApiIndex::new();
        let secret_token = "super-secret-bearer-token-999";
        let csrf_secret = "secret-csrf-token-value";
        idx.record(
            "POST",
            "https://example.com/api/items?page=1",
            Some(201),
            "application/json",
            Some("Fetch"),
            &json!({
                "Authorization": format!("Bearer {secret_token}"),
                "X-CSRF-Token": csrf_secret,
                "X-Api-Key": "top-secret-key",
                "Accept": "application/json"
            }),
            None,
        );
        let list = idx.list(None, 10);
        assert_eq!(list.len(), 1);
        let serialized = serde_json::to_string(&list).unwrap();
        assert!(!serialized.contains(secret_token));
        assert!(!serialized.contains(csrf_secret));
        assert!(!serialized.contains("top-secret-key"));
        assert_eq!(
            list[0]["auth_headers"],
            json!(["authorization", "x-api-key", "x-csrf-token"])
        );
    }

    #[test]
    fn lru_evicts_oldest_beyond_100_entries() {
        let mut idx = ApiIndex::new();
        for i in 0..105 {
            idx.record(
                "GET",
                &format!("https://example.com/api/r{i}"),
                Some(200),
                "application/json",
                Some("Fetch"),
                &json!({}),
                None,
            );
        }
        let all = idx.list(None, 200);
        assert_eq!(all.len(), 100);
        assert_eq!(all[0]["template"], "/api/r104");
        assert_eq!(all[99]["template"], "/api/r5");

        // Re-touching /api/r5 promotes it to front so /api/r6 becomes oldest.
        idx.record(
            "GET",
            "https://example.com/api/r5",
            Some(200),
            "application/json",
            Some("Fetch"),
            &json!({}),
            None,
        );
        idx.record(
            "GET",
            "https://example.com/api/r105",
            Some(200),
            "application/json",
            Some("Fetch"),
            &json!({}),
            None,
        );
        let after = idx.list(None, 200);
        assert_eq!(after.len(), 100);
        assert_eq!(after[0]["template"], "/api/r105");
        assert_eq!(after[1]["template"], "/api/r5");
        assert_eq!(after[1]["count"], 2);
        assert!(!after.iter().any(|v| v["template"] == "/api/r6"));
    }
}
