//! DOM/accessibility snapshot orchestration, page reading, and screenshots.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use orbit_agent_core::snapshot::{self, Options, Scope, ViewportInfo};
use serde_json::{json, Value};

use crate::{
    events::ChildFrame, session::gone_or_failed, Page, ScreenshotOptions, ScreenshotOutput,
    SnapshotResult, Trouble,
};

/// The most text `read` gives back, in characters.
pub(crate) const MAX_READ: usize = 60_000;

/// The page's text for `read`, with the text of same-origin frames after it
/// (a frame's content is not in its parent's innerText), each headed with
/// the frame's title or address.
pub(crate) const READ_PAGE_JS: &str = "(() => { \
  const frames = []; \
  const walk = (doc, depth) => { \
    const list = [...doc.getElementsByTagName('iframe'), ...doc.getElementsByTagName('frame')]; \
    for (const f of list) { \
      let d = null; try { d = f.contentDocument; } catch (e) {} \
      if (!d || !d.body) continue; \
      const t = (d.body.innerText || '').trim(); \
      if (t) frames.push('[frame: ' + (f.title || f.src || '') + ']\\n' + t); \
      if (depth < 3) walk(d, depth + 1); \
    } \
  }; \
  try { walk(document, 0); } catch (e) {} \
  const main = document.body ? document.body.innerText : ''; \
  return { title: document.title, url: location.href, \
           text: frames.length ? main + '\\n\\n' + frames.join('\\n\\n') : main }; \
})()";

pub(crate) fn format_read_output(page: &Value) -> String {
    let text = page["text"].as_str().unwrap_or_default().trim();
    let mut shown: String = text.chars().take(MAX_READ).collect();
    if shown.len() < text.len() {
        shown.push_str("\n… (the page goes on; this is the first part of it)");
    }
    format!(
        "{}\n{}\n\n{}",
        page["title"].as_str().unwrap_or_default(),
        page["url"].as_str().unwrap_or_default(),
        shown
    )
}

/// Maximum number of CDP child iframes traversed per snapshot.
const MAX_CDP_IFRAMES: usize = 32;
/// Maximum nesting depth when traversing `Page.getFrameTree` child frames.
const MAX_CDP_IFRAME_DEPTH: usize = 16;

pub(crate) fn renderer_call(
    bridge: &gpui_cef::RendererBridge,
    frame_id: &str,
    op: &str,
    params: &Value,
    timeout: Duration,
) -> Result<(gpui_cef::FramePayload, Value), Trouble> {
    let payload = bridge
        .request_frame(frame_id, op, &params.to_string(), timeout)
        .map_err(Trouble::Failed)?;
    let resp = parse_renderer_json(&payload.bytes)?;
    if resp["ok"].as_bool() != Some(true) {
        return Err(renderer_trouble(&resp, &format!("renderer {op} failed")));
    }
    Ok((payload, resp))
}

