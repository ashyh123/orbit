//! GPUI inspection, hit-testing, guarded event dispatch, and layered frame capture.

use gpui::{
    accesskit::{Action, Node, NodeId},
    point, px, size, App, Bounds, KeyUpEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, Role, ScrollDelta,
    ScrollWheelEvent, Window,
};
use serde_json::{json, Value};

use crate::compositor::{encode, CapturedLayer};
use crate::host::{HostSurface, UiReviewHost};
use crate::protocol::{token, Operation, PilotError};

type Result<T> = std::result::Result<T, PilotError>;
type Position = Point<Pixels>;

fn stale() -> PilotError {
    PilotError::stale_ref("Window, focus or control changed. Observe again.")
}

/// Build a fresh scene for each request without presenting it or activating the system AX adapter.
pub fn inspect<T>(
    window: &mut Window,
    cx: &mut App,
    read: impl FnOnce(&mut Window, &mut App) -> T,
) -> T {
    window.set_ui_review(true);
    window.draw(cx).clear(cx);
    let result = read(window, cx);
    window.set_ui_review(false);
    result
}

/// Find a hit-testable logical point using a 2D fallback grid across the control bounds.
fn sample_hit_point(
    window: &Window,
    id: NodeId,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<Position> {
    let primary_row = [0.5_f32, 0.25, 0.75, 0.1, 0.9]
        .into_iter()
        .map(|kx| point(px(x + w * kx), px(y + h * 0.5)));
    let secondary_rows = [0.25_f32, 0.75].into_iter().flat_map(|ky| {
        [0.5_f32, 0.2, 0.8]
            .into_iter()
            .map(move |kx| point(px(x + w * kx), px(y + h * ky)))
    });
    primary_row
        .chain(secondary_rows)
        .find(|p| window.ui_review_hit(id, *p))
}

pub fn control(
    window: &Window,
    id: NodeId,
    n: &Node,
    focus: Option<NodeId>,
    context: &Value,
) -> Option<(Value, Option<Position>)> {
    let root = n.role() == Role::Window;
    let view = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
    let painted = window.ui_review_control(id);
    let bounds = if root {
        view
    } else {
        painted?.bounds.intersect(&view)
    };
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0. || h <= 0. || n.is_hidden() {
        return None;
    }
    let x = f32::from(bounds.origin.x);
    let y = f32::from(bounds.origin.y);
    let position = painted.and_then(|_| sample_hit_point(window, id, x, y, w, h));
    let mut value = json!({
        "key": id.0.to_string(),
        "id": painted.map_or("window", |c| c.id.as_str()),
        "name": n.label().unwrap_or_default(),
        "role": format!("{:?}", n.role()),
        "bounds": [x, y, w, h],
        "focused": focus == Some(id),
        "clickable": n.supports_action(Action::Click) && !n.is_disabled(),
        "hit": position.is_some(),
    });
    if let Some(selected) = n.is_selected() {
        value["selected"] = json!(selected);
    }
    if let Some(expanded) = n.is_expanded() {
        value["expanded"] = json!(expanded);
    }
    if let Some(toggled) = n.toggled() {
        value["toggled"] = json!(format!("{toggled:?}"));
    }
    if let Some(text) = n.value().filter(|_| n.role() != Role::PasswordInput) {
        value["value"] = json!(text);
    }
    if n.is_disabled()
        || (matches!(n.role(), Role::Button | Role::MenuItem) && !n.supports_action(Action::Click))
    {
        value["disabled"] = json!(true);
    }
    compute_guard_token(&mut value, root, focus, context);
    value["children"] = json!(n
        .children()
        .iter()
        .map(|c| c.0.to_string())
        .collect::<Vec<_>>());
    Some((value, position))
}

fn compute_guard_token(value: &mut Value, root: bool, focus: Option<NodeId>, context: &Value) {
    if root {
        value["focus_key"] = json!(focus.map(|f| f.0.to_string()));
    }
    let tok = token(&(&*value, context));
    value["token"] = json!(tok);
}

fn mouse_move(w: &mut Window, cx: &mut App, position: Position, held: bool) {
    w.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: held.then_some(MouseButton::Left),
            modifiers: Default::default(),
        }),
        cx,
    );
}

