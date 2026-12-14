//! Inspection of DevTools DOM and layout payloads.

use serde_json::Value;
use std::collections::HashSet;

use super::ViewportInfo;

/// Computes [`ViewportInfo`] from a `DOMSnapshot.captureSnapshot` response.
/// Returns `None` if the snapshot has no layout information.
pub fn compute_viewport_info(
    dom_snapshot: &Value,
    ax_nodes: &[Value],
    scroll_x: f64,
    scroll_y: f64,
    viewport_w: f64,
    viewport_h: f64,
    page_h: f64,
) -> Option<ViewportInfo> {
    let doc = dom_snapshot["documents"].as_array()?.first()?;
    let backend_ids = doc["nodes"]["backendNodeId"].as_array()?;
    let node_indices = doc["layout"]["nodeIndex"].as_array()?;
    let bounds = doc["layout"]["bounds"].as_array()?;
    if node_indices.is_empty() || bounds.is_empty() {
        return None;
    }

    let ax_ids: HashSet<i64> = ax_nodes
        .iter()
        .filter_map(|n| n["backendDOMNodeId"].as_i64())
        .collect();

    let vp_right = scroll_x + viewport_w;
    let vp_bottom = scroll_y + viewport_h;

    let mut visible_nodes = HashSet::new();
    let mut above_nodes = HashSet::new();
    let mut below_nodes = HashSet::new();

    for (idx_val, rect_val) in node_indices.iter().zip(bounds.iter()) {
        let Some(node_idx) = idx_val.as_u64().map(|v| v as usize) else {
            continue;
        };
        let Some(backend_id) = backend_ids.get(node_idx).and_then(Value::as_i64) else {
            continue;
        };
        let Some(rect) = rect_val.as_array() else {
            continue;
        };
        if rect.len() < 4 {
            continue;
        }
        let x = rect[0].as_f64().unwrap_or(0.0);
        let y = rect[1].as_f64().unwrap_or(0.0);
        let w = rect[2].as_f64().unwrap_or(0.0);
        let h = rect[3].as_f64().unwrap_or(0.0);
        if w <= 0.0 || h <= 0.0 {
            continue;
        }

        let intersects = x < vp_right && (x + w) > scroll_x && y < vp_bottom && (y + h) > scroll_y;
        if intersects {
            visible_nodes.insert(backend_id);
        } else if ax_ids.contains(&backend_id) {
            if (y + h) <= scroll_y {
                above_nodes.insert(backend_id);
            } else if y >= vp_bottom {
                below_nodes.insert(backend_id);
            }
        }
    }

    above_nodes.retain(|id| !visible_nodes.contains(id));
    below_nodes.retain(|id| !visible_nodes.contains(id));

    Some(ViewportInfo {
        scroll_y: scroll_y.round() as i64,
        viewport_height: viewport_h.round() as i64,
        page_height: page_h.round() as i64,
        visible_nodes,
        above_count: above_nodes.len(),
        below_count: below_nodes.len(),
    })
}

