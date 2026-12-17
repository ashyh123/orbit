//! Wire protocol, guard tokens, selector matching, frame exposure, diffs, and assertions.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};

pub mod code {
    pub const BAD_REQUEST: &str = "bad_request";
    pub const STALE_REF: &str = "stale_ref";
    pub const FAILED: &str = "failed";
    pub const DISCONNECTED: &str = "disconnected";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PilotError {
    pub code: &'static str,
    pub message: String,
}

impl PilotError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            code: code::BAD_REQUEST,
            message: msg.into(),
        }
    }

    pub fn stale_ref(msg: impl Into<String>) -> Self {
        Self {
            code: code::STALE_REF,
            message: msg.into(),
        }
    }

    pub fn failed(msg: impl Into<String>) -> Self {
        Self {
            code: code::FAILED,
            message: msg.into(),
        }
    }

    pub fn disconnected(msg: impl Into<String>) -> Self {
        Self {
            code: code::DISCONNECTED,
            message: msg.into(),
        }
    }
}

impl fmt::Display for PilotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PilotError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    ListWindows {},
    Observe {
        #[serde(default)]
        capture: bool,
    },
    Press {
        key: String,
    },
    Type {
        text: String,
    },
    Hover {},
    Click {
        #[serde(default)]
        right: bool,
        #[serde(default)]
        double: bool,
    },
    Drag {
        dx: f32,
        dy: f32,
    },
    Scroll {
        dx: f32,
        dy: f32,
    },
    Resize {
        width: f32,
        height: f32,
    },
}

pub const ACTIONS: &[&str] = &[
    "hover", "click", "type", "press", "drag", "resize", "scroll",
];

pub const WAIT_STATES: &[&str] = &["visible", "hidden", "focused", "enabled", "disabled", "hit"];

pub const FILTERS: &[&str] = &[
    "id",
    "role",
    "name",
    "selected",
    "focused",
    "disabled",
    "expanded",
    "value",
    "toggled",
    "clickable",
    "hit",
    "within",
    "contains",
    "bounds",
];

/// Stable across identical repaints, invalidated by layout, identity, focus, or state changes.
pub fn token(value: &impl Hash) -> String {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

/// Strip backend guard tokens and internal keys, assigning revision-scoped snapshot refs.
pub fn expose(frame: &Value, revision: u64, session: &str) -> Value {
    let Some(obj) = frame.as_object() else {
        return frame.clone();
    };
    let raw_nodes = obj
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut refs: HashMap<&str, String> = HashMap::with_capacity(raw_nodes.len());
    for (i, n) in raw_nodes.iter().enumerate() {
        if let Some(key) = n.get("key").and_then(Value::as_str) {
            refs.insert(key, format!("u{session}{revision}.{i}"));
        }
    }

    let mut exposed_nodes = Vec::with_capacity(raw_nodes.len());
    for n in raw_nodes {
        let Some(nmap) = n.as_object() else {
            continue;
        };
        let mut item = Map::new();
        for (k, v) in nmap {
            if matches!(k.as_str(), "token" | "key" | "children" | "focus_key") {
                continue;
            }
            item.insert(k.clone(), v.clone());
        }
        if let Some(key) = nmap.get("key").and_then(Value::as_str) {
            if let Some(r) = refs.get(key) {
                item.insert("ref".to_string(), Value::String(r.clone()));
            }
        }
        if let Some(children) = nmap.get("children").and_then(Value::as_array) {
            let mapped: Vec<Value> = children
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|c| refs.get(c).cloned().map(Value::String))
                .collect();
            if !mapped.is_empty() {
                item.insert("children".to_string(), Value::Array(mapped));
            }
        }
        exposed_nodes.push(Value::Object(item));
    }

    let mut out = obj.clone();
    out.insert("nodes".to_string(), Value::Array(exposed_nodes));
    out.insert("revision".to_string(), json!(revision));
    Value::Object(out)
}

/// Returns true if the target is a snapshot ref string or nests one via `within`.
pub fn has_ref(target: &Value) -> bool {
    match target {
        Value::String(_) => true,
        Value::Object(map) => map.get("within").is_some_and(has_ref),
        _ => false,
    }
}