fn mouse_up(
    w: &mut Window,
    cx: &mut App,
    position: Position,
    button: MouseButton,
    click_count: usize,
) {
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button,
            click_count,
            modifiers: Default::default(),
        }),
        cx,
    );
}

pub fn act(
    w: &mut Window,
    cx: &mut App,
    op: Operation,
    guard: &Value,
    context: &Value,
) -> Result<Value> {
    let (tree, focus, frame) = w.ui_review_frame().ok_or_else(stale)?;
    let expected = guard["token"].as_str().ok_or_else(stale)?;
    let (node, position) = tree
        .nodes
        .iter()
        .find_map(|(key, n)| {
            let (val, pos) = control(w, *key, n, focus, context)?;
            (val["token"] == expected).then_some((val, pos))
        })
        .ok_or_else(stale)?;
    let position =
        || position.ok_or_else(|| PilotError::bad_request("Control has no exposed hit target"));
    match op {
        Operation::ListWindows {} | Operation::Observe { .. } => unreachable!(),
        Operation::Press { key } => {
            if node["role"] != "Window" && node["focused"] != true {
                return Err(PilotError::bad_request("Keyboard target is not focused"));
            }
            let key = Keystroke::parse(&key)
                .map_err(|_| PilotError::bad_request("Invalid GPUI keystroke"))?;
            crate::timeline::pilot(w, cx, &node, "press", Some(&key));
            w.dispatch_keystroke(key.clone(), cx);
            w.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
        }
        Operation::Type { text } => {
            if node["role"] != "TextInput"
                || node["focused"] != true
                || text.is_empty()
                || text.len() > 8192
            {
                return Err(PilotError::bad_request(
                    "Focus a plain text input first (1..8192 bytes)",
                ));
            }
            if !w.ui_review_input(&text, cx) {
                return Err(PilotError::bad_request("No input handler"));
            }
            crate::timeline::pilot(w, cx, &node, "type", None);
        }
        Operation::Resize { width, height } => {
            if node["role"] != "Window"
                || !(320.0..=4096.).contains(&width)
                || !(240.0..=3072.).contains(&height)
            {
                return Err(PilotError::bad_request(
                    "Expected a window and size within 320x240..4096x3072",
                ));
            }
            crate::timeline::pilot(w, cx, &node, "resize", None);
            w.resize(size(px(width), px(height)));
        }
        Operation::Hover {} => {
            let p = position()?;
            crate::timeline::pilot(w, cx, &node, "hover", None);
            mouse_move(w, cx, p, false);
        }
        Operation::Scroll { dx, dy } => {
            let p = position()?;
            crate::timeline::pilot(w, cx, &node, "scroll", None);
            mouse_move(w, cx, p, false);
            w.dispatch_event(
                PlatformInput::ScrollWheel(ScrollWheelEvent {
                    position: p,
                    delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
                    touch_phase: gpui::TouchPhase::Moved,
                    ..Default::default()
                }),
                cx,
            );
        }
        Operation::Click { .. } | Operation::Drag { .. } => {
            if node["disabled"] == true {
                return Err(PilotError::bad_request("Disabled control"));
            }
            let p = position()?;
            let button = if matches!(op, Operation::Click { right: true, .. }) {
                MouseButton::Right
            } else {
                MouseButton::Left
            };
            let count = if matches!(op, Operation::Click { double: true, .. }) {
                2
            } else {
                1
            };
            let end = if let Operation::Drag { dx, dy } = op {
                let end = p + point(px(dx), px(dy));
                if !Bounds::new(point(px(0.), px(0.)), w.viewport_size()).contains(&end) {
                    return Err(PilotError::bad_request("Drag would leave the test window"));
                }
                Some(end)
            } else {
                None
            };
            let action = if end.is_some() {
                "drag"
            } else if button == MouseButton::Right {
                "right_click"
            } else if count == 2 {
                "double_click"
            } else {
                "click"
            };
            crate::timeline::pilot(w, cx, &node, action, None);
            mouse_move(w, cx, p, false);
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: p,
                    button,
                    click_count: count,
                    first_mouse: false,
                    modifiers: Default::default(),
                }),
                cx,
            );
            if let Some(to) = end {
                let steps = (((to - p).magnitude() / 8.).ceil() as usize).clamp(8, 64);
                for step in 1..=steps {
                    mouse_move(w, cx, p + (to - p) * (step as f32 / steps as f32), true);
                    w.draw(cx).clear(cx);
                }
                mouse_up(w, cx, to, button, count);
            } else {
                mouse_up(w, cx, p, button, count);
            }
        }
    }
    w.refresh();
    Ok(json!({ "dispatched": true, "frame": frame }))
}

