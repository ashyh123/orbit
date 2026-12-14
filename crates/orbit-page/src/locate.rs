//! Semantic element locating, CSS matching, and closed-shadow DOM piercing.

use std::time::Duration;

use serde_json::{json, Value};

use crate::{snapshot::parse_renderer_json, Page, Trouble};

pub(crate) fn node_attr<'a>(node: &'a Value, attr_name: &str) -> Option<&'a str> {
    let attrs = node["attributes"].as_array()?;
    let mut i = 0;
    while i + 1 < attrs.len() {
        if attrs[i]
            .as_str()
            .is_some_and(|k| k.eq_ignore_ascii_case(attr_name))
        {
            return attrs[i + 1].as_str();
        }
        i += 2;
    }
    None
}

fn node_matches_simple_css(node: &Value, selector: &str) -> bool {
    if node["nodeType"].as_i64() != Some(1) {
        return false;
    }
    let sel = selector.trim();
    if sel.is_empty() {
        return false;
    }
    // Support simple selectors: `tag`, `#id`, `.class`, `tag#id`, `tag.class1.class2`.
    let mut tag_part = sel;
    let mut id_part: Option<&str> = None;
    let mut classes: Vec<&str> = Vec::new();

    if let Some((before_id, after_id)) = tag_part.split_once('#') {
        tag_part = before_id;
        let mut split_cls = after_id.split('.');
        id_part = split_cls.next().filter(|s| !s.is_empty());
        classes.extend(split_cls.filter(|s| !s.is_empty()));
    } else if let Some((before_cls, after_cls)) = tag_part.split_once('.') {
        tag_part = before_cls;
        classes.extend(after_cls.split('.').filter(|s| !s.is_empty()));
    }

    if !tag_part.is_empty() && tag_part != "*" {
        let node_name = node["localName"]
            .as_str()
            .or_else(|| node["nodeName"].as_str())
            .unwrap_or_default();
        if !node_name.eq_ignore_ascii_case(tag_part) {
            return false;
        }
    }
    if let Some(expected_id) = id_part {
        if node_attr(node, "id") != Some(expected_id) {
            return false;
        }
    }
    if !classes.is_empty() {
        let Some(class_attr) = node_attr(node, "class") else {
            return false;
        };
        let node_classes: Vec<&str> = class_attr.split_whitespace().collect();
        for cls in classes {
            if !node_classes.contains(&cls) {
                return false;
            }
        }
    }
    true
}

fn collect_node_text(node: &Value, out: &mut String) {
    if node["nodeType"].as_i64() == Some(3) {
        if let Some(val) = node["nodeValue"].as_str() {
            out.push_str(val);
        }
        return;
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            collect_node_text(child, out);
        }
    }
}

enum PiercedQuery<'a> {
    Css(&'a str),
    TextExact(&'a str),
    TextSubstr(String),
}

impl<'a> PiercedQuery<'a> {
    fn parse(locator: &'a str) -> Option<Self> {
        let trimmed = locator.trim();
        if let Some(sel) = trimmed.strip_prefix("css:") {
            return Some(Self::Css(sel.trim()));
        }
        let rest = trimmed.strip_prefix("text=")?.trim();
        let is_quoted = rest.len() >= 2
            && ((rest.starts_with('"') && rest.ends_with('"'))
                || (rest.starts_with('\'') && rest.ends_with('\'')));
        if is_quoted {
            Some(Self::TextExact(&rest[1..rest.len() - 1]))
        } else {
            Some(Self::TextSubstr(rest.to_ascii_lowercase()))
        }
    }

    fn matches_element(&self, node: &Value) -> bool {
        match self {
            Self::Css(sel) => node_matches_simple_css(node, sel),
            Self::TextExact(expected) => {
                let mut text = String::new();
                collect_node_text(node, &mut text);
                text.trim() == *expected
            }
            Self::TextSubstr(needle_lower) => {
                if needle_lower.is_empty() {
                    return false;
                }
                let mut text = String::new();
                collect_node_text(node, &mut text);
                text.to_ascii_lowercase().contains(needle_lower)
            }
        }
    }
}

fn push_pierced_children<'a>(node: &'a Value, stack: &mut Vec<&'a Value>) {
    if let Some(content_doc) = node.get("contentDocument").filter(|v| v.is_object()) {
        stack.push(content_doc);
    }
    if let Some(shadows) = node["shadowRoots"].as_array() {
        stack.extend(shadows.iter().rev());
    }
    if let Some(children) = node["children"].as_array() {
        stack.extend(children.iter().rev());
    }
}

pub(crate) fn find_pierced_node(root: &Value, locator: &str) -> Option<i64> {
    let query = PiercedQuery::parse(locator)?;
    let mut stack: Vec<&Value> = vec![root];
    let mut best_text_match: Option<i64> = None;

    while let Some(node) = stack.pop() {
        if node["nodeType"].as_i64() == Some(1) && query.matches_element(node) {
            if let Some(bid) = node["backendNodeId"].as_i64() {
                if matches!(query, PiercedQuery::Css(_)) {
                    return Some(bid);
                }
                best_text_match = Some(bid);
            }
        }
        push_pierced_children(node, &mut stack);
    }

    best_text_match
}

impl Page {
    /// The first element matching a CSS selector.
    pub(crate) fn find(&self, selector: &str) -> Result<i64, String> {
        let document = self.call("DOM.getDocument", json!({ "depth": 0 }))?;
        let root = document["root"]["nodeId"].as_i64().unwrap_or(0);
        let found = self.call(
            "DOM.querySelector",
            json!({ "nodeId": root, "selector": selector }),
        )?;
        let node = found["nodeId"].as_i64().filter(|node| *node != 0);
        let node = node.ok_or_else(|| format!("Nothing on the page matches `{selector}`."))?;
        let described = self.call("DOM.describeNode", json!({ "nodeId": node }))?;
        described["node"]["backendNodeId"]
            .as_i64()
            .ok_or_else(|| "the element has no id".to_string())
    }

    /// Resolves a semantic locator (`text=...`, `role:...`, `css:...`,
    /// `href:...`) directly in the renderer via `opLocate` (`"locate"`).
    pub fn locate_in_renderer(
        &self,
        bridge: &gpui_cef::RendererBridge,
        locator: &str,
        nth: Option<usize>,
        strict: bool,
    ) -> Result<Value, Trouble> {
        let mut params = json!({
            "locator": locator,
            "strict": strict,
        });
        if let Some(index) = nth {
            params["nth"] = json!(index);
        }
        let params_json = params.to_string();
        let payload = bridge
            .request_frame("", "locate", &params_json, Duration::from_secs(3))
            .map_err(Trouble::Failed)?;
        let mut resp = parse_renderer_json(&payload.bytes)?;
        if resp["ok"].as_bool() == Some(true)
            && !payload.frame_id.is_empty()
            && resp["frame_id"].as_str() == Some("main")
        {
            resp["frame_id"] = json!(payload.frame_id);
        }
        Ok(resp)
    }

    /// Fallback locator for Closed Shadow DOMs using CDP
    /// `DOM.getDocument({ depth: -1, pierce: true })`. Walks `shadowRoots` and
    /// `children` to find a matching `css:` (tag/id/class) or `text=` element
    /// and returns its `backendNodeId`.
    pub fn locate_via_cdp_pierce(&self, locator: &str) -> Result<Option<i64>, Trouble> {
        let _ = self.call("DOM.enable", json!({}));
        let doc = self.call("DOM.getDocument", json!({ "depth": -1, "pierce": true }))?;
        Ok(find_pierced_node(&doc["root"], locator))
    }
}