fn node_id(node: &Value) -> Option<&str> {
    node.get("ref")
        .or_else(|| node.get("key"))
        .and_then(Value::as_str)
}

// Validate even in an empty tree. A malformed negative assertion must never
// succeed simply because there are no candidates to evaluate the filter on.
fn validate_selector(target: &Value) -> Result<(), PilotError> {
    let Some(fields) = target.as_object().filter(|fields| !fields.is_empty()) else {
        return Err(PilotError::bad_request("Expected a nonempty selector"));
    };
    for (key, value) in fields {
        let valid = match key.as_str() {
            "within" => match value.as_str() {
                Some(s) => !s.is_empty(),
                None => {
                    validate_selector(value)?;
                    true
                }
            },
            "role" | "id" | "contains" => value.as_str().is_some_and(|s| !s.is_empty()),
            "name" | "value" | "toggled" => value.is_string(),
            "bounds" => value
                .as_array()
                .is_some_and(|a| a.len() == 4 && a.iter().all(Value::is_number)),
            "selected" | "focused" | "disabled" | "expanded" | "clickable" | "hit" => {
                value.is_boolean()
            }
            _ => false,
        };
        if !valid {
            return Err(PilotError::bad_request(format!(
                "Invalid selector field: {key}"
            )));
        }
    }
    Ok(())
}

// JSON callers commonly send integral coordinates without a decimal point.
// Never round large integer identities through f64.
fn equal_value(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| equal_value(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|w| equal_value(v, w)))
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() != b.is_f64() => {
            let integer = if a.is_f64() { b } else { a };
            integer
                .as_i64()
                .is_some_and(|i| i.unsigned_abs() < (1 << 53))
                && a.as_f64() == b.as_f64()
        }
        _ => actual == expected,
    }
}

/// Match nodes by snapshot ref string or semantic selector object.
pub fn find(nodes: &[Value], target: &Value) -> Result<Vec<Value>, PilotError> {
    if let Some(ref_str) = target.as_str() {
        let found: Vec<Value> = nodes
            .iter()
            .filter(|n| n.get("ref").and_then(Value::as_str) == Some(ref_str))
            .cloned()
            .collect();
        if found.is_empty() {
            return Err(PilotError::stale_ref("stale_ref: observe again"));
        }
        return Ok(found);
    }

    validate_selector(target)?;
    let selector = target.as_object().unwrap();
    let pool: Vec<Value> = if let Some(within) = selector.get("within") {
        let parents = find(nodes, within)?;
        if parents.is_empty() {
            return Ok(Vec::new());
        }
        if parents.len() != 1 {
            return Err(PilotError::bad_request("Expected one ancestor"));
        }
        let by_ref: HashMap<&str, &Value> = nodes
            .iter()
            .filter_map(|n| node_id(n).map(|r| (r, n)))
            .collect();
        let mut pending: Vec<String> = parents[0]
            .get("children")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(r) = pending.pop() {
            if seen.insert(r.clone()) {
                if let Some(child_node) = by_ref.get(r.as_str()) {
                    if let Some(grandchildren) =
                        child_node.get("children").and_then(Value::as_array)
                    {
                        for gc in grandchildren.iter().filter_map(Value::as_str) {
                            pending.push(gc.to_owned());
                        }
                    }
                }
            }
        }
        nodes
            .iter()
            .filter(|n| node_id(n).is_some_and(|r| seen.contains(r)))
            .cloned()
            .collect()
    } else {
        nodes.to_vec()
    };

    let matched = pool
        .into_iter()
        .filter(|n| {
            selector.iter().all(|(key, expected)| {
                if key == "within" {
                    return true;
                }
                if key == "contains" {
                    let Some(needle) = expected.as_str() else {
                        return false;
                    };
                    if needle.is_empty() {
                        return false;
                    }
                    return n
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.contains(needle));
                }
                if key == "disabled" {
                    let actual = n.get("disabled").cloned().unwrap_or(Value::Bool(false));
                    return actual == *expected;
                }
                n.get(key)
                    .is_some_and(|actual| equal_value(actual, expected))
            })
        })
        .collect();
    Ok(matched)
}