struct CapturedFrame {
    value: Value,
    base: Option<image::RgbaImage>,
    overlay: Option<CapturedLayer>,
}

fn observe_surface<H: UiReviewHost>(
    host: &H,
    surface: &HostSurface,
    cx: &mut App,
    capture: bool,
) -> Result<CapturedFrame> {
    let (layer, input) = match &surface.overlay {
        Some(ov) => (ov.layer, ov.window),
        None => (host.primary_layer(), surface.primary),
    };

    let context = host.guard_context(&surface.state);
    let mut base_origin: Option<(f32, f32, f32)> = None;
    let mut base_image = None;
    let mut overlay_layer = None;
    let mut nodes = Vec::new();
    let mut focus = "control";
    let mut frames = Vec::new();

    for handle in
        std::iter::once(surface.primary).chain((input != surface.primary).then_some(input))
    {
        let is_primary = handle == surface.primary;
        let is_input = handle == input;
        let ready = handle
            .update(cx, |view, window, cx| -> Result<bool> {
                inspect(window, cx, |window, cx| {
                    let Some((tree, focused, frame)) = window.ui_review_frame() else {
                        return Ok(false);
                    };
                    frames.push(frame);
                    let win_bounds = window.bounds();
                    if is_primary {
                        base_origin = Some((
                            f32::from(win_bounds.origin.x),
                            f32::from(win_bounds.origin.y),
                            window.scale_factor(),
                        ));
                    }
                    if is_input {
                        focus = host.focus_kind(&view, window, cx);
                        for (id, node) in &tree.nodes {
                            if let Some((value, _)) = control(window, *id, node, focused, &context)
                            {
                                nodes.push(value);
                            }
                        }
                    }
                    if capture {
                        let image = window
                            .render_to_image()
                            .map_err(|e| PilotError::failed(e.to_string()))?;
                        if is_primary {
                            base_image = Some(image);
                        } else if let Some((bx, by, scale)) = base_origin {
                            let offset_x =
                                ((f32::from(win_bounds.origin.x) - bx) * scale).round() as i32;
                            let offset_y =
                                ((f32::from(win_bounds.origin.y) - by) * scale).round() as i32;
                            overlay_layer = Some(CapturedLayer {
                                image,
                                offset_x,
                                offset_y,
                            });
                        }
                    }
                    Ok(true)
                })
            })
            .map_err(|_| stale())??;
        if !ready {
            return Ok(CapturedFrame {
                value: json!({ "ready": false }),
                base: None,
                overlay: None,
            });
        }
    }

    Ok(CapturedFrame {
        value: json!({
            "ready": true,
            "window": surface.primary.window_id().as_u64(),
            "surface": input.window_id().as_u64(),
            "layer": layer,
            "frame": frames.last(),
            "focus": focus,
            "nodes": nodes,
            "state": surface.state,
        }),
        base: base_image,
        overlay: overlay_layer,
    })
}

