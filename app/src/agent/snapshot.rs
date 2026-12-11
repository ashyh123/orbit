//! A page as an agent reads it: a list of its elements, each one that can be
//! acted on with a ref.
//!
//! ```text
//! - heading "Welcome back" [level=1]
//! - textbox "Email" [ref=e1]: emil@example.com
//! - textbox "Password" [ref=e2]: [hidden]
//! - button "Sign in" [ref=e3]
//! ```
//!
//! It is built from Chromium's accessibility tree
//! (`Accessibility.getFullAXTree`), in the format agent-browser uses, so an
//! agent that knows that loop knows this one. The tree is read here and
//! nothing else is asked of the page: which fields to keep the value of is
//! the caller's to say, since only the DOM knows a field's `autocomplete`.
//! Refs name elements by their DOM node (`backendDOMNodeId`), which is what
//! clicking one needs.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

fn null_as_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(
    d: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn deserialize_checked<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    match Option::<Value>::deserialize(d)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(b.to_string())),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(other) => Ok(Some(other.to_string())),
    }
}

/// Roles an agent can act on. Each gets a ref.
const INTERACTIVE: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "option",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "treeitem",
    "DisclosureTriangle",
    "ColorWell",
];

/// Roles worth showing in a full snapshot, for what they say about the page.
const CONTENT: &[&str] = &[
    "heading",
    "paragraph",
    "listitem",
    "article",
    "region",
    "main",
    "navigation",
    "banner",
    "contentinfo",
    "complementary",
    "form",
    "dialog",
    "alertdialog",
    "alert",
    "status",
    "image",
    "img",
    "cell",
    "columnheader",
    "rowheader",
];

/// Roles whose value is worth showing after the name.
const HAS_VALUE: &[&str] = &["textbox", "searchbox", "combobox", "slider", "spinbutton"];

/// Wrappers that say nothing: their children are shown in their place.
const SILENT: &[&str] = &[
    "RootWebArea",
    "WebArea",
    "generic",
    "none",
    "presentation",
    "InlineTextBox",
    "LineBreak",
    "group",
    "Section",
];

/// Names longer than this are cut, so one long label doesn't crowd out the
/// rest of the page.
const MAX_NAME: usize = 200;

/// Tighter name limit used in `compact` mode.
const MAX_NAME_COMPACT: usize = 120;

/// Minimum consecutive occurrences required to fold a repeating role pattern.
const MIN_FOLD_RUN: usize = 5;

/// Number of leading occurrences kept when folding a repeating run.
const FOLD_KEEP_HEAD: usize = 3;

/// Number of trailing occurrences kept when folding a repeating run.
const FOLD_KEEP_TAIL: usize = 1;

/// Maximum number of child iframes included in a single snapshot.
const MAX_IFRAMES: usize = 32;

/// Maximum recursive traversal depth when walking an accessibility tree.
const MAX_AX_WALK_DEPTH: usize = 256;

/// Which part of the page a snapshot covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Scope {
    #[default]
    Viewport,
    Full,
    Subtree,
}

/// Viewport geometry and visibility set for viewport-scoped snapshots.
#[derive(Debug, Clone, Default)]
pub struct ViewportInfo {
    pub scroll_y: i64,
    pub viewport_height: i64,
    pub page_height: i64,
    pub visible_nodes: HashSet<i64>,
    pub above_count: usize,
    pub below_count: usize,
}

/// What an agent needs to act on a ref.
#[derive(Debug, Clone, PartialEq)]
pub struct Ref {
    /// `e1`, `e2`…
    pub id: String,
    /// The element, for `DOM.getContentQuads` and the like.
    pub node: i64,
    pub role: String,
    pub name: String,
    /// Child frame CDP session id when the ref comes from an iframe, or `None` for the main frame.
    pub session_id: Option<String>,
    /// Renderer-side `(frame_id, node_id)` when extracted via `RendererBridge`, or `None` for CDP refs.
    pub renderer_ref: Option<(String, u32)>,
    /// Viewport offset `(x, y)` of the containing iframe relative to the main frame (`(0.0, 0.0)` for main frame / CDP refs).
    pub frame_offset: (f64, f64),
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Only what can be acted on. Otherwise headings, text and landmarks too.
    pub interactive: bool,
    /// At most this many refs.
    pub max_refs: usize,
    /// At most this many bytes of text.
    pub max_bytes: usize,
    /// Tighter name truncation (`MAX_NAME_COMPACT = 120`).
    pub compact: bool,
    /// Fold consecutive runs that repeat role and name (numbers aside).
    pub fold_lists: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            interactive: true,
            max_refs: 400,
            max_bytes: 64 * 1024,
            compact: false,
            fold_lists: false,
        }
    }
}

/// The page as text, and what its refs stand for.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub text: String,
    pub refs: Vec<Ref>,
    /// Elements left out for space.
    pub left_out: usize,
    /// Number of repeating items folded by list folding.
    pub folded: usize,
}

/// One DOM/accessibility node extracted in-process by `agent_renderer.js`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RendererNode {
    #[serde(deserialize_with = "null_as_default")]
    pub id: u32,
    #[serde(deserialize_with = "null_as_default")]
    pub role: String,
    #[serde(deserialize_with = "null_as_default")]
    pub name: String,
    pub value: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub hidden: bool,
    pub level: Option<i64>,
    #[serde(deserialize_with = "deserialize_checked")]
    pub checked: Option<String>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    #[serde(deserialize_with = "null_as_default")]
    pub disabled: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub required: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub interactive: bool,
    /// A link's address as the page wrote it.
    pub url: Option<String>,
}

/// Geometry of a visible `<iframe>` element reported by the main frame extractor.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RendererIframe {
    #[serde(deserialize_with = "null_as_default")]
    pub src: String,
    #[serde(deserialize_with = "null_as_default")]
    pub x: f64,
    #[serde(deserialize_with = "null_as_default")]
    pub y: f64,
    #[allow(dead_code)]
    #[serde(deserialize_with = "null_as_default")]
    pub w: f64,
    #[allow(dead_code)]
    #[serde(deserialize_with = "null_as_default")]
    pub h: f64,
}

/// JSON response payload for the renderer `"extract"` operation.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RendererExtract {
    #[serde(deserialize_with = "null_as_default")]
    pub ok: bool,
    #[allow(dead_code)]
    #[serde(deserialize_with = "null_as_default")]
    pub gone: bool,
    pub error: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(deserialize_with = "null_as_default")]
    pub url: String,
    #[serde(deserialize_with = "null_as_default")]
    pub scroll_y: i64,
    #[serde(deserialize_with = "null_as_default")]
    pub viewport_h: i64,
    #[serde(deserialize_with = "null_as_default")]
    pub page_h: i64,
    #[serde(deserialize_with = "null_as_default")]
    pub above_count: usize,
    #[serde(deserialize_with = "null_as_default")]
    pub below_count: usize,
    #[serde(deserialize_with = "null_as_default")]
    pub nodes: Vec<RendererNode>,
    #[serde(deserialize_with = "null_as_default")]
    pub iframes: Vec<RendererIframe>,
    #[serde(deserialize_with = "null_as_default")]
    pub webmcp: Vec<String>,
}

impl RendererExtract {
    /// Decodes a UTF-8 JSON byte slice returned by `RendererBridge`.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("invalid renderer extract JSON: {e}"))
    }

    /// Decodes a parsed [`serde_json::Value`] into a [`RendererExtract`].
    pub fn from_value(v: &Value) -> Self {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }
}

/// Decoded per-frame extraction payload passed to
/// [`build_from_renderer_with_options`].
#[derive(Debug, Clone)]
pub struct RendererFrameInput {
    pub frame_id: String,
    pub is_main: bool,
    pub url: String,
    pub data: RendererExtract,
}

/// What an interactive snapshot says when nothing can be acted on and the
/// page may not have finished loading. Builders emit this; callers that know
/// the page is loaded swap it via [`note_load_state`].
const NOTHING_YET_NOTE: &str = "(Nothing on this page can be clicked or typed in yet. \
     It may still be loading; `wait` for it, or take a snapshot with interactive set to false.)\n";

/// What an interactive snapshot says when a fully loaded page has nothing to
/// act on (a JSON or plain-text response, an article with no links).
const NOTHING_INTERACTIVE_NOTE: &str = "(Nothing on this page can be clicked or typed in. \
     Take a snapshot with interactive set to false, or use `read`, to see its content.)\n";

/// The text of a snapshot that found nothing to show.
fn empty_page_note(interactive: bool) -> &'static str {
    if interactive {
        NOTHING_YET_NOTE
    } else {
        "(The page is empty.)\n"
    }
}

/// Words an empty interactive snapshot by whether the page is still loading:
/// only a loading page is told it may fill in later.
pub fn note_load_state(snap: &mut Snapshot, still_loading: bool) {
    if !still_loading && snap.text == NOTHING_YET_NOTE {
        snap.text = NOTHING_INTERACTIVE_NOTE.to_string();
    }
}

/// Matches a child frame's URL against the main frame's `iframes` geometry list
/// to compute the `(x, y)` viewport offset for pointer actions.
fn match_iframe_offset(iframes: &[RendererIframe], child_url: &str) -> (f64, f64) {
    if child_url.is_empty() {
        return (0.0, 0.0);
    }
    if let Some(found) = iframes
        .iter()
        .find(|f| !f.src.is_empty() && f.src == child_url)
    {
        return (found.x, found.y);
    }
    if let Some(found) = iframes
        .iter()
        .find(|f| !f.src.is_empty() && (child_url.ends_with(&f.src) || f.src.ends_with(child_url)))
    {
        return (found.x, found.y);
    }
    (0.0, 0.0)
}

enum PendingRef {
    Renderer {
        frame_id: String,
        node_id: u32,
        frame_offset: (f64, f64),
    },
    Cdp {
        node: i64,
    },
}

struct PendingItem {
    role: String,
    depth: usize,
    name: String,
    attributes: Vec<String>,
    value_suffix: Option<String>,
    ref_spec: Option<PendingRef>,
    fold_protected: bool,
}

fn renderer_node_fold_protected(node: &RendererNode) -> bool {
    node.required
        || node.disabled
        || node.selected == Some(true)
        || node.checked.as_deref().is_some_and(|s| s != "false")
        || node.expanded.is_some()
        || node.value.as_deref().is_some_and(|v| !v.is_empty())
}