/// Diff two raw frames (keyed by `(surface, key)`), omitting internal volatile fields.
pub fn diff(before: &Value, after: &Value) -> Value {
    fn index(frame: &Value) -> BTreeMap<(u64, String), &Value> {
        let surface = frame.get("surface").and_then(Value::as_u64).unwrap_or(0);
        let mut map = BTreeMap::new();
        if let Some(nodes) = frame.get("nodes").and_then(Value::as_array) {
            for n in nodes {
                if let Some(k) = n.get("key").and_then(Value::as_str) {
                    map.insert((surface, k.to_owned()), n);
                }
            }
        }
        map
    }

    let old = index(before);
    let new = index(after);

    let mut details = Vec::new();
    let mut changed = Vec::new();
    for (key, b) in &new {
        if let Some(a) = old.get(key) {
            let (Some(ao), Some(bo)) = (a.as_object(), b.as_object()) else {
                continue;
            };
            let all_keys: BTreeSet<&str> = ao
                .keys()
                .chain(bo.keys())
                .map(String::as_str)
                .filter(|k| !matches!(*k, "children" | "token" | "focus_key"))
                .collect();
            let mut fields = Map::new();
            for k in all_keys {
                let av = ao.get(k).cloned().unwrap_or(Value::Null);
                let bv = bo.get(k).cloned().unwrap_or(Value::Null);
                if av != bv {
                    fields.insert(k.to_owned(), json!([av, bv]));
                }
            }
            if !fields.is_empty() || a.get("children") != b.get("children") {
                changed.push(b.get("id").cloned().unwrap_or(Value::Null));
            }
            if !fields.is_empty() {
                details.push(json!({
                    "id": b.get("id").cloned().unwrap_or(Value::Null),
                    "fields": Value::Object(fields),
                }));
            }
        }
    }

    let added: Vec<Value> = new
        .iter()
        .filter(|(k, _)| !old.contains_key(*k))
        .map(|(_, n)| n.get("id").cloned().unwrap_or(Value::Null))
        .collect();
    let removed: Vec<Value> = old
        .iter()
        .filter(|(k, _)| !new.contains_key(*k))
        .map(|(_, n)| n.get("id").cloned().unwrap_or(Value::Null))
        .collect();

    let mut state_diff = Map::new();
    if let (Some(bs), Some(as_)) = (
        before.get("state").and_then(Value::as_object),
        after.get("state").and_then(Value::as_object),
    ) {
        for k in bs.keys().chain(as_.keys()) {
            if bs.get(k) != as_.get(k) {
                state_diff.insert(k.clone(), json!([bs.get(k), as_.get(k)]));
            }
        }
    }

    let mut out = Map::new();
    out.insert("added".to_owned(), Value::Array(added));
    out.insert("removed".to_owned(), Value::Array(removed));
    out.insert("changed".to_owned(), Value::Array(changed));
    out.insert("changes".to_owned(), Value::Array(details));
    out.insert("state".to_owned(), Value::Object(state_diff));

    for k in ["layer", "focus", "window", "surface"] {
        let bv = before.get(k).cloned().unwrap_or(Value::Null);
        let av = after.get(k).cloned().unwrap_or(Value::Null);
        if bv != av {
            out.insert(k.to_owned(), json!([bv, av]));
        }
    }

    Value::Object(out)
}