/// Whether a DOM node, as `DOM.describeNode` or `DOM.getFlattenedDocument`
/// lists it, is a field whose value is a secret: a password, a card's details,
/// or a one-time code.
pub fn is_secret_field(node: &Value) -> bool {
    let is_input = node["nodeName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("input"));
    let is_textarea = node["nodeName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("textarea"));
    if !is_input && !is_textarea {
        return false;
    }
    // Attributes come as a flat list: name, value, name, value.
    let attributes: Vec<&str> = node["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let attribute = |name: &str| {
        attributes
            .chunks(2)
            .find(|pair| pair[0].eq_ignore_ascii_case(name))
            .and_then(|pair| pair.get(1))
            .map(|value| value.to_ascii_lowercase())
    };
    if is_input && attribute("type").as_deref() == Some("password") {
        return true;
    }
    attribute("autocomplete").is_some_and(|fill| {
        fill.split_whitespace().any(|token| {
            token.starts_with("cc-")
                || matches!(token, "one-time-code" | "current-password" | "new-password")
        })
    })
}

fn node_attr<'a>(node: &'a Value, attr_name: &str) -> Option<&'a str> {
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

pub fn find_pierced_node(root: &Value, locator: &str) -> Option<i64> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(attributes: &[&str]) -> Value {
        json!({ "nodeName": "INPUT", "backendNodeId": 7, "attributes": attributes })
    }

    #[test]
    fn passwords_cards_and_codes_are_secret() {
        assert!(is_secret_field(&input(&["type", "password"])));
        assert!(is_secret_field(&input(&[
            "type",
            "text",
            "autocomplete",
            "cc-number"
        ])));
        assert!(is_secret_field(&input(&[
            "autocomplete",
            "section-pay CC-CSC"
        ])));
        assert!(is_secret_field(&input(&["autocomplete", "one-time-code"])));
        assert!(is_secret_field(&input(&[
            "type",
            "text",
            "autocomplete",
            "new-password"
        ])));
    }

    #[test]
    fn other_fields_are_not() {
        assert!(!is_secret_field(&input(&[
            "type",
            "text",
            "autocomplete",
            "email"
        ])));
        assert!(!is_secret_field(&input(&[])));
        // Named like a card field, but not an input.
        let div = json!({ "nodeName": "DIV", "attributes": ["autocomplete", "cc-number"] });
        assert!(!is_secret_field(&div));
    }

    #[test]
    fn a_part_of_the_tree_keeps_only_what_is_under_it() {
        let nodes = vec![
            json!({ "nodeId": "1", "childIds": ["2", "5"], "backendDOMNodeId": 10 }),
            json!({ "nodeId": "2", "parentId": "1", "childIds": ["3"], "backendDOMNodeId": 20 }),
            json!({ "nodeId": "3", "parentId": "2", "childIds": [], "backendDOMNodeId": 30 }),
            json!({ "nodeId": "5", "parentId": "1", "childIds": [], "backendDOMNodeId": 50 }),
        ];
        let part = crate::snapshot::filter_subtree(&nodes, 20);
        let ids: Vec<_> = part
            .iter()
            .map(|node| node["nodeId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["2", "3"]);
        assert!(part[0].get("parentId").is_none());
        assert!(crate::snapshot::filter_subtree(&nodes, 99).is_empty());
    }

    #[test]
    fn viewport_info_partitions_visible_above_and_below() {
        let snap = json!({
            "documents": [{
                "nodes": { "backendNodeId": [10, 20, 30, 40] },
                "layout": {
                    "nodeIndex": [0, 1, 2, 3],
                    "bounds": [
                        [0.0, 50.0, 100.0, 40.0],    // above (y+h = 90 <= 200)
                        [0.0, 250.0, 100.0, 40.0],   // visible (intersects [200, 800])
                        [0.0, 850.0, 100.0, 40.0],   // below (y = 850 >= 800)
                        [0.0, 300.0, 0.0, 0.0]       // zero-sized (ignored)
                    ]
                }
            }]
        });
        let ax_nodes = vec![
            json!({ "backendDOMNodeId": 10 }),
            json!({ "backendDOMNodeId": 20 }),
            json!({ "backendDOMNodeId": 30 }),
            json!({ "backendDOMNodeId": 40 }),
        ];
        let vp = compute_viewport_info(&snap, &ax_nodes, 0.0, 200.0, 1000.0, 600.0, 2000.0)
            .expect("viewport info");
        assert!(vp.visible_nodes.contains(&20));
        assert!(!vp.visible_nodes.contains(&10));
        assert!(!vp.visible_nodes.contains(&30));
        assert!(!vp.visible_nodes.contains(&40));
        assert_eq!(vp.above_count, 1);
        assert_eq!(vp.below_count, 1);
        assert_eq!(vp.scroll_y, 200);
        assert_eq!(vp.viewport_height, 600);
        assert_eq!(vp.page_height, 2000);

        // Empty layout falls back to None.
        let empty = json!({ "documents": [{ "nodes": { "backendNodeId": [] }, "layout": { "nodeIndex": [], "bounds": [] } }] });
        assert!(compute_viewport_info(&empty, &ax_nodes, 0.0, 0.0, 1000.0, 600.0, 600.0).is_none());
    }

    #[test]
    fn find_pierced_node_walks_closed_shadow_roots() {
        let doc_root = json!({
            "nodeType": 9,
            "children": [{
                "nodeType": 1,
                "localName": "div",
                "backendNodeId": 10,
                "attributes": ["id", "host"],
                "shadowRoots": [{
                    "nodeType": 11,
                    "shadowRootType": "closed",
                    "children": [{
                        "nodeType": 1,
                        "localName": "button",
                        "backendNodeId": 42,
                        "attributes": ["id", "secret-btn", "class", "primary action"],
                        "children": [{
                            "nodeType": 3,
                            "nodeValue": "Secret Submit"
                        }]
                    }]
                }]
            }]
        });

        assert_eq!(find_pierced_node(&doc_root, "css:#secret-btn"), Some(42));
        assert_eq!(find_pierced_node(&doc_root, "css:button.primary"), Some(42));
        assert_eq!(
            find_pierced_node(&doc_root, "text=\"Secret Submit\""),
            Some(42)
        );
        assert_eq!(find_pierced_node(&doc_root, "text=secret"), Some(42));
        assert_eq!(find_pierced_node(&doc_root, "css:#missing"), None);
    }

    #[test]
    fn secret_field_check_covers_textarea_autocomplete() {
        let secret_textarea = json!({
            "nodeName": "TEXTAREA",
            "backendNodeId": 99,
            "attributes": ["autocomplete", "one-time-code"]
        });
        assert!(is_secret_field(&secret_textarea));
        let plain_textarea = json!({
            "nodeName": "TEXTAREA",
            "backendNodeId": 100,
            "attributes": ["autocomplete", "street-address"]
        });
        assert!(!is_secret_field(&plain_textarea));
    }
}