pub(crate) fn renderer_aim_xy(
    bridge: &gpui_cef::RendererBridge,
    frame_id: &str,
    node_id: u32,
    frame_offset: (f64, f64),
    force: bool,
    watch: bool,
) -> Result<(gpui_cef::FramePayload, Value, (f64, f64)), Trouble> {
    let params = if watch {
        json!({ "node_id": node_id, "force": force, "watch": watch })
    } else {
        json!({ "node_id": node_id, "force": force })
    };
    let (payload, resp) = renderer_call(bridge, frame_id, "aim", &params, Duration::from_secs(3))?;
    let x = resp["x"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing x".into()))?
        + frame_offset.0;
    let y = resp["y"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing y".into()))?
        + frame_offset.1;
    Ok((payload, resp, (x, y)))
}

pub(crate) fn parse_renderer_json(bytes: &[u8]) -> Result<Value, Trouble> {
    serde_json::from_slice::<Value>(bytes)
        .map_err(|e| Trouble::Failed(format!("invalid renderer response: {e}")))
}

pub(crate) fn renderer_trouble(resp: &Value, default_msg: &str) -> Trouble {
    if resp["gone"].as_bool() == Some(true) || resp["error"].as_str() == Some("stale_ref") {
        return Trouble::Gone;
    }
    if let Some(cover) = resp["covered"].as_str() {
        return Trouble::Covered(cover.to_string());
    }
    let msg = resp["error"].as_str().unwrap_or(default_msg);
    Trouble::Failed(msg.to_string())
}

pub(crate) fn parse_renderer_rect(resp: &Value) -> Result<(f64, f64, f64, f64), Trouble> {
    let rect = &resp["rect"];
    let left = rect["left"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.left".into()))?;
    let top = rect["top"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.top".into()))?;
    let width = rect["width"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.width".into()))?;
    let height = rect["height"]
        .as_f64()
        .ok_or_else(|| Trouble::Failed("renderer aim missing rect.height".into()))?;
    Ok((left, top, width, height))
}

pub(crate) fn build_rect_clip(
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    frame_offset: (f64, f64),
    page_x: f64,
    page_y: f64,
) -> Value {
    json!({
        "x": left + frame_offset.0 + page_x,
        "y": top + frame_offset.1 + page_y,
        "width": width.max(1.0),
        "height": height.max(1.0),
        "scale": 1,
    })
}

/// Computes [`ViewportInfo`] from a `DOMSnapshot.captureSnapshot` response.
/// Returns `None` if the snapshot has no layout information.
pub(crate) fn compute_viewport_info(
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

impl Page {
    /// What names the document showing. It changes when the page goes
    /// somewhere else, which is when refs into it stop meaning anything.
    pub fn document(&self) -> Result<String, String> {
        let tree = self.call("Page.getFrameTree", json!({}))?;
        let loader = tree["frameTree"]["frame"]["loaderId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "the page has no document".to_string())?;
        let mut st = self.lock_state();
        if st.loader_id.is_none() {
            st.loader_id = Some(loader.clone());
        }
        if st.main_frame_id.is_none() {
            if let Some(id) = tree["frameTree"]["frame"]["id"].as_str() {
                st.main_frame_id = Some(id.to_string());
            }
        }
        Ok(loader)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn snapshot_fast_with_options(
        &self,
        bridge: &gpui_cef::RendererBridge,
        options: Options,
        scope: Scope,
        selector: Option<&str>,
        root_renderer: Option<(String, u32)>,
        prev_renderer_refs: Option<&HashMap<(String, u32), String>>,
        next_ref_start: usize,
    ) -> Result<SnapshotResult, String> {
        let scope_str = match scope {
            Scope::Viewport => "viewport",
            Scope::Full => "full",
            Scope::Subtree => "subtree",
        };
        let mut params = json!({
            "interactive": options.interactive,
            "scope": scope_str,
            "max_refs": options.max_refs,
        });
        if let Some(sel) = selector {
            params["selector"] = json!(sel);
        }
        if let Some((_, node_id)) = root_renderer {
            params["root_node_id"] = json!(node_id);
        }
        let params_json = params.to_string();

        let payloads = if let Some((ref root_frame, _)) = root_renderer {
            vec![bridge.request_frame(
                root_frame,
                "extract",
                &params_json,
                Duration::from_secs(2),
            )?]
        } else {
            bridge.request_all_frames("extract", &params_json, Duration::from_secs(2))?
        };
        if payloads.is_empty() {
            return Err("no renderer frames responded".to_string());
        }

        let single_target = root_renderer.is_some() || selector.is_some();
        let mut frames = Vec::with_capacity(payloads.len());
        for payload in payloads {
            let extract = snapshot::RendererExtract::from_slice(&payload.bytes)?;
            if !extract.ok {
                if payload.is_main || single_target {
                    return Err(extract
                        .error
                        .unwrap_or_else(|| "renderer extract failed".to_string()));
                }
                continue;
            }
            frames.push(snapshot::RendererFrameInput {
                frame_id: payload.frame_id,
                is_main: payload.is_main,
                url: payload.url,
                data: extract,
            });
        }
        if frames.is_empty() {
            return Err("no valid renderer frames extracted".to_string());
        }

        let main = frames.iter().find(|f| f.is_main).unwrap_or(&frames[0]);
        let title = main.data.title.clone();
        let url = if !main.data.url.is_empty() {
            main.data.url.clone()
        } else {
            main.url.clone()
        };

        let (snapshot, next_ref) = snapshot::build_from_renderer_with_options(
            &frames,
            options,
            prev_renderer_refs,
            next_ref_start,
        );
        let document = match self.cached_loader_id() {
            Some(id) => id,
            None => self.document()?,
        };

        Ok(SnapshotResult {
            document,
            title,
            url,
            snapshot,
            dialog: self.pending_dialog(),
            next_ref,
        })
    }

    /// Fast, scoped snapshot with full [`Options`], stable ref preservation,
    /// and OOPIF cross-origin iframe stitching.
    pub fn snapshot_scoped_with_options(
        &self,
        options: Options,
        scope: Scope,
        selector: Option<&str>,
        root_node: Option<i64>,
        prev_node_to_ref: Option<&HashMap<i64, String>>,
        next_ref_start: usize,
    ) -> Result<SnapshotResult, String> {
        let document = self.document()?;
        let tree = self.call("Accessibility.getFullAXTree", json!({}))?;
        let mut nodes = tree["nodes"].as_array().cloned().unwrap_or_default();

        if let Some(sel) = selector {
            let root_backend_id = self.find(sel)?;
            nodes = snapshot::filter_subtree(&nodes, root_backend_id);
        } else if let Some(node_id) = root_node {
            nodes = snapshot::filter_subtree(&nodes, node_id);
        }

        // One fast JS evaluation for metadata, viewport geometry, and whether
        // any secret input fields exist on the page (zero innerText read).
        let meta = self
            .ask(
                "(() => {
                    let secretCount = 0;
                    let iframeCount = 0;
                    const check = (root, depth) => {
                        if (!root || !root.querySelectorAll || depth > 8) return;
                        const inputs = root.querySelectorAll('input[type=\"password\"], input[autocomplete], textarea[autocomplete]');
                        for (const el of inputs) {
                            if ((el.type || '').toLowerCase() === 'password') {
                                secretCount++;
                                continue;
                            }
                            const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
                            if (ac.split(/\\s+/).some(t =>
                                t.startsWith('cc-') ||
                                t === 'one-time-code' ||
                                t === 'current-password' ||
                                t === 'new-password'
                            )) {
                                secretCount++;
                            }
                        }
                        const frames = root.querySelectorAll('iframe');
                        iframeCount += frames.length;
                        for (const f of frames) {
                            try {
                                if (f.contentDocument) check(f.contentDocument, depth + 1);
                            } catch (_) {
                                secretCount++;
                            }
                        }
                    };
                    try {
                        check(document, 0);
                    } catch (_) {
                        secretCount = 1;
                    }
                    const d = document.documentElement;
                    const b = document.body;
                    const pageH = Math.max(
                        d ? d.scrollHeight : 0,
                        b ? b.scrollHeight : 0,
                        window.innerHeight || 0
                    );
                    return {
                        title: document.title || '',
                        url: location.href || '',
                        scrollX: window.scrollX || 0,
                        scrollY: window.scrollY || 0,
                        viewportW: window.innerWidth || 0,
                        viewportH: window.innerHeight || 0,
                        pageH,
                        secretCount,
                        iframeCount
                    };
                })()",
            )
            .unwrap_or_else(|_| {
                json!({
                    "title": "",
                    "url": "",
                    "scrollX": 0.0,
                    "scrollY": 0.0,
                    "viewportW": 0.0,
                    "viewportH": 0.0,
                    "pageH": 0.0,
                    "secretCount": 1,
                    "iframeCount": 0
                })
            });

        let title = meta["title"].as_str().unwrap_or_default().to_string();
        let url = meta["url"].as_str().unwrap_or_default().to_string();
        let scroll_x = meta["scrollX"].as_f64().unwrap_or(0.0);
        let scroll_y = meta["scrollY"].as_f64().unwrap_or(0.0);
        let viewport_w = meta["viewportW"].as_f64().unwrap_or(0.0);
        let viewport_h = meta["viewportH"].as_f64().unwrap_or(0.0);
        let page_h = meta["pageH"].as_f64().unwrap_or(viewport_h);
        let secret_count = meta["secretCount"].as_u64().unwrap_or(1);
        let iframe_count = meta["iframeCount"].as_u64().unwrap_or(0);

        let secret = if secret_count == 0 {
            HashSet::new()
        } else {
            self.secret_fields_targeted_on(None).map_err(|error| {
                format!("The page's fields could not be checked for secrets: {error}")
            })?
        };

        let viewport = if scope == Scope::Viewport && viewport_w > 0.0 && viewport_h > 0.0 {
            self.call(
                "DOMSnapshot.captureSnapshot",
                json!({ "computedStyles": [] }),
            )
            .ok()
            .and_then(|snap| {
                compute_viewport_info(
                    &snap, &nodes, scroll_x, scroll_y, viewport_w, viewport_h, page_h,
                )
            })
        } else {
            None
        };

        let (main_snap, mut next_ref) = snapshot::build_with_refs(
            &nodes,
            &secret,
            options,
            viewport.as_ref(),
            prev_node_to_ref,
            next_ref_start,
        );

        let snapshot = if selector.is_none() && root_node.is_none() {
            let mut frames: Vec<(String, ChildFrame)> = {
                let st = self.lock_state();
                st.child_frames
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            if frames.is_empty() && iframe_count == 0 {
                main_snap
            } else {
                frames.sort_by(|a, b| a.0.cmp(&b.0));
                let mut frame_snaps = Vec::new();
                let mut covered_urls = HashSet::new();
                let mut used_bytes = main_snap.text.len();
                let mut used_refs = main_snap.refs.len();
                let mut included_frames = 0usize;

                let mut can_add_frames = true;
                let mut append_frame_ax = |session: Option<&str>,
                                           params: Value,
                                           label: String,
                                           store_cid: String|
                 -> bool {
                    if included_frames >= MAX_CDP_IFRAMES {
                        return false;
                    }
                    let header_len = "\n- iframe \"\"\n".len() + label.len();
                    let remaining_bytes = options.max_bytes.saturating_sub(used_bytes);
                    let remaining_refs = options.max_refs.saturating_sub(used_refs);
                    if remaining_bytes <= header_len || (options.interactive && remaining_refs == 0)
                    {
                        return true;
                    }
                    let Ok(child_tree) =
                        self.call_on(session, "Accessibility.getFullAXTree", params)
                    else {
                        return true;
                    };
                    let child_nodes = child_tree["nodes"].as_array().cloned().unwrap_or_default();
                    if child_nodes.is_empty() {
                        return true;
                    }
                    // Check secret fields inside OOPIF child sessions (fail-closed)
                    // and reuse root-session secrets for same-process subframes.
                    let child_secret = match session {
                        Some(cid) => match self.secret_fields_targeted_on(Some(cid)) {
                            Ok(found) => Some(found),
                            Err(_) => return true,
                        },
                        None => None,
                    };
                    let frame_secret = child_secret.as_ref().unwrap_or(&secret);
                    let child_options = Options {
                        max_bytes: remaining_bytes - header_len,
                        max_refs: remaining_refs,
                        ..options
                    };
                    let (child_snap, updated_next_ref) = snapshot::build_with_refs(
                        &child_nodes,
                        frame_secret,
                        child_options,
                        None,
                        prev_node_to_ref,
                        next_ref,
                    );
                    if child_snap.refs.is_empty() && child_snap.text.trim().starts_with('(') {
                        return true;
                    }
                    let indented_bytes: usize = child_snap
                        .text
                        .lines()
                        .filter(|l| !l.is_empty())
                        .map(|l| 2 + l.len() + 1)
                        .sum();
                    if used_bytes + header_len + indented_bytes > options.max_bytes {
                        return true;
                    }
                    used_bytes += header_len + indented_bytes;
                    used_refs += child_snap.refs.len();
                    included_frames += 1;
                    next_ref = updated_next_ref;
                    frame_snaps.push((label, store_cid, child_snap));
                    included_frames < MAX_CDP_IFRAMES
                };

                // 1. Cross-site OOPIF child sessions from Target.setAutoAttach.
                for (cid, frame) in frames {
                    if !can_add_frames {
                        break;
                    }
                    let label = if !frame.url.is_empty() {
                        covered_urls.insert(frame.url.clone());
                        frame.url
                    } else {
                        frame.title
                    };
                    can_add_frames = append_frame_ax(Some(&cid), json!({}), label, cid.clone());
                }

                // 2. Same-process child iframes (including different-port localhost/127.0.0.1)
                // via Page.getFrameTree + Accessibility.getFullAXTree({ frameId }).
                if iframe_count > 0 && can_add_frames {
                    if let Ok(ft) = self.call("Page.getFrameTree", json!({})) {
                        let mut stack: Vec<(&Value, usize)> = ft["frameTree"]["childFrames"]
                            .as_array()
                            .map(|a| a.iter().map(|v| (v, 1)).collect())
                            .unwrap_or_default();
                        while let Some((entry, depth)) = stack.pop() {
                            if !can_add_frames {
                                break;
                            }
                            if depth < MAX_CDP_IFRAME_DEPTH {
                                if let Some(sub) = entry["childFrames"].as_array() {
                                    stack.extend(sub.iter().map(|v| (v, depth + 1)));
                                }
                            }
                            let Some(fid) = entry["frame"]["id"].as_str() else {
                                continue;
                            };
                            let furl = entry["frame"]["url"].as_str().unwrap_or_default();
                            if furl.is_empty()
                                || furl == "about:blank"
                                || covered_urls.contains(furl)
                            {
                                continue;
                            }
                            covered_urls.insert(furl.to_string());
                            can_add_frames = append_frame_ax(
                                None,
                                json!({ "frameId": fid }),
                                furl.to_string(),
                                String::new(),
                            );
                        }
                    }
                }

                if frame_snaps.is_empty() {
                    main_snap
                } else {
                    snapshot::merge_frame_snapshots(main_snap, frame_snaps)
                }
            }
        } else {
            main_snap
        };

        Ok(SnapshotResult {
            document,
            title,
            url,
            snapshot,
            dialog: self.pending_dialog(),
            next_ref,
        })
    }

    /// The page's text, for reading, with its title and address.
    pub fn read(&self) -> Result<String, String> {
        let page = self.ask(READ_PAGE_JS)?;
        Ok(format_read_output(&page))
    }

    fn capture_screenshot_params(
        &self,
        params: Value,
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        self.capture_screenshot_params_on(None, params, opts)
    }

    fn capture_screenshot_params_on(
        &self,
        session: Option<&str>,
        mut params: Value,
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        let is_png = opts.format.eq_ignore_ascii_case("png");
        let format = if is_png { "png" } else { "jpeg" };
        let mime = if is_png { "image/png" } else { "image/jpeg" }.to_string();

        params["format"] = json!(format);
        if !is_png {
            params["quality"] = json!(opts.quality.clamp(1, 100));
        }

        let shot = self.call_on(session, "Page.captureScreenshot", params)?;
        let b64 = shot["data"]
            .as_str()
            .ok_or_else(|| Trouble::Failed("Chromium gave no picture".into()))?;

        if let Some(ref path) = opts.path {
            let raw = BASE64
                .decode(b64)
                .map_err(|e| Trouble::Failed(format!("could not decode screenshot: {e}")))?;
            std::fs::write(path, &raw)
                .map_err(|e| Trouble::Failed(format!("could not write {path}: {e}")))?;
            Ok(ScreenshotOutput {
                data: None,
                mime,
                path: Some(path.clone()),
                bytes: raw.len(),
            })
        } else {
            Ok(ScreenshotOutput {
                data: Some(b64.to_string()),
                mime,
                path: None,
                bytes: b64.len(),
            })
        }
    }

    /// Captures a screenshot of a renderer-tracked node by querying its
    /// bounding rect via renderer `"aim"` and clipping `Page.captureScreenshot`.
    #[allow(clippy::too_many_arguments)]
    pub fn screenshot_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        let (_, resp) = renderer_call(
            bridge,
            frame_id,
            "aim",
            &json!({ "node_id": node_id, "force": true }),
            Duration::from_secs(3),
        )?;
        let (left, top, width, height) = parse_renderer_rect(&resp)?;
        let metrics = self.call("Page.getLayoutMetrics", json!({}))?;
        let view = &metrics["cssVisualViewport"];
        let page_x = view["pageX"].as_f64().unwrap_or(0.);
        let page_y = view["pageY"].as_f64().unwrap_or(0.);
        let clip = build_rect_clip(left, top, width, height, frame_offset, page_x, page_y);
        self.capture_screenshot_params(json!({ "clip": clip }), opts)
    }

    /// Captures a screenshot scoped to an optional child CDP `session` (for
    /// OOPIF iframe refs) or the main frame when `session` is `None`.
    pub fn screenshot_with_session(
        &self,
        session: Option<&str>,
        node: Option<i64>,
        opts: &ScreenshotOptions,
    ) -> Result<ScreenshotOutput, Trouble> {
        let session = session.filter(|s| !s.is_empty());
        let mut params = json!({});

        if let Some(node) = node {
            self.middle_of_in(session, node)?;
            let model = self
                .call_on(session, "DOM.getBoxModel", json!({ "backendNodeId": node }))
                .map_err(gone_or_failed)?;
            let border = model["model"]["border"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let at = |index: usize| border.get(index).and_then(Value::as_f64).unwrap_or(0.);
            let metrics = self.call_on(session, "Page.getLayoutMetrics", json!({}))?;
            let view = &metrics["cssVisualViewport"];
            let page_x = view["pageX"].as_f64().unwrap_or(0.);
            let page_y = view["pageY"].as_f64().unwrap_or(0.);
            params["clip"] = build_rect_clip(
                at(0),
                at(1),
                at(2) - at(0),
                at(5) - at(1),
                (0., 0.),
                page_x,
                page_y,
            );
        } else if opts.full_page {
            params["captureBeyondViewport"] = json!(true);
        } else if opts.scale_css {
            let metrics = self.call_on(session, "Page.getLayoutMetrics", json!({}))?;
            let view = &metrics["cssVisualViewport"];
            let x = view["pageX"].as_f64().unwrap_or(0.);
            let y = view["pageY"].as_f64().unwrap_or(0.);
            let width = view["clientWidth"].as_f64().unwrap_or(0.);
            let height = view["clientHeight"].as_f64().unwrap_or(0.);
            if width > 0. && height > 0. {
                params["clip"] = json!({
                    "x": x,
                    "y": y,
                    "width": width,
                    "height": height,
                    "scale": 1,
                });
            }
        }

        self.capture_screenshot_params_on(session, params, opts)
    }
}