/// Build an `expect` condition and effective selector for `wait_for(target, state)`.
pub fn wait_for_condition(target: &Value, state: &str) -> Result<(Value, Value), PilotError> {
    if has_ref(target) {
        return Err(PilotError::bad_request(
            "Use a selector for wait_for, not a snapshot ref",
        ));
    }
    validate_selector(target)?;
    let selector = target.as_object().unwrap();
    if !WAIT_STATES.contains(&state) {
        return Err(PilotError::bad_request(format!(
            "state must be one of: {}",
            WAIT_STATES.join(", ")
        )));
    }

    let mut effective = selector.clone();
    let condition = match state {
        "visible" => json!({ "target": Value::Object(effective.clone()) }),
        "hidden" => json!({ "target": Value::Object(effective.clone()), "count": 0 }),
        "focused" => {
            if let Some(existing) = effective.get("focused") {
                if existing != &Value::Bool(true) {
                    return Err(PilotError::bad_request(
                        "wait_for state \"focused\" conflicts with selector focused value",
                    ));
                }
            }
            effective.insert("focused".to_owned(), Value::Bool(true));
            json!({ "target": Value::Object(effective.clone()) })
        }
        "enabled" => {
            if let Some(existing) = effective.get("disabled") {
                if existing != &Value::Bool(false) {
                    return Err(PilotError::bad_request(
                        "wait_for state \"enabled\" conflicts with selector disabled value",
                    ));
                }
            }
            effective.insert("disabled".to_owned(), Value::Bool(false));
            json!({ "target": Value::Object(effective.clone()) })
        }
        "disabled" => {
            if let Some(existing) = effective.get("disabled") {
                if existing != &Value::Bool(true) {
                    return Err(PilotError::bad_request(
                        "wait_for state \"disabled\" conflicts with selector disabled value",
                    ));
                }
            }
            effective.insert("disabled".to_owned(), Value::Bool(true));
            json!({ "target": Value::Object(effective.clone()) })
        }
        "hit" => {
            if let Some(existing) = effective.get("hit") {
                if existing != &Value::Bool(true) {
                    return Err(PilotError::bad_request(
                        "wait_for state \"hit\" conflicts with selector hit value",
                    ));
                }
            }
            effective.insert("hit".to_owned(), Value::Bool(true));
            json!({ "target": Value::Object(effective.clone()) })
        }
        _ => unreachable!(),
    };
    Ok((condition, Value::Object(effective)))
}

/// Validate the entire assertion before a side effect, without requiring
/// a future target to exist in the current tree.
pub fn validate_condition(condition: &Value) -> Result<(), PilotError> {
    let Some(cond) = condition.as_object() else {
        return Err(PilotError::bad_request(
            "Expected state, layer, focus or target",
        ));
    };
    const ALLOWED: &[&str] = &["state", "layer", "focus", "target", "count"];
    if cond.is_empty() || cond.keys().any(|k| !ALLOWED.contains(&k.as_str())) {
        return Err(PilotError::bad_request(
            "Expected state, layer, focus or target",
        ));
    }
    if cond.contains_key("count") && !cond.contains_key("target") {
        return Err(PilotError::bad_request("count needs a target"));
    }

    if cond.get("count").is_some_and(|value| !value.is_u64()) {
        return Err(PilotError::bad_request(
            "count must be a non-negative integer",
        ));
    }
    if let Some(target) = cond.get("target") {
        if has_ref(target) {
            return Err(PilotError::bad_request(
                "Use a selector for expect, not a snapshot ref",
            ));
        }
        validate_selector(target)?;
    }
    for key in ["layer", "focus"] {
        if cond.get(key).is_some_and(|v| !v.is_string()) {
            return Err(PilotError::bad_request(format!("{key} must be a string")));
        }
    }
    if cond
        .get("state")
        .is_some_and(|v| !v.as_object().is_some_and(|s| !s.is_empty()))
    {
        return Err(PilotError::bad_request("Expected nonempty state assertion"));
    }
    Ok(())
}