/// A name with every run of digits collapsed, so "3 comments" and
/// "41 comments" read the same but two headlines do not.
fn name_template(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut in_digits = false;
    for c in name.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('#');
            }
            in_digits = true;
        } else {
            out.push(c);
            in_digits = false;
        }
    }
    out
}

/// Two items repeat each other when nothing but numbers tells them apart.
/// Folding hides the middle of a run, so a run whose names differ (a feed of
/// headlines, a nav bar) would hide what the agent came to act on.
fn items_repeat(a: &PendingItem, b: &PendingItem) -> bool {
    a.role == b.role && a.depth == b.depth && name_template(&a.name) == name_template(&b.name)
}

fn detect_fold_run(items: &[PendingItem], start: usize) -> Option<(usize, usize)> {
    let remaining = items.len() - start;
    for stride in 1..=4 {
        if remaining < MIN_FOLD_RUN * stride {
            continue;
        }
        let mut count = 1;
        while start + (count + 1) * stride <= items.len() {
            let matches = (0..stride)
                .all(|k| items_repeat(&items[start + k], &items[start + count * stride + k]));
            if !matches {
                break;
            }
            count += 1;
        }
        if count >= MIN_FOLD_RUN {
            return Some((stride, count));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn emit_single_item(
    item: &PendingItem,
    options: Options,
    prev_renderer: Option<&HashMap<(String, u32), String>>,
    prev_cdp: Option<&HashMap<i64, String>>,
    next_id: &mut usize,
    text: &mut String,
    refs: &mut Vec<Ref>,
    left_out: &mut usize,
) -> bool {
    let will_have_ref = item.ref_spec.is_some();
    if text.len() >= options.max_bytes || (will_have_ref && refs.len() >= options.max_refs) {
        *left_out += 1;
        return false;
    }

    let shown_role = if item.role == "StaticText" {
        "text"
    } else {
        item.role.as_str()
    };
    let mut line = format!("{}- {shown_role}", "  ".repeat(item.depth));
    if !item.name.is_empty() {
        line.push(' ');
        line.push_str(&serde_json::to_string(&item.name).unwrap_or_default());
    }

    let mut attributes = item.attributes.clone();
    let mut allocated_fresh = false;
    let pending_ref = match &item.ref_spec {
        Some(PendingRef::Renderer {
            frame_id,
            node_id,
            frame_offset,
        }) => {
            let key = (frame_id.clone(), *node_id);
            let id = if let Some(existing) = prev_renderer.and_then(|map| map.get(&key)) {
                existing.clone()
            } else {
                allocated_fresh = true;
                format!("e{}", *next_id)
            };
            attributes.push(format!("ref={id}"));
            Some(Ref {
                id,
                node: *node_id as i64,
                role: item.role.clone(),
                name: item.name.clone(),
                session_id: None,
                renderer_ref: Some(key),
                frame_offset: *frame_offset,
            })
        }
        Some(PendingRef::Cdp { node }) => {
            let id = if let Some(existing) = prev_cdp.and_then(|map| map.get(node)) {
                existing.clone()
            } else {
                allocated_fresh = true;
                format!("e{}", *next_id)
            };
            attributes.push(format!("ref={id}"));
            Some(Ref {
                id,
                node: *node,
                role: item.role.clone(),
                name: item.name.clone(),
                session_id: None,
                renderer_ref: None,
                frame_offset: (0.0, 0.0),
            })
        }
        None => None,
    };

    if !attributes.is_empty() {
        line.push_str(&format!(" [{}]", attributes.join(", ")));
    }
    if let Some(ref suffix) = item.value_suffix {
        line.push_str(suffix);
    }
    line.push('\n');

    if text.len() + line.len() > options.max_bytes {
        *left_out += 1;
        return false;
    }

    if allocated_fresh {
        *next_id += 1;
    }
    if let Some(r) = pending_ref {
        refs.push(r);
    }
    text.push_str(&line);
    true
}

fn emit_items(
    items: &[PendingItem],
    options: Options,
    prev_renderer: Option<&HashMap<(String, u32), String>>,
    prev_cdp: Option<&HashMap<i64, String>>,
    next_id: &mut usize,
) -> (String, Vec<Ref>, usize, usize) {
    let mut text = String::new();
    let mut refs = Vec::new();
    let mut left_out = 0usize;
    let mut folded = 0usize;

    let mut i = 0usize;
    while i < items.len() {
        if options.fold_lists {
            if let Some((stride, count)) = detect_fold_run(items, i) {
                let fold_indent = "  ".repeat(items[i].depth);
                let pattern = (0..stride)
                    .map(|k| items[i + k].role.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");

                // Keep first FOLD_KEEP_HEAD occurrences.
                for occ in 0..FOLD_KEEP_HEAD {
                    for k in 0..stride {
                        emit_single_item(
                            &items[i + occ * stride + k],
                            options,
                            prev_renderer,
                            prev_cdp,
                            next_id,
                            &mut text,
                            &mut refs,
                            &mut left_out,
                        );
                    }
                }

                // Fold middle occurrences unless protected.
                let mut pending_fold = 0usize;
                for occ in FOLD_KEEP_HEAD..(count - FOLD_KEEP_TAIL) {
                    let slice = &items[i + occ * stride..i + (occ + 1) * stride];
                    if slice.iter().any(|item| item.fold_protected) {
                        if pending_fold > 0 {
                            let summary = format!(
                                "{fold_indent}[… +{pending_fold} similar items folded ({pattern}); use selector, root, or fold_lists=false to expand]\n"
                            );
                            if text.len() + summary.len() <= options.max_bytes {
                                text.push_str(&summary);
                            }
                            folded += pending_fold;
                            pending_fold = 0;
                        }
                        for item in slice {
                            emit_single_item(
                                item,
                                options,
                                prev_renderer,
                                prev_cdp,
                                next_id,
                                &mut text,
                                &mut refs,
                                &mut left_out,
                            );
                        }
                    } else {
                        pending_fold += 1;
                    }
                }
                if pending_fold > 0 {
                    let summary = format!(
                        "{fold_indent}[… +{pending_fold} similar items folded ({pattern}); use selector, root, or fold_lists=false to expand]\n"
                    );
                    if text.len() + summary.len() <= options.max_bytes {
                        text.push_str(&summary);
                    }
                    folded += pending_fold;
                }

                // Keep last FOLD_KEEP_TAIL occurrence.
                for occ in (count - FOLD_KEEP_TAIL)..count {
                    for k in 0..stride {
                        emit_single_item(
                            &items[i + occ * stride + k],
                            options,
                            prev_renderer,
                            prev_cdp,
                            next_id,
                            &mut text,
                            &mut refs,
                            &mut left_out,
                        );
                    }
                }

                i += count * stride;
                continue;
            }
        }

        emit_single_item(
            &items[i],
            options,
            prev_renderer,
            prev_cdp,
            next_id,
            &mut text,
            &mut refs,
            &mut left_out,
        );
        i += 1;
    }

    (text, refs, left_out, folded)
}

fn append_snapshot_footer(
    text: &mut String,
    max_bytes: usize,
    left_out: usize,
    above: Option<(usize, i64)>,
    below: Option<(usize, i64, i64, i64)>,
) {
    let mut push_if_fits = |note: String| {
        if text.len() + note.len() <= max_bytes {
            text.push_str(&note);
        }
    };
    if left_out > 0 {
        push_if_fits(format!(
            "… and {left_out} more elements, left out for space. Snapshot part of the page with `selector`.\n"
        ));
    }
    if let Some((count, scroll_y)) = above {
        push_if_fits(format!(
            "[more content above viewport: {count} elements, scrollY={scroll_y}px]\n"
        ));
    }
    if let Some((count, scroll_y, viewport_h, page_h)) = below {
        push_if_fits(format!(
            "[more content below viewport: {count} elements, scrollY={scroll_y}px, viewport {viewport_h}px / page {page_h}px]\n"
        ));
    }
}

/// Builds a [`Snapshot`] from renderer-extracted frame payloads using full
/// [`Options`] (including `compact`, `fold_lists`, and `max_bytes`).
pub fn build_from_renderer_with_options(
    frames: &[RendererFrameInput],
    options: Options,
    prev_key_to_ref: Option<&HashMap<(String, u32), String>>,
    next_ref_start: usize,
) -> (Snapshot, usize) {
    let max_name = if options.compact {
        MAX_NAME_COMPACT
    } else {
        MAX_NAME
    };
    let max_reused = prev_key_to_ref
        .map(|map| {
            frames
                .iter()
                .filter(|f| f.data.ok)
                .flat_map(|f| {
                    f.data
                        .nodes
                        .iter()
                        .filter_map(move |n| map.get(&(f.frame_id.clone(), n.id)))
                })
                .filter_map(|ref_id| ref_id.strip_prefix('e')?.parse::<usize>().ok())
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let mut next_id = next_ref_start.max(max_reused + 1);

    let main_idx = frames.iter().position(|f| f.is_main).unwrap_or(0);

    let render_frame = |frame: &RendererFrameInput,
                        frame_offset: (f64, f64),
                        depth: usize,
                        frame_options: Options,
                        next_id: &mut usize|
     -> (String, Vec<Ref>, usize, usize) {
        let mut items = Vec::new();
        for node in &frame.data.nodes {
            if frame_options.interactive && !node.interactive {
                continue;
            }
            let name = clean_with_limit(&node.name, max_name);
            let mut attributes = Vec::new();
            if let Some(level) = node.level {
                attributes.push(format!("level={level}"));
            }
            if let Some(ref state) = node.checked {
                if state != "false" {
                    attributes.push(format!("checked={state}"));
                }
            }
            if let Some(expanded) = node.expanded {
                attributes.push(format!("expanded={expanded}"));
            }
            if node.selected == Some(true) {
                attributes.push("selected".to_string());
            }
            if node.disabled {
                attributes.push("disabled".to_string());
            }
            if node.required {
                attributes.push("required".to_string());
            }
            if let Some(url) = node.url.as_deref().filter(|u| !u.is_empty()) {
                attributes.push(format!("url={}", clean_with_limit(url, max_name)));
            }
            let value_suffix = if HAS_VALUE.contains(&node.role.as_str()) {
                if node.hidden {
                    Some(": [hidden]".to_string())
                } else if let Some(ref raw_val) = node.value {
                    let value = clean_with_limit(raw_val, max_name);
                    if !value.is_empty() && value != name {
                        Some(format!(": {value}"))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let ref_spec = if node.interactive {
                Some(PendingRef::Renderer {
                    frame_id: frame.frame_id.clone(),
                    node_id: node.id,
                    frame_offset,
                })
            } else {
                None
            };
            items.push(PendingItem {
                role: node.role.clone(),
                depth,
                name,
                attributes,
                value_suffix,
                ref_spec,
                fold_protected: renderer_node_fold_protected(node),
            });
        }
        emit_items(&items, frame_options, prev_key_to_ref, None, next_id)
    };

    let (mut text, mut refs, mut left_out, mut folded) = if let Some(main) = frames.get(main_idx) {
        if !main.data.ok {
            (String::new(), Vec::new(), 0, 0)
        } else {
            let webmcp_prefix = if main.data.webmcp.is_empty() {
                String::new()
            } else {
                format!("[webmcp: {}]\n", main.data.webmcp.join(", "))
            };
            let main_options = if webmcp_prefix.is_empty() {
                options
            } else {
                Options {
                    max_bytes: options.max_bytes.saturating_sub(webmcp_prefix.len()),
                    ..options
                }
            };
            let (mut main_text, main_refs, main_left_out, main_folded) =
                render_frame(main, (0.0, 0.0), 0, main_options, &mut next_id);
            if !webmcp_prefix.is_empty()
                && webmcp_prefix.len() + main_text.len() <= options.max_bytes
            {
                main_text.insert_str(0, &webmcp_prefix);
            }
            append_snapshot_footer(
                &mut main_text,
                options.max_bytes,
                main_left_out,
                (main.data.above_count > 0).then_some((main.data.above_count, main.data.scroll_y)),
                (main.data.below_count > 0).then_some((
                    main.data.below_count,
                    main.data.scroll_y,
                    main.data.viewport_h,
                    main.data.page_h,
                )),
            );
            (main_text, main_refs, main_left_out, main_folded)
        }
    } else {
        (String::new(), Vec::new(), 0, 0)
    };

    let main_iframes: &[RendererIframe] = frames
        .get(main_idx)
        .filter(|m| m.data.ok)
        .map(|m| m.data.iframes.as_slice())
        .unwrap_or(&[]);

    let mut child_frames_included = 0usize;
    for (idx, child) in frames.iter().enumerate() {
        if idx == main_idx || !child.data.ok {
            continue;
        }
        let candidate_count = child
            .data
            .nodes
            .iter()
            .filter(|n| !options.interactive || n.interactive)
            .count();
        if candidate_count == 0 {
            continue;
        }
        if child_frames_included >= MAX_IFRAMES {
            left_out += candidate_count;
            continue;
        }
        let child_url = if !child.url.is_empty() {
            child.url.as_str()
        } else {
            child.data.url.as_str()
        };
        let label = if !child_url.is_empty() {
            child_url
        } else {
            child.data.title.as_str()
        };
        let header = format!("\n- iframe \"{label}\"\n");
        let remaining_bytes = options.max_bytes.saturating_sub(text.len());
        let remaining_refs = options.max_refs.saturating_sub(refs.len());
        if remaining_bytes <= header.len() || (options.interactive && remaining_refs == 0) {
            left_out += candidate_count;
            continue;
        }
        let offset = match_iframe_offset(main_iframes, child_url);
        let child_options = Options {
            max_bytes: remaining_bytes - header.len(),
            max_refs: remaining_refs,
            ..options
        };
        // Render child items at depth=1 so the 2-space indent is already
        // accounted for in `child_options.max_bytes` before refs are allocated,
        // preventing phantom refs for truncated or dropped iframe lines.
        let (child_text, child_refs, child_left_out, child_folded) =
            render_frame(child, offset, 1, child_options, &mut next_id);
        if child_text.is_empty() {
            left_out += child_left_out;
            folded += child_folded;
            continue;
        }
        text.push_str(&header);
        text.push_str(&child_text);
        refs.extend(child_refs);
        left_out += child_left_out;
        folded += child_folded;
        child_frames_included += 1;
    }

    if text.is_empty() {
        text = empty_page_note(options.interactive).to_string();
    }

    (
        Snapshot {
            text,
            refs,
            left_out,
            folded,
        },
        next_id,
    )
}

struct Node<'a> {
    raw: &'a Value,
    children: Vec<&'a str>,
}

/// Builds a snapshot from `nodes`, reusing prior `eK` ref ids from
/// `prev_node_to_ref` for matching `backendDOMNodeId`s and assigning fresh ids
/// starting from `next_ref_start.max(max_reused + 1)` to new elements.
/// Returns the built [`Snapshot`] along with the next unused numeric ref id.
pub fn build_with_refs(
    nodes: &[Value],
    hidden: &HashSet<i64>,
    options: Options,
    viewport: Option<&ViewportInfo>,
    prev_node_to_ref: Option<&HashMap<i64, String>>,
    next_ref_start: usize,
) -> (Snapshot, usize) {
    let by_id: HashMap<&str, Node> = nodes
        .iter()
        .filter_map(|raw| {
            let id = raw.get("nodeId")?.as_str()?;
            let children = raw
                .get("childIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            Some((id, Node { raw, children }))
        })
        .collect();
    let max_reused = prev_node_to_ref
        .map(|map| {
            nodes
                .iter()
                .filter_map(|raw| raw.get("backendDOMNodeId").and_then(Value::as_i64))
                .filter_map(|dom_id| map.get(&dom_id))
                .filter_map(|ref_id| ref_id.strip_prefix('e')?.parse::<usize>().ok())
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let mut builder = Builder {
        by_id: &by_id,
        hidden,
        options,
        viewport,
        max_name: if options.compact {
            MAX_NAME_COMPACT
        } else {
            MAX_NAME
        },
        items: Vec::new(),
        seen: HashSet::new(),
    };
    // The root is the node no other node names as a child; Chromium sends it
    // first.
    let root = nodes
        .iter()
        .find(|node| node.get("parentId").is_none())
        .or_else(|| nodes.first())
        .and_then(|node| node.get("nodeId")?.as_str());
    if let Some(root) = root {
        builder.walk(root, 0, 0, false, None);
    }
    let mut next_id = next_ref_start.max(max_reused + 1);
    let (mut text, refs, left_out, folded) = emit_items(
        &builder.items,
        options,
        None,
        prev_node_to_ref,
        &mut next_id,
    );
    append_snapshot_footer(
        &mut text,
        options.max_bytes,
        left_out,
        viewport
            .filter(|vp| vp.above_count > 0 || vp.scroll_y > 0)
            .map(|vp| (vp.above_count, vp.scroll_y)),
        viewport
            .filter(|vp| {
                vp.below_count > 0
                    || (vp.page_height > 0 && vp.scroll_y + vp.viewport_height < vp.page_height)
            })
            .map(|vp| {
                (
                    vp.below_count,
                    vp.scroll_y,
                    vp.viewport_height,
                    vp.page_height,
                )
            }),
    );
    if text.is_empty() {
        text = empty_page_note(options.interactive).to_string();
    }
    (
        Snapshot {
            text,
            refs,
            left_out,
            folded,
        },
        next_id,
    )
}

/// Computes a compact line diff between two snapshot texts.
#[allow(dead_code)]
pub fn diff_snapshots(prev_text: &str, curr_text: &str) -> String {
    let prev_lines: Vec<&str> = prev_text.lines().collect();
    let curr_lines: Vec<&str> = curr_text.lines().collect();
    let n = prev_lines.len();
    let m = curr_lines.len();

    let mut added: usize = 0;
    let mut removed: usize = 0;
    let mut unchanged: usize = 0;
    let mut delta = String::new();

    if n.saturating_mul(m) <= 2_000_000 {
        let cols = m + 1;
        let mut dp = vec![0u32; (n + 1) * cols];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * cols + j] = if prev_lines[i] == curr_lines[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let mut i = 0;
        let mut j = 0;
        while i < n && j < m {
            if prev_lines[i] == curr_lines[j] {
                unchanged += 1;
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                removed += 1;
                delta.push_str("- ");
                delta.push_str(prev_lines[i]);
                delta.push('\n');
                i += 1;
            } else {
                added += 1;
                delta.push_str("+ ");
                delta.push_str(curr_lines[j]);
                delta.push('\n');
                j += 1;
            }
        }
        while i < n {
            removed += 1;
            delta.push_str("- ");
            delta.push_str(prev_lines[i]);
            delta.push('\n');
            i += 1;
        }
        while j < m {
            added += 1;
            delta.push_str("+ ");
            delta.push_str(curr_lines[j]);
            delta.push('\n');
            j += 1;
        }
    } else {
        let mut curr_counts: HashMap<&str, usize> = HashMap::new();
        for &line in &curr_lines {
            *curr_counts.entry(line).or_insert(0) += 1;
        }
        let mut prev_counts: HashMap<&str, usize> = HashMap::new();
        for &line in &prev_lines {
            *prev_counts.entry(line).or_insert(0) += 1;
        }
        for &line in &prev_lines {
            if let Some(c) = curr_counts.get_mut(line) {
                if *c > 0 {
                    *c -= 1;
                    unchanged += 1;
                    continue;
                }
            }
            removed += 1;
            delta.push_str("- ");
            delta.push_str(line);
            delta.push('\n');
        }
        for &line in &curr_lines {
            if let Some(c) = prev_counts.get_mut(line) {
                if *c > 0 {
                    *c -= 1;
                    continue;
                }
            }
            added += 1;
            delta.push_str("+ ");
            delta.push_str(line);
            delta.push('\n');
        }
    }

    if added == 0 && removed == 0 {
        return "(no changes since last snapshot)\n".to_string();
    }
    format!("[diff: +{added} added, -{removed} removed, {unchanged} unchanged]\n{delta}")
}

fn is_empty_or_placeholder(snap: &Snapshot) -> bool {
    if !snap.refs.is_empty() {
        return false;
    }
    let trimmed = snap.text.trim();
    trimmed.is_empty()
        || trimmed.starts_with("(Nothing on this page")
        || trimmed == "(The page is empty.)"
}

/// Merges child iframe snapshots into `main`, skipping empty/placeholder frames,
/// indenting child lines under `- iframe "<label>"`, and tagging each child ref
/// with its `child_session_id`.
#[allow(dead_code)]
pub fn merge_frame_snapshots(
    mut main: Snapshot,
    frames: Vec<(String, String, Snapshot)>,
) -> Snapshot {
    let mut merged_frames = 0usize;
    for (frame_label, child_session_id, mut frame_snapshot) in frames {
        if is_empty_or_placeholder(&frame_snapshot) {
            continue;
        }
        if merged_frames >= MAX_IFRAMES {
            main.left_out += frame_snapshot.refs.len().max(1) + frame_snapshot.left_out;
            continue;
        }
        main.text
            .push_str(&format!("\n- iframe \"{frame_label}\"\n"));
        for line in frame_snapshot.text.lines() {
            if !line.is_empty() {
                main.text.push_str("  ");
                main.text.push_str(line);
                main.text.push('\n');
            }
        }
        for r in &mut frame_snapshot.refs {
            r.session_id = if child_session_id.is_empty() {
                None
            } else {
                Some(child_session_id.clone())
            };
        }
        main.refs.extend(frame_snapshot.refs);
        main.left_out += frame_snapshot.left_out;
        main.folded += frame_snapshot.folded;
        merged_frames += 1;
    }
    main
}

/// Extracts the accessibility subtree rooted at the node with
/// `backendDOMNodeId == root_backend_id` in O(N) time, removing `"parentId"`
/// from the new root node.
pub fn filter_subtree(nodes: &[Value], root_backend_id: i64) -> Vec<Value> {
    let Some(top) = nodes
        .iter()
        .find(|node| node.get("backendDOMNodeId").and_then(Value::as_i64) == Some(root_backend_id))
    else {
        return Vec::new();
    };
    let Some(root_id) = top.get("nodeId").and_then(Value::as_str) else {
        return Vec::new();
    };
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|node| Some((node.get("nodeId")?.as_str()?, node)))
        .collect();
    let mut kept = Vec::new();
    let mut wanted: Vec<&str> = vec![root_id];
    let mut seen: HashSet<&str> = HashSet::new();
    while let Some(id) = wanted.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(&node) = by_id.get(id) else {
            continue;
        };
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            wanted.extend(children.iter().filter_map(Value::as_str));
        }
        let mut cloned = node.clone();
        if kept.is_empty() {
            if let Some(obj) = cloned.as_object_mut() {
                obj.remove("parentId");
            }
        }
        kept.push(cloned);
    }
    kept
}

struct Builder<'a> {
    by_id: &'a HashMap<&'a str, Node<'a>>,
    hidden: &'a HashSet<i64>,
    options: Options,
    viewport: Option<&'a ViewportInfo>,
    max_name: usize,
    items: Vec<PendingItem>,
    /// Guards against a tree that loops back on itself.
    seen: HashSet<&'a str>,
}

impl<'a> Builder<'a> {
    fn walk(
        &mut self,
        id: &'a str,
        depth: usize,
        walk_depth: usize,
        parent_visible: bool,
        parent_emitted_name: Option<&str>,
    ) {
        if walk_depth >= MAX_AX_WALK_DEPTH || !self.seen.insert(id) {
            return;
        }
        let Some(node) = self.by_id.get(id) else {
            return;
        };
        let raw = node.raw;
        let role = string_value(raw.get("role"));
        let ignored = raw.get("ignored").and_then(Value::as_bool).unwrap_or(false);
        let node_visible = match self.viewport {
            None => true,
            Some(vp) => match raw.get("backendDOMNodeId").and_then(Value::as_i64) {
                Some(dom_id) => vp.visible_nodes.contains(&dom_id),
                None => parent_visible,
            },
        };
        let node_name = clean_with_limit(&string_value(raw.get("name")), self.max_name);
        let duplicate_static_text = role == "StaticText"
            && !node_name.is_empty()
            && parent_emitted_name == Some(node_name.as_str());
        let shown =
            !ignored && node_visible && !duplicate_static_text && self.show(raw, &role, &node_name);
        let child_depth = if shown && !self.options.interactive {
            depth + 1
        } else {
            depth
        };
        let emitted = if shown {
            self.push_item(raw, &role, &node_name, depth);
            true
        } else {
            false
        };
        let next_parent_name = if emitted && !node_name.is_empty() {
            Some(node_name.as_str())
        } else {
            None
        };
        // `StaticText` holds its words as `InlineTextBox` children, which
        // would only repeat it. A field whose value is hidden holds that
        // value as text of its own, so nothing inside it is shown.
        if role != "StaticText" && !self.is_hidden(raw) {
            for child in &node.children {
                self.walk(
                    child,
                    child_depth,
                    walk_depth + 1,
                    node_visible,
                    next_parent_name,
                );
            }
        }
    }

    /// Whether the element's value is kept from agents: the caller said so,
    /// or Chromium says it is a password.
    fn is_hidden(&self, raw: &Value) -> bool {
        let node = raw.get("backendDOMNodeId").and_then(Value::as_i64);
        node.is_some_and(|node| self.hidden.contains(&node))
            || prop_bool(raw, "protected") == Some(true)
    }

    fn show(&self, raw: &Value, role: &str, node_name: &str) -> bool {
        if acts(raw, role) {
            return true;
        }
        if self.options.interactive || SILENT.contains(&role) {
            return false;
        }
        let named = !node_name.is_empty();
        match role {
            "StaticText" => named,
            "image" | "img" => named,
            _ => CONTENT.contains(&role) && (named || role != "paragraph"),
        }
    }

    fn push_item(&mut self, raw: &Value, role: &str, name: &str, depth: usize) {
        let will_have_ref = acts(raw, role);
        let mut attributes = Vec::new();
        if let Some(level) = prop_i64(raw, "level") {
            attributes.push(format!("level={level}"));
        }
        for (property, shown_as) in [("checked", "checked"), ("pressed", "pressed")] {
            if let Some(state) = prop_str(raw, property) {
                if state != "false" {
                    attributes.push(format!("{shown_as}={state}"));
                }
            } else if prop_bool(raw, property) == Some(true) {
                attributes.push(shown_as.to_string());
            }
        }
        if let Some(expanded) = prop_bool(raw, "expanded") {
            attributes.push(format!("expanded={expanded}"));
        }
        for flag in ["selected", "disabled", "required", "focused"] {
            if prop_bool(raw, flag) == Some(true) {
                attributes.push(flag.to_string());
            }
        }
        let node = raw.get("backendDOMNodeId").and_then(Value::as_i64);
        let ref_spec = match (will_have_ref, node) {
            (true, Some(node)) => Some(PendingRef::Cdp { node }),
            _ => None,
        };
        let mut has_non_empty_value = false;
        let value_suffix = if HAS_VALUE.contains(&role) {
            let hidden = self.is_hidden(raw);
            let value = clean_with_limit(&string_value(raw.get("value")), self.max_name);
            if !value.is_empty() {
                has_non_empty_value = true;
            }
            if hidden && !value.is_empty() {
                Some(": [hidden]".to_string())
            } else if !hidden && !value.is_empty() && value != name {
                Some(format!(": {value}"))
            } else {
                None
            }
        } else {
            None
        };
        let fold_protected = prop_bool(raw, "required") == Some(true)
            || prop_bool(raw, "disabled") == Some(true)
            || prop_bool(raw, "selected") == Some(true)
            || prop_str(raw, "checked").is_some_and(|s| s != "false")
            || prop_bool(raw, "checked") == Some(true)
            || prop_bool(raw, "expanded").is_some()
            || has_non_empty_value;

        self.items.push(PendingItem {
            role: role.to_string(),
            depth,
            name: name.to_string(),
            attributes,
            value_suffix,
            ref_spec,
            fold_protected,
        });
    }
}

/// Whether an agent can act on the element: an interactive role, and a DOM
/// node to act on.
fn acts(raw: &Value, role: &str) -> bool {
    INTERACTIVE.contains(&role)
        && raw
            .get("backendDOMNodeId")
            .and_then(Value::as_i64)
            .is_some()
        && raw.get("ignored").and_then(Value::as_bool) != Some(true)
}

/// An AX value's `value`, as text.
fn string_value(value: Option<&Value>) -> String {
    match value.and_then(|value| value.get("value")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// Zero-allocation lookup of an AX property's inner value by name.
fn prop_value<'a>(raw: &'a Value, name: &str) -> Option<&'a Value> {
    raw.get("properties")?
        .as_array()?
        .iter()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(name))?
        .get("value")?
        .get("value")
}

fn prop_bool(raw: &Value, name: &str) -> Option<bool> {
    prop_value(raw, name).and_then(Value::as_bool)
}

fn prop_str<'a>(raw: &'a Value, name: &str) -> Option<&'a str> {
    prop_value(raw, name).and_then(Value::as_str)
}

fn prop_i64(raw: &Value, name: &str) -> Option<i64> {
    prop_value(raw, name).and_then(Value::as_i64)
}

/// Text on one line, cut at `max_name` characters.
fn clean_with_limit(text: &str, max_name: usize) -> String {
    let visible = text.chars().filter(|character| {
        !matches!(
            character,
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'
        )
    });
    let joined = visible
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() <= max_name {
        return joined;
    }
    let mut cut: String = joined.chars().take(max_name).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn build_from_renderer(
        frames: &[RendererFrameInput],
        interactive: bool,
        prev_key_to_ref: Option<&HashMap<(String, u32), String>>,
        next_ref_start: usize,
    ) -> (Snapshot, usize) {
        build_from_renderer_with_options(
            frames,
            Options {
                interactive,
                ..Options::default()
            },
            prev_key_to_ref,
            next_ref_start,
        )
    }

    fn build(nodes: &[Value], hidden: &HashSet<i64>, options: Options) -> Snapshot {
        build_with_refs(nodes, hidden, options, None, None, 1).0
    }

    fn build_with_viewport(
        nodes: &[Value],
        hidden: &HashSet<i64>,
        options: Options,
        viewport: Option<&ViewportInfo>,
    ) -> Snapshot {
        build_with_refs(nodes, hidden, options, viewport, None, 1).0
    }

    fn clean(text: &str) -> String {
        clean_with_limit(text, MAX_NAME)
    }

    /// A sign-in page, as Chromium describes it, cut down.
    fn sign_in_page() -> Vec<Value> {
        let property = |name: &str, value: Value| json!({ "name": name, "value": { "type": "x", "value": value } });
        vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Sign in" }, "childIds": ["2"], "backendDOMNodeId": 1 }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "generic" }, "childIds": ["3", "4", "6", "7", "8", "9", "10"], "backendDOMNodeId": 2 }),
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "heading" }, "name": { "value": "Welcome  back" }, "properties": [property("level", json!(1))], "childIds": ["5"], "backendDOMNodeId": 3 }),
            json!({ "nodeId": "5", "parentId": "3", "role": { "value": "StaticText" }, "name": { "value": "Welcome back" }, "childIds": ["11"], "backendDOMNodeId": 5 }),
            json!({ "nodeId": "11", "parentId": "5", "role": { "value": "InlineTextBox" }, "name": { "value": "Welcome back" } }),
            json!({ "nodeId": "4", "parentId": "2", "role": { "value": "textbox" }, "name": { "value": "Email" }, "value": { "value": "emil@example.com" }, "properties": [property("required", json!(true))], "backendDOMNodeId": 40 }),
            json!({ "nodeId": "6", "parentId": "2", "role": { "value": "textbox" }, "name": { "value": "Password" }, "value": { "value": "••••••" }, "backendDOMNodeId": 60 }),
            json!({ "nodeId": "7", "parentId": "2", "role": { "value": "checkbox" }, "name": { "value": "Remember me" }, "properties": [property("checked", json!("true"))], "backendDOMNodeId": 70 }),
            json!({ "nodeId": "8", "parentId": "2", "role": { "value": "button" }, "name": { "value": "Sign in" }, "backendDOMNodeId": 80 }),
            json!({ "nodeId": "9", "parentId": "2", "role": { "value": "button" }, "name": { "value": "Hidden" }, "ignored": true, "backendDOMNodeId": 90 }),
            json!({ "nodeId": "10", "parentId": "2", "role": { "value": "link" }, "name": { "value": "Forgot\u{200B} your password?" }, "properties": [property("disabled", json!(true))], "backendDOMNodeId": 100 }),
        ]
    }

    #[test]
    fn interactive_lists_what_can_be_acted_on() {
        let hidden = HashSet::from([60]);
        let snapshot = build(&sign_in_page(), &hidden, Options::default());
        assert_eq!(
            snapshot.text,
            "- textbox \"Email\" [required, ref=e1]: emil@example.com\n\
             - textbox \"Password\" [ref=e2]: [hidden]\n\
             - checkbox \"Remember me\" [checked=true, ref=e3]\n\
             - button \"Sign in\" [ref=e4]\n\
             - link \"Forgot your password?\" [disabled, ref=e5]\n"
        );
        assert_eq!(snapshot.refs.len(), 5);
        assert_eq!(snapshot.refs[3].node, 80);
        assert_eq!(snapshot.refs[3].name, "Sign in");
    }

    #[test]
    fn a_full_snapshot_shows_the_words_too() {
        let snapshot = build(
            &sign_in_page(),
            &HashSet::new(),
            Options {
                interactive: false,
                ..Options::default()
            },
        );
        let expected = "- heading \"Welcome back\" [level=1]\n\
            - textbox \"Email\" [required, ref=e1]: emil@example.com\n\
            - textbox \"Password\" [ref=e2]: ••••••\n\
            - checkbox \"Remember me\" [checked=true, ref=e3]\n\
            - button \"Sign in\" [ref=e4]\n\
            - link \"Forgot your password?\" [disabled, ref=e5]\n";
        assert_eq!(snapshot.text, expected);
    }

    #[test]
    fn hidden_values_never_show_even_when_asked_for_everything() {
        let snapshot = build(
            &sign_in_page(),
            &HashSet::from([40, 60]),
            Options {
                interactive: false,
                ..Options::default()
            },
        );
        assert!(!snapshot.text.contains("emil@example.com"));
        assert!(!snapshot.text.contains("••"));
    }

    #[test]
    fn a_hidden_field_keeps_the_text_inside_it_too() {
        let protected =
            json!({ "name": "protected", "value": { "type": "boolean", "value": true } });
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2", "5", "8"] }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "textbox" }, "name": { "value": "Card number" }, "value": { "value": "4111111111111111" }, "childIds": ["3"], "backendDOMNodeId": 60 }),
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "generic" }, "childIds": ["4"], "backendDOMNodeId": 61 }),
            json!({ "nodeId": "4", "parentId": "3", "role": { "value": "StaticText" }, "name": { "value": "4111111111111111" }, "backendDOMNodeId": 62 }),
            json!({ "nodeId": "5", "parentId": "1", "role": { "value": "textbox" }, "name": { "value": "Password" }, "value": { "value": "hunter2" }, "properties": [protected], "childIds": ["6"], "backendDOMNodeId": 70 }),
            json!({ "nodeId": "6", "parentId": "5", "role": { "value": "StaticText" }, "name": { "value": "hunter2" }, "backendDOMNodeId": 71 }),
            json!({ "nodeId": "8", "parentId": "1", "role": { "value": "textbox" }, "name": { "value": "Name" }, "value": { "value": "Emil" }, "childIds": ["9"], "backendDOMNodeId": 80 }),
            json!({ "nodeId": "9", "parentId": "8", "role": { "value": "StaticText" }, "name": { "value": "Emil" }, "backendDOMNodeId": 81 }),
        ];
        let snapshot = build(
            &nodes,
            &HashSet::from([60]),
            Options {
                interactive: false,
                ..Options::default()
            },
        );
        assert_eq!(
            snapshot.text,
            "- textbox \"Card number\" [ref=e1]: [hidden]\n\
             - textbox \"Password\" [ref=e2]: [hidden]\n\
             - textbox \"Name\" [ref=e3]: Emil\n  \
             - text \"Emil\"\n"
        );
    }

    #[test]
    fn too_many_elements_are_left_out_and_said_so() {
        let mut nodes =
            vec![json!({ "nodeId": "root", "role": { "value": "RootWebArea" }, "childIds": [] })];
        let mut children = Vec::new();
        for index in 0..10 {
            let id = format!("b{index}");
            children.push(json!(id));
            nodes.push(json!({ "nodeId": id, "parentId": "root", "role": { "value": "button" }, "name": { "value": format!("Button {index}") }, "backendDOMNodeId": 100 + index }));
        }
        nodes[0]["childIds"] = json!(children);
        let snapshot = build(
            &nodes,
            &HashSet::new(),
            Options {
                max_refs: 3,
                ..Options::default()
            },
        );
        assert_eq!(snapshot.refs.len(), 3);
        assert_eq!(snapshot.left_out, 7);
        assert!(snapshot
            .text
            .ends_with("Snapshot part of the page with `selector`.\n"));
    }

    #[test]
    fn an_empty_page_says_what_to_do() {
        let nodes = vec![json!({ "nodeId": "1", "role": { "value": "RootWebArea" } })];
        let snapshot = build(&nodes, &HashSet::new(), Options::default());
        assert!(snapshot.refs.is_empty());
        assert!(snapshot.text.contains("`wait`"));
    }

    #[test]
    fn a_tree_that_loops_ends() {
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2"] }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "generic" }, "childIds": ["1", "3"] }),
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "button" }, "name": { "value": "OK" }, "backendDOMNodeId": 3 }),
        ];
        let snapshot = build(&nodes, &HashSet::new(), Options::default());
        assert_eq!(snapshot.text, "- button \"OK\" [ref=e1]\n");
    }

    #[test]
    fn long_names_are_cut() {
        let long = "word ".repeat(100);
        assert_eq!(clean(&long).chars().count(), MAX_NAME + 1);
        assert!(clean(&long).ends_with('…'));
    }

    #[test]
    fn build_with_viewport_filters_offscreen_and_appends_overflow_hints() {
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2"] }),
            // Wrapper node (backendDOMNodeId=2) is NOT in visible_nodes; children must still be walked.
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "generic" }, "childIds": ["3", "4", "5", "6"], "backendDOMNodeId": 2 }),
            // Above viewport (off-screen)
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "button" }, "name": { "value": "Top Nav" }, "backendDOMNodeId": 30 }),
            // Visible interactive button
            json!({ "nodeId": "4", "parentId": "2", "role": { "value": "button" }, "name": { "value": "Buy Now" }, "backendDOMNodeId": 40 }),
            // Visible paragraph containing StaticText without backendDOMNodeId
            json!({ "nodeId": "5", "parentId": "2", "role": { "value": "paragraph" }, "name": { "value": "" }, "childIds": ["5a"], "backendDOMNodeId": 50 }),
            json!({ "nodeId": "5a", "parentId": "5", "role": { "value": "StaticText" }, "name": { "value": "In view copy" } }),
            // Below viewport (off-screen)
            json!({ "nodeId": "6", "parentId": "2", "role": { "value": "link" }, "name": { "value": "Footer Link" }, "backendDOMNodeId": 60 }),
        ];
        let vp = ViewportInfo {
            scroll_y: 400,
            viewport_height: 800,
            page_height: 2400,
            visible_nodes: HashSet::from([40, 50]),
            above_count: 1,
            below_count: 1,
        };
        let snapshot = build_with_viewport(
            &nodes,
            &HashSet::new(),
            Options {
                interactive: false,
                ..Options::default()
            },
            Some(&vp),
        );
        assert_eq!(snapshot.refs.len(), 1);
        assert_eq!(snapshot.refs[0].node, 40);
        assert_eq!(snapshot.refs[0].name, "Buy Now");
        assert!(snapshot.text.contains("- button \"Buy Now\" [ref=e1]\n"));
        assert!(snapshot.text.contains("- text \"In view copy\"\n"));
        assert!(!snapshot.text.contains("Top Nav"));
        assert!(!snapshot.text.contains("Footer Link"));
        assert!(snapshot
            .text
            .contains("[more content above viewport: 1 elements, scrollY=400px]\n"));
        assert!(snapshot.text.contains(
            "[more content below viewport: 1 elements, scrollY=400px, viewport 800px / page 2400px]\n"
        ));
    }

    #[test]
    fn filter_subtree_extracts_subtree_and_removes_root_parent_id() {
        let nodes = vec![
            json!({ "nodeId": "1", "childIds": ["2", "5"], "backendDOMNodeId": 10 }),
            json!({ "nodeId": "2", "parentId": "1", "childIds": ["3", "4"], "backendDOMNodeId": 20 }),
            json!({ "nodeId": "3", "parentId": "2", "childIds": [], "backendDOMNodeId": 30 }),
            json!({ "nodeId": "4", "parentId": "2", "childIds": ["2"], "backendDOMNodeId": 40 }),
            json!({ "nodeId": "5", "parentId": "1", "childIds": [], "backendDOMNodeId": 50 }),
        ];
        let sub = filter_subtree(&nodes, 20);
        assert_eq!(sub.len(), 3);
        assert_eq!(sub[0]["nodeId"].as_str(), Some("2"));
        assert!(sub[0].get("parentId").is_none());
        let ids: HashSet<&str> = sub
            .iter()
            .filter_map(|n| n.get("nodeId").and_then(Value::as_str))
            .collect();
        assert_eq!(ids, HashSet::from(["2", "3", "4"]));
        // Child nodes retain their parentId
        assert!(sub[1].get("parentId").is_some());
        // Missing backendDOMNodeId returns empty Vec
        assert!(filter_subtree(&nodes, 999).is_empty());
    }

    #[test]
    fn zero_alloc_property_helpers_match_expected_attributes() {
        let prop = |name: &str, value: Value| json!({ "name": name, "value": { "type": "x", "value": value } });
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2", "3", "4", "5"] }),
            json!({
                "nodeId": "2",
                "parentId": "1",
                "role": { "value": "heading" },
                "name": { "value": "Title" },
                "properties": [prop("level", json!(2))],
                "backendDOMNodeId": 20
            }),
            json!({
                "nodeId": "3",
                "parentId": "1",
                "role": { "value": "button" },
                "name": { "value": "Menu" },
                "properties": [
                    prop("expanded", json!(true)),
                    prop("disabled", json!(true)),
                    prop("selected", json!(true)),
                    prop("required", json!(true))
                ],
                "backendDOMNodeId": 30
            }),
            json!({
                "nodeId": "4",
                "parentId": "1",
                "role": { "value": "checkbox" },
                "name": { "value": "Agree" },
                "properties": [prop("checked", json!("mixed"))],
                "backendDOMNodeId": 40
            }),
            json!({
                "nodeId": "5",
                "parentId": "1",
                "role": { "value": "textbox" },
                "name": { "value": "Secret" },
                "value": { "value": "s3cr3t" },
                "properties": [prop("protected", json!(true))],
                "backendDOMNodeId": 50
            }),
        ];
        let snapshot = build(
            &nodes,
            &HashSet::new(),
            Options {
                interactive: false,
                ..Options::default()
            },
        );
        assert!(snapshot.text.contains("- heading \"Title\" [level=2]\n"));
        assert!(snapshot
            .text
            .contains("- button \"Menu\" [expanded=true, selected, disabled, required, ref=e1]\n"));
        assert!(snapshot
            .text
            .contains("- checkbox \"Agree\" [checked=mixed, ref=e2]\n"));
        assert!(snapshot
            .text
            .contains("- textbox \"Secret\" [ref=e3]: [hidden]\n"));
        assert!(!snapshot.text.contains("s3cr3t"));
    }

    #[test]
    fn duplicate_static_text_is_deduplicated_in_full_mode() {
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2", "4", "6"] }),
            // Button whose immediate child StaticText duplicates its name -> skipped
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Submit" }, "childIds": ["3"], "backendDOMNodeId": 20 }),
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "StaticText" }, "name": { "value": "Submit" }, "backendDOMNodeId": 21 }),
            // Link whose immediate child StaticText duplicates its name -> skipped
            json!({ "nodeId": "4", "parentId": "1", "role": { "value": "link" }, "name": { "value": "Learn more" }, "childIds": ["5"], "backendDOMNodeId": 40 }),
            json!({ "nodeId": "5", "parentId": "4", "role": { "value": "StaticText" }, "name": { "value": "Learn  more" }, "backendDOMNodeId": 41 }),
            // Paragraph whose immediate child StaticText differs from parent name -> kept
            json!({ "nodeId": "6", "parentId": "1", "role": { "value": "paragraph" }, "name": { "value": "Summary" }, "childIds": ["7"], "backendDOMNodeId": 60 }),
            json!({ "nodeId": "7", "parentId": "6", "role": { "value": "StaticText" }, "name": { "value": "Different detail text" }, "backendDOMNodeId": 61 }),
        ];
        let snapshot = build(
            &nodes,
            &HashSet::new(),
            Options {
                interactive: false,
                ..Options::default()
            },
        );
        assert_eq!(
            snapshot.text,
            "- button \"Submit\" [ref=e1]\n\
             - link \"Learn more\" [ref=e2]\n\
             - paragraph \"Summary\"\n  \
             - text \"Different detail text\"\n"
        );
    }

    #[test]
    fn build_with_refs_reuses_existing_refs_and_increments_new_ones() {
        let first_nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2", "3"] }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Save" }, "backendDOMNodeId": 100 }),
            json!({ "nodeId": "3", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Cancel" }, "backendDOMNodeId": 200 }),
        ];
        let (snap1, next1) = build_with_refs(
            &first_nodes,
            &HashSet::new(),
            Options::default(),
            None,
            None,
            1,
        );
        assert_eq!(next1, 3);
        assert_eq!(snap1.refs[0].id, "e1");
        assert_eq!(snap1.refs[1].id, "e2");
        assert_eq!(snap1.refs[0].session_id, None);

        // Next snapshot: a new button appears BEFORE the existing "Cancel" button,
        // "Save" was removed, and "Cancel" (backendDOMNodeId=200) must keep e2.
        let prev_map: HashMap<i64, String> =
            snap1.refs.iter().map(|r| (r.node, r.id.clone())).collect();
        let second_nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["4", "3", "5"] }),
            json!({ "nodeId": "4", "parentId": "1", "role": { "value": "button" }, "name": { "value": "New Top" }, "backendDOMNodeId": 300 }),
            json!({ "nodeId": "3", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Cancel" }, "backendDOMNodeId": 200 }),
            json!({ "nodeId": "5", "parentId": "1", "role": { "value": "link" }, "name": { "value": "Help" }, "backendDOMNodeId": 400 }),
        ];
        let (snap2, next2) = build_with_refs(
            &second_nodes,
            &HashSet::new(),
            Options::default(),
            None,
            Some(&prev_map),
            1, // even if next_ref_start is small, max_reused + 1 = 3 prevents collision
        );
        assert_eq!(next2, 5);
        assert_eq!(
            snap2.text,
            "- button \"New Top\" [ref=e3]\n\
             - button \"Cancel\" [ref=e2]\n\
             - link \"Help\" [ref=e4]\n"
        );
        assert_eq!(snap2.refs[0].id, "e3");
        assert_eq!(snap2.refs[1].id, "e2");
        assert_eq!(snap2.refs[2].id, "e4");
    }

    #[test]
    fn diff_snapshots_emits_compact_delta_and_handles_no_changes() {
        let prev =
            "- button \"Save\" [ref=e1]\n- button \"Cancel\" [ref=e2]\n- link \"Help\" [ref=e3]\n";
        assert_eq!(
            diff_snapshots(prev, prev),
            "(no changes since last snapshot)\n"
        );

        let curr = "- button \"Save\" [ref=e1]\n- button \"Delete\" [ref=e4]\n- link \"Help\" [ref=e3]\n- checkbox \"Confirm\" [ref=e5]\n";
        let diff = diff_snapshots(prev, curr);
        assert_eq!(
            diff,
            "[diff: +2 added, -1 removed, 2 unchanged]\n\
             - - button \"Cancel\" [ref=e2]\n\
             + - button \"Delete\" [ref=e4]\n\
             + - checkbox \"Confirm\" [ref=e5]\n"
        );
    }

    #[test]
    fn merge_frame_snapshots_appends_iframe_and_tags_session_ids() {
        let main_nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2"] }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Main Action" }, "backendDOMNodeId": 10 }),
        ];
        let (main_snap, next_id) = build_with_refs(
            &main_nodes,
            &HashSet::new(),
            Options::default(),
            None,
            None,
            1,
        );

        let child_nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2"] }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Pay" }, "backendDOMNodeId": 20 }),
        ];
        let (child_snap, _) = build_with_refs(
            &child_nodes,
            &HashSet::new(),
            Options::default(),
            None,
            None,
            next_id,
        );

        let empty_nodes = vec![json!({ "nodeId": "1", "role": { "value": "RootWebArea" } })];
        let empty_snap = build(&empty_nodes, &HashSet::new(), Options::default());

        let merged = merge_frame_snapshots(
            main_snap,
            vec![
                (
                    "empty-frame".to_string(),
                    "sess-empty".to_string(),
                    empty_snap,
                ),
                (
                    "checkout".to_string(),
                    "sess-child-1".to_string(),
                    child_snap,
                ),
            ],
        );

        assert_eq!(
            merged.text,
            concat!(
                "- button \"Main Action\" [ref=e1]\n",
                "\n",
                "- iframe \"checkout\"\n",
                "  - button \"Pay\" [ref=e2]\n",
            )
        );
        assert_eq!(merged.refs.len(), 2);
        assert_eq!(merged.refs[0].id, "e1");
        assert_eq!(merged.refs[0].session_id, None);
        assert_eq!(merged.refs[1].id, "e2");
        assert_eq!(merged.refs[1].session_id.as_deref(), Some("sess-child-1"));
    }

    #[test]
    fn build_from_renderer_formats_attributes_redacts_secrets_and_viewport_hints() {
        let raw = json!({
            "ok": true,
            "title": "Sign in",
            "url": "https://example.com/login",
            "scroll_y": 240,
            "viewport_h": 800,
            "page_h": 2400,
            "above_count": 3,
            "below_count": 12,
            "nodes": [
                {
                    "id": 1,
                    "role": "heading",
                    "name": "Welcome back",
                    "level": 1,
                    "interactive": false
                },
                {
                    "id": 2,
                    "role": "textbox",
                    "name": "Email",
                    "value": "emil@example.com",
                    "required": true,
                    "interactive": true
                },
                {
                    "id": 3,
                    "role": "textbox",
                    "name": "Password",
                    "value": "super-secret-123",
                    "hidden": true,
                    "interactive": true
                },
                {
                    "id": 4,
                    "role": "checkbox",
                    "name": "Remember me",
                    "checked": true,
                    "interactive": true
                },
                {
                    "id": 5,
                    "role": "button",
                    "name": "Sign in",
                    "disabled": true,
                    "interactive": true
                }
            ],
            "iframes": []
        });
        let extract = RendererExtract::from_value(&raw);
        let frames = vec![RendererFrameInput {
            frame_id: "main-1".to_string(),
            is_main: true,
            url: "https://example.com/login".to_string(),
            data: extract,
        }];

        let (snap, next_id) = build_from_renderer(&frames, false, None, 1);
        assert_eq!(next_id, 5);
        assert_eq!(
            snap.text,
            concat!(
                "- heading \"Welcome back\" [level=1]\n",
                "- textbox \"Email\" [required, ref=e1]: emil@example.com\n",
                "- textbox \"Password\" [ref=e2]: [hidden]\n",
                "- checkbox \"Remember me\" [checked=true, ref=e3]\n",
                "- button \"Sign in\" [disabled, ref=e4]\n",
                "[more content above viewport: 3 elements, scrollY=240px]\n",
                "[more content below viewport: 12 elements, scrollY=240px, viewport 800px / page 2400px]\n",
            )
        );
        assert!(!snap.text.contains("super-secret-123"));
        assert_eq!(snap.refs.len(), 4);
        assert_eq!(snap.refs[0].renderer_ref, Some(("main-1".to_string(), 2)));
        assert_eq!(snap.refs[0].frame_offset, (0.0, 0.0));
    }

    #[test]
    fn build_from_renderer_shows_where_a_link_goes() {
        let raw = json!({
            "ok": true,
            "nodes": [
                { "id": 1, "role": "link", "name": "Parcelia", "url": "/t/vendor/1", "interactive": true },
                { "id": 2, "role": "link", "name": "Menu", "url": null, "interactive": true }
            ],
            "iframes": []
        });
        let frames = vec![RendererFrameInput {
            frame_id: "main-1".to_string(),
            is_main: true,
            url: "https://example.com/".to_string(),
            data: RendererExtract::from_value(&raw),
        }];
        let (snap, _) = build_from_renderer(&frames, false, None, 1);
        assert_eq!(
            snap.text,
            "- link \"Parcelia\" [url=/t/vendor/1, ref=e1]\n- link \"Menu\" [ref=e2]\n"
        );
    }

    #[test]
    fn build_from_renderer_reuses_stable_refs_across_calls() {
        let frame1 = RendererFrameInput {
            frame_id: "f-main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: RendererExtract {
                ok: true,
                nodes: vec![
                    RendererNode {
                        id: 10,
                        role: "button".to_string(),
                        name: "Save".to_string(),
                        interactive: true,
                        ..Default::default()
                    },
                    RendererNode {
                        id: 20,
                        role: "button".to_string(),
                        name: "Cancel".to_string(),
                        interactive: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        };
        let (snap1, next1) = build_from_renderer(&[frame1], true, None, 1);
        assert_eq!(next1, 3);
        let prev_map: HashMap<(String, u32), String> = snap1
            .refs
            .iter()
            .filter_map(|r| Some((r.renderer_ref.clone()?, r.id.clone())))
            .collect();

        // New button inserted before Cancel (id=20), Save removed.
        let frame2 = RendererFrameInput {
            frame_id: "f-main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: RendererExtract {
                ok: true,
                nodes: vec![
                    RendererNode {
                        id: 30,
                        role: "button".to_string(),
                        name: "New Top".to_string(),
                        interactive: true,
                        ..Default::default()
                    },
                    RendererNode {
                        id: 20,
                        role: "button".to_string(),
                        name: "Cancel".to_string(),
                        interactive: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        };
        let (snap2, next2) = build_from_renderer(&[frame2], true, Some(&prev_map), 1);
        assert_eq!(next2, 4);
        assert_eq!(
            snap2.text,
            "- button \"New Top\" [ref=e3]\n- button \"Cancel\" [ref=e2]\n"
        );
        assert_eq!(snap2.refs[0].id, "e3");
        assert_eq!(snap2.refs[1].id, "e2");
    }

    #[test]
    fn build_from_renderer_merges_oopif_frames_with_iframe_offsets() {
        let main = RendererFrameInput {
            frame_id: "main".to_string(),
            is_main: true,
            url: "http://127.0.0.1:8000/iframe-shadow".to_string(),
            data: RendererExtract {
                ok: true,
                title: "Parent".to_string(),
                url: "http://127.0.0.1:8000/iframe-shadow".to_string(),
                nodes: vec![RendererNode {
                    id: 1,
                    role: "button".to_string(),
                    name: "Shadow Action".to_string(),
                    interactive: true,
                    ..Default::default()
                }],
                iframes: vec![
                    RendererIframe {
                        src: "http://127.0.0.1:8000/iframe-inner".to_string(),
                        x: 20.0,
                        y: 100.0,
                        w: 320.0,
                        h: 80.0,
                    },
                    RendererIframe {
                        src: "http://127.0.0.1:9000/oopif-inner".to_string(),
                        x: 20.0,
                        y: 220.0,
                        w: 320.0,
                        h: 80.0,
                    },
                ],
                ..Default::default()
            },
        };
        let empty_child = RendererFrameInput {
            frame_id: "empty".to_string(),
            is_main: false,
            url: "about:blank".to_string(),
            data: RendererExtract {
                ok: true,
                ..Default::default()
            },
        };
        let oopif_child = RendererFrameInput {
            frame_id: "oopif-1".to_string(),
            is_main: false,
            url: "http://127.0.0.1:9000/oopif-inner".to_string(),
            data: RendererExtract {
                ok: true,
                url: "http://127.0.0.1:9000/oopif-inner".to_string(),
                nodes: vec![RendererNode {
                    id: 7,
                    role: "button".to_string(),
                    name: "Cross Origin OOPIF".to_string(),
                    interactive: true,
                    ..Default::default()
                }],
                ..Default::default()
            },
        };

        let (snap, next_id) = build_from_renderer(&[main, empty_child, oopif_child], true, None, 1);
        assert_eq!(next_id, 3);
        assert_eq!(
            snap.text,
            concat!(
                "- button \"Shadow Action\" [ref=e1]\n",
                "\n",
                "- iframe \"http://127.0.0.1:9000/oopif-inner\"\n",
                "  - button \"Cross Origin OOPIF\" [ref=e2]\n",
            )
        );
        assert_eq!(snap.refs.len(), 2);
        assert_eq!(snap.refs[0].frame_offset, (0.0, 0.0));
        assert_eq!(snap.refs[1].renderer_ref, Some(("oopif-1".to_string(), 7)));
        assert_eq!(snap.refs[1].frame_offset, (20.0, 220.0));
    }

    #[test]
    fn empty_interactive_snapshot_mentions_loading_only_while_loading() {
        let (snap, _) = build_with_refs(&[], &HashSet::new(), Options::default(), None, None, 1);
        assert!(snap.text.contains("may still be loading"));

        let mut loading = snap.clone();
        note_load_state(&mut loading, true);
        assert!(loading.text.contains("may still be loading"));

        let mut loaded = snap.clone();
        note_load_state(&mut loaded, false);
        assert!(!loaded.text.contains("loading"), "{}", loaded.text);
        assert!(loaded.text.contains("interactive set to false"));
        assert!(loaded.text.contains("`read`"));
        assert!(is_empty_or_placeholder(&loaded));

        // Non-empty snapshots and non-interactive placeholders are left alone.
        let mut empty = build_with_refs(
            &[],
            &HashSet::new(),
            Options {
                interactive: false,
                ..Options::default()
            },
            None,
            None,
            1,
        )
        .0;
        note_load_state(&mut empty, false);
        assert_eq!(empty.text, "(The page is empty.)\n");
    }

    fn renderer_frame(nodes: Vec<RendererNode>) -> Vec<RendererFrameInput> {
        vec![RendererFrameInput {
            frame_id: "main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: RendererExtract {
                ok: true,
                nodes,
                ..Default::default()
            },
        }]
    }

    #[test]
    fn compact_and_fold_lists_reduces_120_card_dense_list_by_at_least_35_percent() {
        let mut nodes = Vec::with_capacity(240);
        for i in 0..120 {
            nodes.push(RendererNode {
                id: (i * 2 + 1) as u32,
                role: "heading".to_string(),
                name: format!("Product Card Title #{i} with a reasonably descriptive subtitle"),
                level: Some(3),
                interactive: false,
                ..Default::default()
            });
            nodes.push(RendererNode {
                id: (i * 2 + 2) as u32,
                role: "button".to_string(),
                name: format!("Add Item #{i} to Cart"),
                interactive: true,
                ..Default::default()
            });
        }
        let frames = renderer_frame(nodes);

        let (full, _) = build_from_renderer_with_options(
            &frames,
            Options {
                interactive: false,
                compact: false,
                fold_lists: false,
                ..Options::default()
            },
            None,
            1,
        );
        let (compact, _) = build_from_renderer_with_options(
            &frames,
            Options {
                interactive: false,
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            None,
            1,
        );

        assert!(
            compact.text.len() * 100 <= full.text.len() * 65,
            "expected >=35% byte reduction: full={} compact={}",
            full.text.len(),
            compact.text.len()
        );
        assert_eq!(compact.folded, 116);
        assert!(compact.text.contains("[… +116 similar items folded (heading, button); use selector, root, or fold_lists=false to expand]\n"));
        // First 3 cards + last 1 card = 4 buttons with refs.
        assert_eq!(compact.refs.len(), 4);
        assert!(compact.text.contains("Product Card Title #0"));
        assert!(compact.text.contains("Product Card Title #2"));
        assert!(!compact.text.contains("Product Card Title #3"));
        assert!(compact.text.contains("Product Card Title #119"));
    }

    #[test]
    fn fold_lists_reduces_60_link_flat_list_by_at_least_50_percent() {
        let nodes: Vec<RendererNode> = (0..60)
            .map(|i| RendererNode {
                id: (i + 1) as u32,
                role: "link".to_string(),
                name: format!("Article link number {i} in the main feed"),
                interactive: true,
                ..Default::default()
            })
            .collect();
        let frames = renderer_frame(nodes);

        let (full, _) = build_from_renderer_with_options(&frames, Options::default(), None, 1);
        let (folded, _) = build_from_renderer_with_options(
            &frames,
            Options {
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            None,
            1,
        );

        assert!(
            folded.text.len() * 2 <= full.text.len(),
            "expected >=50% byte reduction: full={} folded={}",
            full.text.len(),
            folded.text.len()
        );
        assert_eq!(folded.folded, 56);
        assert_eq!(folded.refs.len(), 4);
        assert!(folded.text.contains("[… +56 similar items folded (link);"));
    }

    #[test]
    fn fold_lists_keeps_a_feed_whose_names_differ_and_folds_its_templated_links() {
        // Hacker News shape: every item is a link, so a role-only match would
        // fold the whole page, headlines and nav included.
        let mut nodes = Vec::new();
        for name in ["Hacker News", "new", "past", "comments", "ask", "show"] {
            nodes.push(name.to_string());
        }
        for i in 0..30 {
            nodes.push(format!(
                "Story headline {}",
                ["alpha", "beta", "gamma"][i % 3].repeat(i + 1)
            ));
            nodes.push(format!("{} comments", i * 7));
        }
        let nodes: Vec<RendererNode> = nodes
            .into_iter()
            .enumerate()
            .map(|(i, name)| RendererNode {
                id: (i + 1) as u32,
                role: "link".to_string(),
                name,
                interactive: true,
                ..Default::default()
            })
            .collect();
        let (feed, _) = build_from_renderer_with_options(
            &renderer_frame(nodes),
            Options {
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            None,
            1,
        );
        assert_eq!(feed.folded, 0, "{}", feed.text);
        assert_eq!(feed.refs.len(), 66);

        let replies: Vec<RendererNode> = (0..20)
            .map(|i| RendererNode {
                id: (i + 1) as u32,
                role: "link".to_string(),
                name: format!("reply to comment {i}"),
                interactive: true,
                ..Default::default()
            })
            .collect();
        let (folded, _) = build_from_renderer_with_options(
            &renderer_frame(replies),
            Options {
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            None,
            1,
        );
        assert_eq!(folded.folded, 16);
        assert!(folded.text.contains("[… +16 similar items folded (link);"));
    }

    #[test]
    fn fold_lists_never_folds_protected_middle_items_and_truncates_compact_names() {
        let nodes: Vec<RendererNode> = (0..8)
            .map(|i| RendererNode {
                id: (i + 1) as u32,
                role: "button".to_string(),
                name: format!("Action {i} {}", "x".repeat(150)),
                disabled: i == 4,
                interactive: true,
                ..Default::default()
            })
            .collect();
        let frames = renderer_frame(nodes);

        let (snap, _) = build_from_renderer_with_options(
            &frames,
            Options {
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            None,
            1,
        );

        // Middle item #4 (disabled) must be preserved, splitting the middle into [3] and [5, 6].
        assert!(snap.text.contains("[disabled, ref="));
        assert_eq!(snap.folded, 3);
        // Compact mode truncates names to MAX_NAME_COMPACT (120) + ellipsis.
        assert_eq!(snap.refs[0].name.chars().count(), MAX_NAME_COMPACT + 1);
        assert!(snap.refs[0].name.ends_with('…'));
    }

    #[test]
    fn ref_stability_across_compact_and_non_compact_snapshots() {
        let nodes: Vec<RendererNode> = (0..10)
            .map(|i| RendererNode {
                id: (100 + i) as u32,
                role: "link".to_string(),
                name: format!("Nav {i}"),
                interactive: true,
                ..Default::default()
            })
            .collect();
        let frames = renderer_frame(nodes);

        let (full, next1) = build_from_renderer_with_options(&frames, Options::default(), None, 1);
        let prev_map: HashMap<(String, u32), String> = full
            .refs
            .iter()
            .filter_map(|r| Some((r.renderer_ref.clone()?, r.id.clone())))
            .collect();

        let (compact, next2) = build_from_renderer_with_options(
            &frames,
            Options {
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            Some(&prev_map),
            next1,
        );

        // Kept items: 0, 1, 2, 9 -> must retain e1, e2, e3, e10.
        assert_eq!(compact.refs.len(), 4);
        assert_eq!(compact.refs[0].id, "e1");
        assert_eq!(compact.refs[1].id, "e2");
        assert_eq!(compact.refs[2].id, "e3");
        assert_eq!(compact.refs[3].id, "e10");
        assert!(next2 >= 11);
    }

    #[test]
    fn emitted_lines_match_find_ref_format() {
        let nodes: Vec<RendererNode> = (0..6)
            .map(|i| RendererNode {
                id: (i + 1) as u32,
                role: "button".to_string(),
                name: format!("Button {i}"),
                interactive: true,
                ..Default::default()
            })
            .collect();
        let frames = renderer_frame(nodes);
        let (snap, _) = build_from_renderer_with_options(
            &frames,
            Options {
                compact: true,
                fold_lists: true,
                ..Options::default()
            },
            None,
            1,
        );

        let ref_lines: Vec<&str> = snap.text.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(ref_lines.len(), 4);
        for line in ref_lines {
            assert!(line.starts_with("- button \"Button "));
            assert!(line.contains("[ref=e"));
            assert!(line.ends_with(']'));
        }
    }

    #[test]
    fn max_bytes_hard_budget_is_respected() {
        let nodes: Vec<RendererNode> = (0..100)
            .map(|i| RendererNode {
                id: (i + 1) as u32,
                role: "button".to_string(),
                name: format!("Budget button item number {i}"),
                interactive: true,
                ..Default::default()
            })
            .collect();
        let frames = renderer_frame(nodes);
        let (snap, _) = build_from_renderer_with_options(
            &frames,
            Options {
                max_bytes: 1024,
                ..Options::default()
            },
            None,
            1,
        );

        assert!(
            snap.text.len() <= 1024,
            "snapshot text exceeded hard max_bytes budget: {}",
            snap.text.len()
        );
        assert!(snap.left_out > 0);
    }

    #[test]
    fn webmcp_header_prepended_when_present_and_omitted_when_absent() {
        let raw_with = serde_json::json!({
            "ok": true,
            "nodes": [
                { "id": 1, "role": "button", "name": "Submit", "interactive": true }
            ],
            "webmcp": ["search_docs", "create_issue"]
        });
        let extract_with = RendererExtract::from_value(&raw_with);
        assert_eq!(
            extract_with.webmcp,
            vec!["search_docs".to_string(), "create_issue".to_string()]
        );

        let frames_with = vec![RendererFrameInput {
            frame_id: "main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: extract_with,
        }];
        let (snap_with, _) = build_from_renderer(&frames_with, true, None, 1);
        assert!(
            snap_with
                .text
                .starts_with("[webmcp: search_docs, create_issue]\n"),
            "expected [webmcp: ...] prefix, got: {}",
            snap_with.text
        );
        assert!(snap_with.text.contains("- button \"Submit\" [ref=e1]"));

        let raw_without = serde_json::json!({
            "ok": true,
            "nodes": [
                { "id": 1, "role": "button", "name": "Submit", "interactive": true }
            ]
        });
        let extract_without = RendererExtract::from_value(&raw_without);
        assert!(extract_without.webmcp.is_empty());

        let frames_without = vec![RendererFrameInput {
            frame_id: "main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: extract_without,
        }];
        let (snap_without, _) = build_from_renderer(&frames_without, true, None, 1);
        assert!(!snap_without.text.contains("webmcp"));
        assert_eq!(snap_without.text, "- button \"Submit\" [ref=e1]\n");
    }

    #[test]
    fn renderer_iframe_budget_never_emits_phantom_refs_or_failed_frames() {
        let main = RendererFrameInput {
            frame_id: "main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: RendererExtract {
                ok: true,
                nodes: vec![RendererNode {
                    id: 1,
                    role: "button".to_string(),
                    name: "Top".to_string(),
                    interactive: true,
                    ..Default::default()
                }],
                ..Default::default()
            },
        };
        let failed_child = RendererFrameInput {
            frame_id: "failed".to_string(),
            is_main: false,
            url: "https://failed.example.com".to_string(),
            data: RendererExtract {
                ok: false,
                error: Some("frame detached".to_string()),
                nodes: vec![RendererNode {
                    id: 2,
                    role: "button".to_string(),
                    name: "Unreachable".to_string(),
                    interactive: true,
                    ..Default::default()
                }],
                ..Default::default()
            },
        };
        let crowded_child = RendererFrameInput {
            frame_id: "child-1".to_string(),
            is_main: false,
            url: "https://child.example.com".to_string(),
            data: RendererExtract {
                ok: true,
                nodes: (1..=10)
                    .map(|i| RendererNode {
                        id: i,
                        role: "button".to_string(),
                        name: format!("Child Action {i}"),
                        interactive: true,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
        };

        // Tight byte budget: fits main + iframe header + at most 1 child line.
        let budget = 95;
        let (snap, _) = build_from_renderer_with_options(
            &[main.clone(), failed_child.clone(), crowded_child.clone()],
            Options {
                max_bytes: budget,
                ..Options::default()
            },
            None,
            1,
        );
        assert!(
            snap.text.len() <= budget,
            "snapshot text exceeded max_bytes ({} > {budget}):\n{}",
            snap.text.len(),
            snap.text
        );
        assert!(!snap.text.contains("failed.example.com"));
        assert!(!snap.text.contains("Unreachable"));
        // Every single emitted ref must actually appear in `snap.text` (zero phantom refs).
        for r in &snap.refs {
            let marker = format!("ref={}", r.id);
            assert!(
                snap.text.contains(&marker),
                "phantom ref {} not present in snapshot text:\n{}",
                r.id,
                snap.text
            );
        }
        assert!(snap.left_out > 0);

        // Budget too small even for the iframe header must emit zero child refs and no dangling header.
        let tiny_budget = 40;
        let (tiny, next_tiny) = build_from_renderer_with_options(
            &[main, failed_child, crowded_child],
            Options {
                max_bytes: tiny_budget,
                ..Options::default()
            },
            None,
            1,
        );
        assert!(tiny.text.len() <= tiny_budget);
        assert!(!tiny.text.contains("- iframe"));
        assert_eq!(tiny.refs.len(), 1);
        assert_eq!(next_tiny, 2);
        assert_eq!(tiny.left_out, 10);
    }

    #[test]
    fn renderer_iframe_count_budget_caps_excess_frames() {
        let mut frames = vec![RendererFrameInput {
            frame_id: "main".to_string(),
            is_main: true,
            url: "https://example.com".to_string(),
            data: RendererExtract {
                ok: true,
                nodes: vec![RendererNode {
                    id: 1,
                    role: "button".to_string(),
                    name: "Main".to_string(),
                    interactive: true,
                    ..Default::default()
                }],
                ..Default::default()
            },
        }];
        for i in 0..(MAX_IFRAMES + 5) {
            frames.push(RendererFrameInput {
                frame_id: format!("child-{i}"),
                is_main: false,
                url: format!("https://frame-{i}.test"),
                data: RendererExtract {
                    ok: true,
                    nodes: vec![RendererNode {
                        id: 1,
                        role: "button".to_string(),
                        name: format!("FrameBtn {i}"),
                        interactive: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            });
        }
        let (snap, _) = build_from_renderer_with_options(&frames, Options::default(), None, 1);
        assert_eq!(snap.refs.len(), 1 + MAX_IFRAMES);
        assert_eq!(snap.left_out, 5);
        for r in &snap.refs {
            assert!(snap.text.contains(&format!("ref={}", r.id)));
        }
    }
}