/// Handle a single UI review protocol request against `host`.
pub fn handle_request<H, F>(host: &H, mut params: Value, cx: &mut App, respond: F)
where
    H: UiReviewHost,
    F: FnOnce(Result<Value>) + Send + 'static,
{
    let guard = params
        .as_object_mut()
        .and_then(|map| map.remove("guard"))
        .unwrap_or_default();
    let target_window = match params.as_object_mut().and_then(|map| map.remove("window")) {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(id) => Some(id),
            None => {
                respond(Err(PilotError::bad_request(
                    "window must be an unsigned integer",
                )));
                return;
            }
        },
    };
    let op: Operation = match serde_json::from_value(params) {
        Ok(op) => op,
        Err(e) => {
            respond(Err(PilotError::bad_request(e.to_string())));
            return;
        }
    };
    if matches!(op, Operation::ListWindows {}) {
        respond(Ok(json!({ "windows": host.list_windows(cx) })));
        return;
    }
    let surface = match host.surface_for_window(target_window, cx) {
        Ok(s) => s,
        Err(e) => {
            respond(Err(e));
            return;
        }
    };
    if let Operation::Observe { capture } = op {
        match observe_surface(host, &surface, cx, capture) {
            Ok(captured) => {
                let mut value = captured.value;
                let Some(base) = captured.base else {
                    respond(Ok(value));
                    return;
                };
                let overlay = captured.overlay;
                cx.background_executor()
                    .spawn(async move {
                        let reply = match encode(base, overlay) {
                            Ok(data) => {
                                value["png"] = Value::String(data);
                                Ok(value)
                            }
                            Err(err) => Err(err),
                        };
                        respond(reply);
                    })
                    .detach();
            }
            Err(e) => respond(Err(e)),
        }
        return;
    }

    let input = surface
        .overlay
        .as_ref()
        .map_or(surface.primary, |ov| ov.window);
    if guard["surface"] != input.window_id().as_u64()
        || (matches!(op, Operation::Resize { .. }) && surface.primary != input)
    {
        respond(Err(stale()));
        return;
    }
    let context = host.guard_context(&surface.state);
    let reply = input
        .update(cx, |_, w, cx| {
            inspect(w, cx, |w, cx| act(w, cx, op, &guard, &context))
        })
        .map_err(|_| stale())
        .and_then(|r| r);
    respond(reply);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_token_tracks_focus_key_on_window_and_guard_context() {
        let base = json!({
            "key": "1",
            "id": "window",
            "role": "Window",
            "bounds": [0.0, 0.0, 800.0, 600.0],
            "focused": false,
        });
        let ctx_a = json!({ "tab_id": 1, "layer": "browser" });
        let ctx_b = json!({ "tab_id": 2, "layer": "browser" });

        let mut win_a = base.clone();
        compute_guard_token(&mut win_a, true, Some(NodeId(10)), &ctx_a);
        assert_eq!(win_a["focus_key"], json!("10"));

        let mut win_a_repeat = base.clone();
        compute_guard_token(&mut win_a_repeat, true, Some(NodeId(10)), &ctx_a);
        assert_eq!(win_a["token"], win_a_repeat["token"]);

        let mut win_focus_changed = base.clone();
        compute_guard_token(&mut win_focus_changed, true, Some(NodeId(20)), &ctx_a);
        assert_eq!(win_focus_changed["focus_key"], json!("20"));
        assert_ne!(win_a["token"], win_focus_changed["token"]);

        let mut win_unfocused = base.clone();
        compute_guard_token(&mut win_unfocused, true, None, &ctx_a);
        assert_eq!(win_unfocused["focus_key"], Value::Null);
        assert_ne!(win_a["token"], win_unfocused["token"]);

        let mut win_ctx_changed = base.clone();
        compute_guard_token(&mut win_ctx_changed, true, Some(NodeId(10)), &ctx_b);
        assert_ne!(win_a["token"], win_ctx_changed["token"]);

        // Non-root controls omit focus_key and are unaffected by focus changes on other nodes,
        // while still being invalidated by guard_context changes.
        let mut child_a = base.clone();
        compute_guard_token(&mut child_a, false, Some(NodeId(10)), &ctx_a);
        assert!(child_a.get("focus_key").is_none());

        let mut child_other_focus = base.clone();
        compute_guard_token(&mut child_other_focus, false, Some(NodeId(20)), &ctx_a);
        assert_eq!(child_a["token"], child_other_focus["token"]);

        let mut child_ctx_changed = base;
        compute_guard_token(&mut child_ctx_changed, false, Some(NodeId(10)), &ctx_b);
        assert_ne!(child_a["token"], child_ctx_changed["token"]);
    }
}