/// Evaluate an assertion against the current frame.
pub fn matches(frame: &Value, condition: &Value) -> Result<bool, PilotError> {
    validate_condition(condition)?;
    let cond = condition.as_object().unwrap();
    let frame_nodes = frame
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    for (key, expected) in cond {
        match key.as_str() {
            "state" => {
                let Some(exp_state) = expected.as_object() else {
                    return Err(PilotError::bad_request("Unknown or empty state assertion"));
                };
                let frame_state = frame
                    .get("state")
                    .and_then(Value::as_object)
                    .ok_or_else(|| PilotError::bad_request("Unknown or empty state assertion"))?;
                if exp_state.is_empty() || exp_state.keys().any(|k| !frame_state.contains_key(k)) {
                    return Err(PilotError::bad_request("Unknown or empty state assertion"));
                }
                if exp_state
                    .iter()
                    .any(|(k, v)| !equal_value(&frame_state[k], v))
                {
                    return Ok(false);
                }
            }
            "target" => {
                let found = find(frame_nodes, expected)?;
                if let Some(expected_count) = cond.get("count").and_then(Value::as_u64) {
                    if found.len() as u64 != expected_count {
                        return Ok(false);
                    }
                } else if found.is_empty() {
                    return Ok(false);
                }
            }
            "count" => {}
            other => {
                if frame.get(other) != Some(expected) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_accepts_integral_coordinates_but_preserves_subpixels_and_large_ids() {
        let frame = json!({"nodes":[{"role":"Window","bounds":[0.0,0.0,800.0,560.0]}],
                           "state":{"offset":[0.0,12.5]}});
        assert!(matches(
            &frame,
            &json!({"target":{"bounds":[0,0,800,560]},"state":{"offset":[0,12.5]}})
        )
        .unwrap());
        assert!(!matches(&frame, &json!({"target":{"bounds":[0,0,800.5,560]}})).unwrap());
        assert!(!equal_value(
            &json!(9007199254740993u64),
            &json!(9007199254740992.0)
        ));
    }

    #[test]
    fn token_tracks_identity_geometry_and_focus_across_repaints() {
        let node = json!({"key":"53", "name":"Twin", "bounds":[12,8,75,20], "focused":false});
        let guard = token(&node);
        assert_eq!(guard, token(&node.clone()));
        for (key, replacement) in [
            ("key", json!("78")),
            ("name", json!("Renamed")),
            ("bounds", json!([12, 8, 74, 20])),
            ("focused", json!(true)),
        ] {
            let mut changed = node.clone();
            changed[key] = replacement;
            assert_ne!(guard, token(&changed), "{key}");
        }
    }

    #[test]
    fn operations_reject_raw_coordinates_and_unexpected_arguments() {
        for params in [
            json!({"op":"click", "x":1, "y":2}),
            json!({"op":"hover", "x":10}),
            json!({"op":"drag", "dx":1}),
            json!({"op":"type", "text":123}),
            json!({"op":"navigate", "url":"about:blank"}),
        ] {
            assert!(
                serde_json::from_value::<Operation>(params.clone()).is_err(),
                "expected error for {params}"
            );
        }
    }

    #[test]
    fn expose_strips_private_fields_and_remaps_children() {
        let frame = json!({
            "surface": 1,
            "nodes": [
                {"key": "1", "id": "root", "name": "", "token": "abc", "focus_key": [null], "children": ["2"]},
                {"key": "2", "id": "btn", "name": "OK", "token": "def", "children": []}
            ]
        });
        let exposed = expose(&frame, 3, "s1.");
        let nodes = exposed["nodes"].as_array().unwrap();
        assert_eq!(exposed["revision"], 3);
        assert_eq!(nodes[0]["ref"], "us1.3.0");
        assert_eq!(nodes[1]["ref"], "us1.3.1");
        assert_eq!(nodes[0]["children"], json!(["us1.3.1"]));
        assert!(nodes[0].get("token").is_none());
        assert!(nodes[0].get("key").is_none());
        assert!(nodes[0].get("focus_key").is_none());
        assert!(nodes[1].get("children").is_none());
    }

    #[test]
    fn find_supports_within_contains_and_disabled_default() {
        let nodes = vec![
            json!({"ref": "r0", "id": "panel", "role": "Group", "name": "Left", "children": ["r1"]}),
            json!({"ref": "r1", "id": "save", "role": "Button", "name": "Save draft"}),
            json!({"ref": "r2", "id": "other", "role": "Button", "name": "Save copy", "disabled": true}),
        ];
        let in_panel = find(
            &nodes,
            &json!({"within": {"id": "panel"}, "contains": "Save", "disabled": false}),
        )
        .unwrap();
        assert_eq!(in_panel.len(), 1);
        assert_eq!(in_panel[0]["id"], "save");

        assert!(find(&nodes, &json!({"within": {"role": "Button"}})).is_err());
        assert!(find(&nodes, &json!("missing")).is_err());
    }

    #[test]
    fn diff_ignores_volatile_fields_and_reports_state_and_layer_changes() {
        let before = json!({
            "surface": 1,
            "layer": "primary",
            "focus": "page",
            "state": {"tab_count": 1, "url": "a"},
            "nodes": [
                {"key": "1", "id": "tab-1", "name": "A", "token": "t1", "children": ["2"]},
                {"key": "2", "id": "old", "name": "Old", "token": "t2", "children": []}
            ]
        });
        let after = json!({
            "surface": 1,
            "layer": "overlay",
            "focus": "bar",
            "state": {"tab_count": 2, "url": "a"},
            "nodes": [
                {"key": "1", "id": "tab-1", "name": "A+", "token": "t9", "children": ["3"]},
                {"key": "3", "id": "new", "name": "New", "token": "t3", "children": []}
            ]
        });
        let d = diff(&before, &after);
        assert_eq!(d["added"], json!(["new"]));
        assert_eq!(d["removed"], json!(["old"]));
        assert_eq!(d["changed"], json!(["tab-1"]));
        assert_eq!(d["layer"], json!(["primary", "overlay"]));
        assert_eq!(d["focus"], json!(["page", "bar"]));
        assert_eq!(d["state"], json!({"tab_count": [1, 2]}));
        let fields = d["changes"][0]["fields"].as_object().unwrap();
        assert!(fields.contains_key("name"));
        assert!(!fields.contains_key("token"));
        assert!(!fields.contains_key("children"));
    }

    #[test]
    fn matches_validates_state_count_and_forbids_refs() {
        let frame = json!({
            "layer": "primary",
            "focus": "page",
            "state": {"tab_count": 2},
            "nodes": [
                {"key": "1", "ref": "r1", "id": "t1", "role": "Tab", "name": "One"},
                {"key": "2", "ref": "r2", "id": "t2", "role": "Tab", "name": "Two"}
            ]
        });
        assert!(matches(
            &frame,
            &json!({"state": {"tab_count": 2}, "target": {"role": "Tab"}, "count": 2})
        )
        .unwrap());
        assert!(!matches(&frame, &json!({"target": {"role": "Tab"}, "count": 1})).unwrap());
        assert!(matches(&frame, &json!({"count": 1})).is_err());
        assert!(matches(&frame, &json!({"state": {"unknown": 1}})).is_err());
        assert!(matches(&frame, &json!({"target": "r1"})).is_err());
    }

    #[test]
    fn wait_for_condition_covers_all_states_and_rejects_invalid_inputs() {
        let base = json!({"id": "save", "role": "Button"});

        let (cond, eff) = wait_for_condition(&base, "visible").unwrap();
        assert_eq!(eff, base);
        assert_eq!(cond, json!({"target": {"id": "save", "role": "Button"}}));

        let (cond, eff) = wait_for_condition(&base, "hidden").unwrap();
        assert_eq!(eff, base);
        assert_eq!(
            cond,
            json!({"target": {"id": "save", "role": "Button"}, "count": 0})
        );

        let (cond, eff) = wait_for_condition(&base, "focused").unwrap();
        assert_eq!(eff["focused"], true);
        assert_eq!(cond["target"]["focused"], true);

        let (cond, eff) = wait_for_condition(&base, "enabled").unwrap();
        assert_eq!(eff["disabled"], false);
        assert_eq!(cond["target"]["disabled"], false);

        let (cond, eff) = wait_for_condition(&base, "disabled").unwrap();
        assert_eq!(eff["disabled"], true);
        assert_eq!(cond["target"]["disabled"], true);

        let (cond, eff) = wait_for_condition(&base, "hit").unwrap();
        assert_eq!(eff["hit"], true);
        assert_eq!(cond["target"]["hit"], true);

        // Matching explicit values are allowed.
        assert!(wait_for_condition(&json!({"id": "x", "focused": true}), "focused").is_ok());
        assert!(wait_for_condition(&json!({"id": "x", "disabled": false}), "enabled").is_ok());
        assert!(wait_for_condition(&json!({"id": "x", "disabled": true}), "disabled").is_ok());
        assert!(wait_for_condition(&json!({"id": "x", "hit": true}), "hit").is_ok());

        // Ref rejection (direct and nested via within).
        assert_eq!(
            wait_for_condition(&json!("u1.0"), "visible")
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );
        assert_eq!(
            wait_for_condition(&json!({"within": "u1.0", "role": "Button"}), "visible")
                .unwrap_err()
                .code,
            code::BAD_REQUEST
        );

        // Unknown state, empty selector, non-object selector, and unknown filter key.
        assert!(wait_for_condition(&base, "clickable").is_err());
        assert!(wait_for_condition(&json!({}), "visible").is_err());
        assert!(wait_for_condition(&json!(123), "visible").is_err());
        assert!(wait_for_condition(&json!({"bogus": true}), "visible").is_err());

        // Conflicting selector keys.
        assert!(wait_for_condition(&json!({"id": "x", "focused": false}), "focused").is_err());
        assert!(wait_for_condition(&json!({"id": "x", "disabled": true}), "enabled").is_err());
        assert!(wait_for_condition(&json!({"id": "x", "disabled": false}), "disabled").is_err());
        assert!(wait_for_condition(&json!({"id": "x", "hit": false}), "hit").is_err());
    }

    #[test]
    fn list_windows_deserializes_and_disconnected_error_uses_code() {
        let op: Operation = serde_json::from_value(json!({ "op": "list_windows" })).unwrap();
        assert!(matches!(op, Operation::ListWindows {}));
        assert!(
            serde_json::from_value::<Operation>(json!({ "op": "list_windows", "extra": 1 }))
                .is_err()
        );

        let err = PilotError::disconnected("peer closed connection");
        assert_eq!(err.code, code::DISCONNECTED);
        assert_eq!(err.message, "peer closed connection");
        assert_eq!(err.to_string(), "disconnected: peer closed connection");
    }

    #[test]
    fn matches_within_works_on_raw_and_exposed_three_level_frames() {
        let raw_with_child = json!({
            "ready": true,
            "surface": 1,
            "frame": 1,
            "layer": "primary",
            "focus": "page",
            "state": {},
            "nodes": [
                { "key": "1", "id": "grandparent", "role": "Window", "name": "GP", "children": ["2"] },
                { "key": "2", "id": "parent", "role": "Group", "name": "P", "children": ["3"] },
                { "key": "3", "id": "child", "role": "Button", "name": "Go", "children": [] }
            ]
        });
        let raw_without_child = json!({
            "ready": true,
            "surface": 1,
            "frame": 2,
            "layer": "primary",
            "focus": "page",
            "state": {},
            "nodes": [
                { "key": "1", "id": "grandparent", "role": "Window", "name": "GP", "children": ["2"] },
                { "key": "2", "id": "parent", "role": "Group", "name": "P", "children": [] }
            ]
        });

        let nested_target = json!({
            "id": "child",
            "within": { "id": "parent", "within": { "id": "grandparent" } }
        });
        let count_one = json!({ "target": nested_target.clone(), "count": 1 });
        let count_zero = json!({ "target": nested_target.clone(), "count": 0 });

        let exposed_with_child = expose(&raw_with_child, 1, "s.");
        let exposed_without_child = expose(&raw_without_child, 2, "s.");

        for frame in [&raw_with_child, &exposed_with_child] {
            assert!(matches(frame, &count_one).unwrap());
            assert!(!matches(frame, &count_zero).unwrap());
        }
        for frame in [&raw_without_child, &exposed_without_child] {
            assert!(!matches(frame, &count_one).unwrap());
            assert!(matches(frame, &count_zero).unwrap());
        }
    }

    #[test]
    fn validate_selector_rejects_empty_within_string() {
        let err = validate_condition(&json!({
            "target": { "role": "Button", "within": "" }
        }))
        .unwrap_err();
        assert_eq!(err.code, code::BAD_REQUEST);

        let nested_err = validate_condition(&json!({
            "target": { "role": "Button", "within": { "within": "" } }
        }))
        .unwrap_err();
        assert_eq!(nested_err.code, code::BAD_REQUEST);
    }
}
