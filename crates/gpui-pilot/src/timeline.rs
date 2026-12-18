//! Connection-scoped observation of one GPUI window and its current overlay.
//! A pending read is completed by events. Heartbeats never draw or sample the UI.
use crate::host::{HostSurface, UiReviewHost};
use crate::protocol::{diff, token, PilotError};
use gpui::{AnyWindowHandle, App, Global, Keystroke, PlatformInput, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const CAPACITY: usize = 128;
const MAX_EVENT: usize = 64 * 1024;
const SCROLL_THROTTLE_US: u64 = 100_000;
type Reply = Box<dyn FnOnce(Result<Value, PilotError>) + Send>;

#[derive(Default)]
struct Streams(HashMap<u64, Rc<Watch>>);
impl Global for Streams {}

#[derive(Default)]
struct Queue {
    seq: u64,
    delivered: u64,
    last_input: Option<u64>,
    last_t_us: u64,
    pending: Option<Reply>,
    events: VecDeque<Value>,
}

fn is_platform_scroll(row: &Value) -> bool {
    row["kind"] == "input" && row["source"] == "platform" && row["data"]["action"] == "scroll"
}

fn truncate_data(data: &Value) -> Value {
    let mut compact = serde_json::Map::new();
    compact.insert("truncated".into(), json!(true));
    if let Some(obj) = data.as_object() {
        for key in ["layer", "focus", "focused", "state"] {
            if let Some(val) = obj.get(key).filter(|v| !v.is_null()) {
                compact.insert(key.into(), val.clone());
            }
        }
    }
    Value::Object(compact)
}

fn stream_is_finished(closed: bool, queue: &Queue) -> bool {
    closed && queue.events.is_empty()
}

impl Queue {
    fn push(&mut self, mut row: Value) {
        if let Some(t_us) = row.get("t_us").and_then(Value::as_u64) {
            let monotonic = t_us.max(self.last_t_us);
            self.last_t_us = monotonic;
            row["t_us"] = json!(monotonic);
        }
        if is_platform_scroll(&row) {
            if let Some(prev) = self.events.back_mut().filter(|p| is_platform_scroll(p)) {
                if prev["surface"] == row["surface"]
                    && prev["data"]["target"] == row["data"]["target"]
                    && prev["data"]["unit"] == row["data"]["unit"]
                {
                    let dx = prev["data"]["dx"].as_f64().unwrap_or(0.0)
                        + row["data"]["dx"].as_f64().unwrap_or(0.0);
                    let dy = prev["data"]["dy"].as_f64().unwrap_or(0.0)
                        + row["data"]["dy"].as_f64().unwrap_or(0.0);
                    prev["data"]["dx"] = json!(dx);
                    prev["data"]["dy"] = json!(dy);
                    if let Some(t_us) = row.get("t_us").and_then(Value::as_u64) {
                        let prev_t = prev.get("t_us").and_then(Value::as_u64).unwrap_or(0);
                        prev["t_us"] = json!(prev_t.max(t_us));
                    }
                    let count = prev["data"]["coalesced"].as_u64().unwrap_or(1) + 1;
                    prev["data"]["coalesced"] = json!(count);
                    return;
                }
            }
        }
        self.seq += 1;
        row["seq"] = json!(self.seq);
        if row["kind"] == "input" {
            self.last_input = Some(self.seq);
        } else if let Some(last) = self.last_input {
            // Temporal adjacency only. It is not proof of causality.
            row["after_input"] = json!(last);
        }
        if row.to_string().len() > MAX_EVENT {
            row["data"] = truncate_data(&row["data"]);
            if row.to_string().len() > MAX_EVENT {
                row["data"] = json!({"truncated":true});
            }
        }
        if self.events.len() == CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(row);
        self.flush();
    }

    fn read(&mut self, after: u64, reply: Reply) {
        if after != self.delivered || self.pending.is_some() {
            reply(Err(PilotError::stale_ref(
                "Unexpected timeline cursor or concurrent read",
            )));
            return;
        }
        self.pending = Some(reply);
        if !self.events.is_empty() {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if let Some(reply) = self.pending.take() {
            let dropped = self.seq - self.delivered - self.events.len() as u64;
            self.delivered = self.seq;
            reply(Ok(
                json!({"cursor":self.seq,"dropped":dropped,"events":self.events.drain(..).collect::<Vec<_>>()}),
            ));
        }
    }
}

struct PendingScroll {
    surface: u64,
    target: Option<String>,
    unit: &'static str,
    dx: f64,
    dy: f64,
    started_at: u64,
    last_t_us: u64,
    coalesced: u64,
}

impl PendingScroll {
    fn into_event(self) -> (u64, u64, Value) {
        let mut data = json!({
            "action": "scroll",
            "target": self.target,
            "dx": self.dx,
            "dy": self.dy,
            "unit": self.unit,
        });
        if self.coalesced > 1 {
            data["coalesced"] = json!(self.coalesced);
        }
        (self.last_t_us, self.surface, data)
    }
}

// Coalesce repeated moves within the same control, but preserve drag onset
// even when a splitter follows the pointer and stays under it throughout.
#[derive(Default)]
struct Pointer {
    over: Option<String>,
    dragging: bool,
    scroll: Option<PendingScroll>,
}

impl Pointer {
    fn moved(&mut self, target: Option<String>, dragging: bool) -> Option<Value> {
        if self.over == target && self.dragging == dragging {
            return None;
        }
        self.over = target;
        self.dragging = dragging;
        Some(json!({"action":if dragging {"drag"} else {"hover"},"target":self.over}))
    }

    fn scrolled(
        &mut self,
        t_us: u64,
        surface: u64,
        target: Option<String>,
        unit: &'static str,
        dx: f64,
        dy: f64,
    ) -> Option<(u64, u64, Value)> {
        if let Some(pending) = &mut self.scroll {
            let same_stream =
                pending.surface == surface && pending.target == target && pending.unit == unit;
            if same_stream && t_us.saturating_sub(pending.started_at) < SCROLL_THROTTLE_US {
                pending.dx += dx;
                pending.dy += dy;
                pending.last_t_us = pending.last_t_us.max(t_us);
                pending.coalesced += 1;
                return None;
            }
        }
        self.scroll
            .replace(PendingScroll {
                surface,
                target,
                unit,
                dx,
                dy,
                started_at: t_us,
                last_t_us: t_us,
                coalesced: 1,
            })
            .map(PendingScroll::into_event)
    }

    fn take_scroll(&mut self) -> Option<(u64, u64, Value)> {
        self.scroll.take().map(PendingScroll::into_event)
    }
}

struct Watch {
    host: Arc<dyn UiReviewHost>,
    primary: AnyWindowHandle,
    overlay: Cell<Option<AnyWindowHandle>>,
    started: Instant,
    queue: RefCell<Queue>,
    previous: RefCell<Value>,
    scheduled: Cell<bool>,
    closed: Cell<bool>,
    pointer: RefCell<Pointer>,
    close_subscription: RefCell<Option<gpui::Subscription>>,
}

fn id(handle: AnyWindowHandle) -> u64 {
    handle.window_id().as_u64()
}

fn listener(handle: AnyWindowHandle, enabled: bool, cx: &mut App) {
    let _ = handle.update(cx, |_, w, _| {
        w.set_ui_review_listener(enabled.then_some(on_event));
    });
}

fn watching(w: &Window, cx: &App) -> Option<Rc<Watch>> {
    let handle = w.window_handle();
    cx.try_global::<Streams>()?
        .0
        .values()
        .find(|s| !s.closed.get() && (s.primary == handle || s.overlay.get() == Some(handle)))
        .cloned()
}

fn on_event(w: &Window, input: Option<&PlatformInput>, cx: &mut App) {
    if let Some(watch) = watching(w, cx) {
        if let Some(input) = input {
            watch.platform(w, input);
            // A stationary pointer may generate many move events. The draw hook
            // independently reports actual hover transitions.
            if matches!(
                input,
                PlatformInput::MouseMove(_) | PlatformInput::ScrollWheel(_)
            ) {
                return;
            }
        }
        watch.schedule(cx);
    }
}

impl Watch {
    fn is_finished(&self) -> bool {
        stream_is_finished(self.closed.get(), &self.queue.borrow())
    }

    fn emit_at(&self, t_us: u64, surface: u64, kind: &str, source: &str, data: Value) {
        self.queue.borrow_mut().push(json!({
            "t_us":t_us,
            "window":id(self.primary),"surface":surface,
            "kind":kind,"source":source,"data":data
        }));
    }

    fn emit(&self, surface: u64, kind: &str, source: &str, data: Value) {
        self.emit_at(
            self.started.elapsed().as_micros() as u64,
            surface,
            kind,
            source,
            data,
        );
    }

    fn flush_scroll(&self) {
        let pending = self.pointer.borrow_mut().take_scroll();
        if let Some((t_us, surface, data)) = pending {
            self.emit_at(t_us, surface, "input", "platform", data);
        }
    }

    fn schedule(self: &Rc<Self>, cx: &mut App) {
        if !self.closed.get() && !self.scheduled.replace(true) {
            let weak = Rc::downgrade(self);
            cx.defer(move |cx| {
                if let Some(watch) = weak.upgrade() {
                    watch.scheduled.set(false);
                    if !watch.closed.get() {
                        watch.observe(cx, false);
                    }
                }
            });
        }
    }

    fn observe(&self, cx: &mut App, initial: bool) {
        let Ok(surface) = self.host.surface_for_window(Some(id(self.primary)), cx) else {
            self.close(cx);
            return;
        };
        if surface.primary != self.primary || surface.state["window_kind"] == "private" {
            self.close(cx);
            return;
        }
        let next = surface.overlay.as_ref().map(|o| o.window);
        let old = self.overlay.replace(next);
        if old != next {
            if let Some(handle) = old {
                listener(handle, false, cx);
            }
            if let Some(handle) = next {
                listener(handle, true, cx);
            }
            self.flush_scroll();
            self.pointer.take();
        }
        let input = next.unwrap_or(self.primary);
        let Some(frame) = read_frame(self.host.as_ref(), &surface, cx, initial || old != next)
        else {
            return;
        };
        let mut previous = self.previous.borrow_mut();
        if *previous == frame {
            return;
        }
        let first = previous.is_null();
        let data = frame_change(&previous, &frame);
        *previous = frame;
        self.flush_scroll();
        self.emit(
            id(input),
            if first { "start" } else { "change" },
            "gpui",
            data,
        );
    }

    fn close(&self, cx: &mut App) {
        if !self.closed.replace(true) {
            listener(self.primary, false, cx);
            if let Some(overlay) = self.overlay.take() {
                listener(overlay, false, cx);
            }
            self.flush_scroll();
            self.emit(id(self.primary), "closed", "gpui", json!({}));
        }
    }
}

// Keep structural identifiers, never labels, text, addresses or arbitrary host state.
fn safe_id(s: &str) -> &str {
    if s.len() <= 96
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
    {
        s
    } else {
        "redacted"
    }
}

fn read_frame(
    host: &dyn UiReviewHost,
    surface: &HostSurface,
    cx: &mut App,
    redraw: bool,
) -> Option<Value> {
    let (layer, input) = surface
        .overlay
        .as_ref()
        .map_or((host.primary_layer(), surface.primary), |o| {
            (o.layer, o.window)
        });
    input
        .update(cx, |view, w, cx| {
            if redraw {
                w.draw(cx).clear(cx);
            }
            let (tree, focused, _) = w.ui_review_frame()?;
            let nodes: Vec<_> = tree
                .nodes
                .iter()
                .filter_map(|(key, n)| {
                    let (item, _) = crate::engine::control(w, *key, n, focused, &Value::Null)?;
                    Some(structural_node(item))
                })
                .collect();
            let state = host.timeline_state(&surface.state);
            let focus = host.focus_kind(&view, w, cx);
            Some(json!({
                "layer": layer, "surface": id(input), "focus": focus,
                "nodes": nodes, "state": state,
            }))
        })
        .ok()
        .flatten()
}

fn structural_node(mut item: Value) -> Value {
    item.as_object_mut().unwrap().remove("token");
    item["id"] = json!(safe_id(item["id"].as_str().unwrap_or_default()));
    for field in ["name", "value"] {
        if let Some(v) = item.get_mut(field) {
            *v = json!(token(v));
        }
    }
    item
}

fn frame_change(previous: &Value, frame: &Value) -> Value {
    let mut delta = diff(previous, frame);
    // Comparing fingerprints detects edits without putting text or stable
    // fingerprints (which can be dictionary-matched) on the event stream.
    for change in delta["changes"].as_array_mut().unwrap() {
        for field in ["name", "value"] {
            if change["fields"].get(field).is_some() {
                change["fields"][field] = json!("changed");
            }
        }
    }
    if previous.is_null() {
        delta["state"] = frame["state"].clone();
    }
    let nodes = frame["nodes"].as_array().unwrap();
    let focused = nodes
        .iter()
        .find(|n| n["focused"] == true)
        .map(|n| &n["id"]);
    let added: std::collections::HashSet<_> = delta["added"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let controls: Vec<_> = nodes
        .iter()
        .filter(|n| n["id"].as_str().is_some_and(|s| added.contains(s)))
        .map(|n| {
            let mut info = n.clone();
            info.as_object_mut().unwrap().retain(|k, _| {
                matches!(
                    k.as_str(),
                    "id" | "role"
                        | "bounds"
                        | "focused"
                        | "clickable"
                        | "hit"
                        | "selected"
                        | "expanded"
                        | "disabled"
                        | "toggled"
                )
            });
            info
        })
        .collect();
    json!({"layer":frame["layer"],"focus":frame["focus"],"focused":focused,"diff":delta,"controls":controls})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    op: String,
    window: Option<u64>,
    after: Option<u64>,
}

/// Called from the host's existing gated socket handler, using its connection ID.
pub fn request(
    connection: u64,
    host: Arc<dyn UiReviewHost>,
    params: Value,
    cx: &mut App,
    reply: Reply,
) {
    let Ok(read) = serde_json::from_value::<Read>(params) else {
        return reply(Err(PilotError::bad_request("Invalid timeline request")));
    };
    if read.op != "timeline" {
        return reply(Err(PilotError::bad_request("Expected timeline")));
    }
    if let Some(after) = read.after {
        let Some(watch) = cx.default_global::<Streams>().0.get(&connection).cloned() else {
            return reply(Err(PilotError::stale_ref("Begin a new timeline")));
        };
        if read
            .window
            .is_some_and(|target| target != id(watch.primary))
            || watch.is_finished()
        {
            return reply(Err(PilotError::stale_ref(
                "Timeline window changed or closed",
            )));
        }
        watch.queue.borrow_mut().read(after, reply);
        return;
    }
    let surface = match host.surface_for_window(read.window, cx) {
        Ok(surface) => surface,
        Err(e) => return reply(Err(e)),
    };
    let streams = &mut cx.default_global::<Streams>().0;
    if streams.get(&connection).is_some_and(|w| w.is_finished()) {
        streams.remove(&connection);
    }
    if streams.contains_key(&connection)
        || streams
            .values()
            .any(|s| !s.closed.get() && s.primary == surface.primary)
    {
        return reply(Err(PilotError::bad_request("Timeline already active")));
    }
    if surface.state["window_kind"] == "private"
        || read.window.is_some_and(|w| w != id(surface.primary))
    {
        return reply(Err(PilotError::bad_request("Choose a non-private window")));
    }
    let watch = Rc::new(Watch {
        primary: surface.primary,
        host,
        overlay: Cell::new(None),
        started: Instant::now(),
        queue: RefCell::default(),
        previous: RefCell::default(),
        scheduled: Cell::new(false),
        closed: Cell::new(false),
        pointer: RefCell::default(),
        close_subscription: RefCell::default(),
    });
    cx.default_global::<Streams>()
        .0
        .insert(connection, watch.clone());
    let weak = Rc::downgrade(&watch);
    *watch.close_subscription.borrow_mut() = Some(cx.on_window_closed(move |cx, closed| {
        if let Some(w) = weak.upgrade() {
            if w.primary.window_id() == closed {
                w.close(cx);
            } else if w.overlay.get().is_some_and(|o| o.window_id() == closed) {
                w.schedule(cx);
            }
        }
    }));
    listener(watch.primary, true, cx);
    watch.observe(cx, true);
    if watch.previous.borrow().is_null() {
        disconnect(connection, cx);
        return reply(Err(PilotError::failed("Timeline requires a ready window")));
    }
    watch.queue.borrow_mut().read(0, reply);
    let weak = Rc::downgrade(&watch);
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        let Some(watch) = weak.upgrade() else { break };
        watch.flush_scroll();
        watch.queue.borrow_mut().flush();
        if watch.closed.get() {
            break;
        }
    })
    .detach();
}

/// Remove listeners immediately on socket EOF, including when the CLI is interrupted.
pub fn disconnect(connection: u64, cx: &mut App) {
    if cx.has_global::<Streams>() {
        if let Some(w) = cx.global_mut::<Streams>().0.remove(&connection) {
            w.close(cx);
        }
    }
}

// Only named navigation keys and explicit command chords. No text, IME payload or key_char.
fn shortcut(k: &Keystroke) -> Option<String> {
    let m = k.modifiers;
    if !matches!(
        k.key.as_str(),
        "enter"
            | "escape"
            | "tab"
            | "left"
            | "right"
            | "up"
            | "down"
            | "pageup"
            | "pagedown"
            | "home"
            | "end"
            | "backspace"
            | "delete"
    ) && !((m.platform || m.control)
        && k.key.len() == 1
        && k.key.as_bytes()[0].is_ascii_graphic())
    {
        return None;
    }
    let mut parts = Vec::new();
    if m.platform {
        parts.push("cmd");
    }
    if m.control {
        parts.push("ctrl");
    }
    if m.alt {
        parts.push("alt");
    }
    if m.shift {
        parts.push("shift");
    }
    parts.push(&k.key);
    Some(parts.join("-"))
}

fn target(w: &Window, p: Option<gpui::Point<gpui::Pixels>>) -> Option<String> {
    let (tree, focus, _) = w.ui_review_frame()?;
    if let Some(pos) = p {
        tree.nodes
            .iter()
            .filter_map(|(key, _)| {
                let c = w.ui_review_control(*key)?;
                (c.bounds.contains(&pos) && w.ui_review_hit(*key, pos)).then_some(c)
            })
            .min_by_key(|c| {
                (
                    !c.handles_pointer,
                    (f32::from(c.bounds.size.width) * f32::from(c.bounds.size.height)) as u64,
                )
            })
            .map(|c| safe_id(&c.id).to_owned())
    } else {
        Some(safe_id(&w.ui_review_control(focus?)?.id).to_owned())
    }
}

impl Watch {
    fn platform(&self, w: &Window, e: &PlatformInput) {
        let data = match e {
            PlatformInput::KeyDown(event) => {
                let Some(key) = shortcut(&event.keystroke) else {
                    return;
                };
                json!({"action":"press","key":key,"target":target(w,None)})
            }
            PlatformInput::MouseDown(e) => {
                json!({"action":"pointer_down","button":format!("{:?}",e.button),"count":e.click_count,"target":target(w,Some(e.position))})
            }
            PlatformInput::MouseUp(e) => {
                self.pointer.borrow_mut().dragging = false;
                json!({"action":"pointer_up","button":format!("{:?}",e.button),"target":target(w,Some(e.position))})
            }
            PlatformInput::MouseExited(_) => {
                self.flush_scroll();
                self.pointer.take();
                json!({"action":"pointer_exit"})
            }
            PlatformInput::MouseMove(e) => {
                let Some(data) = self
                    .pointer
                    .borrow_mut()
                    .moved(target(w, Some(e.position)), e.pressed_button.is_some())
                else {
                    return;
                };
                data
            }
            PlatformInput::ScrollWheel(e) => {
                let d = e.delta.pixel_delta(gpui::px(1.));
                let t_us = self.started.elapsed().as_micros() as u64;
                let surface = id(w.window_handle());
                let unit = if e.delta.precise() { "px" } else { "lines" };
                let flushed = self.pointer.borrow_mut().scrolled(
                    t_us,
                    surface,
                    target(w, Some(e.position)),
                    unit,
                    f32::from(d.x) as f64,
                    f32::from(d.y) as f64,
                );
                if let Some((flushed_t, flushed_surface, data)) = flushed {
                    self.emit_at(flushed_t, flushed_surface, "input", "platform", data);
                }
                return;
            }
            _ => return,
        };
        self.flush_scroll();
        self.emit(id(w.window_handle()), "input", "platform", data);
    }
}

pub(crate) fn pilot(w: &Window, cx: &mut App, node: &Value, action: &str, key: Option<&Keystroke>) {
    if let Some(watch) = watching(w, cx) {
        let focused = key.and_then(|_| target(w, None));
        let target = focused
            .as_deref()
            .unwrap_or_else(|| safe_id(node["id"].as_str().unwrap_or_default()));
        watch.flush_scroll();
        watch.emit(
            id(w.window_handle()),
            "input",
            "pilot",
            json!({"action":action,"target":target,"key":key.and_then(shortcut)}),
        );
        watch.schedule(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn wait(q: &mut Queue, after: u64) -> mpsc::Receiver<Result<Value, PilotError>> {
        let (tx, rx) = mpsc::channel();
        q.read(after, Box::new(move |r| tx.send(r).unwrap()));
        rx
    }

    #[test]
    fn read_wakes_on_input_and_a_heartbeat_consumes_no_sequence_number() {
        let mut q = Queue::default();
        let waiting = wait(&mut q, 0);
        assert!(waiting.try_recv().is_err());
        assert_eq!(
            wait(&mut q, 0).recv().unwrap().unwrap_err().code,
            "stale_ref"
        );
        q.push(json!({"kind":"input"}));
        assert_eq!(waiting.recv().unwrap().unwrap()["cursor"], 1);
        let idle = wait(&mut q, 1);
        q.flush();
        assert_eq!(
            idle.recv().unwrap().unwrap(),
            json!({"cursor":1,"dropped":0,"events":[]})
        );
        q.push(json!({"kind":"change"}));
        assert_eq!(
            wait(&mut q, 0).recv().unwrap().unwrap_err().code,
            "stale_ref"
        );
        let batch = wait(&mut q, 1).recv().unwrap().unwrap();
        assert_eq!(batch["events"][0]["after_input"], 1);
        assert_eq!(batch["cursor"], 2);
    }

    #[test]
    fn slow_consumer_sees_an_explicit_gap_and_large_frames_are_bounded() {
        let mut q = Queue::default();
        for _ in 0..CAPACITY + 5 {
            q.push(json!({"kind":"change"}));
        }
        let batch = wait(&mut q, 0).recv().unwrap().unwrap();
        assert_eq!(batch["dropped"], 5);
        assert_eq!(batch["events"][0]["seq"], 6);
        assert_eq!(batch["events"].as_array().unwrap().len(), CAPACITY);
        q.push(json!({"kind":"change","data":{"controls":"a".repeat(MAX_EVENT)}}));
        assert_eq!(q.events[0]["data"], json!({"truncated":true}));
    }

    #[test]
    fn dragging_without_changing_target_is_a_new_input() {
        let mut pointer = Pointer::default();
        let splitter = || Some("splitter".to_owned());
        assert_eq!(pointer.moved(splitter(), false).unwrap()["action"], "hover");
        assert!(pointer.moved(splitter(), false).is_none());
        assert_eq!(pointer.moved(splitter(), true).unwrap()["action"], "drag");
        assert!(pointer.moved(splitter(), true).is_none());
        assert_eq!(pointer.moved(None, true).unwrap()["action"], "drag");
    }

    #[test]
    fn only_named_keys_and_command_chords_are_exported() {
        for key in ["x", "shift-x", "alt-x"] {
            assert!(shortcut(&Keystroke::parse(key).unwrap()).is_none());
        }
        for key in ["cmd-l", "escape", "cmd-shift-t", "ctrl-shift-s"] {
            assert_eq!(
                shortcut(&Keystroke::parse(key).unwrap()).as_deref(),
                Some(key)
            );
        }
    }

    #[test]
    fn start_and_changed_content_exclude_values_names_guards_and_fingerprints() {
        let frame = |text: &str| {
            json!({"surface":1,"nodes":[structural_node(json!({
                "key":"42","id":"https://example.com/secret","role":"TextInput","focused":true,
                "name":text,"value":text,"token":"secret","bounds":[0,0,1,1]
            }))]})
        };
        let initial = frame("secret1");
        let next = frame("secret2");
        let change = frame_change(&initial, &next);
        assert_eq!(change["diff"]["changes"][0]["fields"]["value"], "changed");
        let start = frame_change(&Value::Null, &initial);
        assert_eq!(start["controls"][0]["role"], "TextInput");
        assert_eq!(start["focused"], "redacted");
        for data in [start, change] {
            let wire = data.to_string();
            assert!(!wire.contains("secret"));
            for source in [&initial, &next] {
                assert!(!wire.contains(source["nodes"][0]["value"].as_str().unwrap()));
            }
        }
    }

    #[test]
    fn rapid_scroll_events_coalesce_without_dropping_or_breaking_order() {
        let mut q = Queue::default();
        for i in 0..200u64 {
            q.push(json!({
                "t_us": 1_000 + i * 10,
                "window": 1,
                "surface": 10,
                "kind": "input",
                "source": "platform",
                "data": {
                    "action": "scroll",
                    "target": "scroller",
                    "dx": 1.5,
                    "dy": -2.25,
                    "unit": "px"
                }
            }));
        }
        q.push(json!({
            "t_us": 4_000,
            "window": 1,
            "surface": 10,
            "kind": "input",
            "source": "platform",
            "data": {"action": "pointer_down", "button": "Left", "count": 1, "target": "btn"}
        }));
        q.push(json!({
            "t_us": 5_000,
            "window": 1,
            "surface": 10,
            "kind": "change",
            "source": "gpui",
            "data": {"layer": "primary"}
        }));

        let batch = wait(&mut q, 0).recv().unwrap().unwrap();
        assert_eq!(batch["dropped"], 0);
        let events = batch["events"].as_array().unwrap();
        assert_eq!(events.len(), 3);

        assert_eq!(events[0]["seq"], 1);
        assert_eq!(events[0]["t_us"], 1_000 + 199 * 10);
        assert_eq!(events[0]["data"]["dx"], 300.0);
        assert_eq!(events[0]["data"]["dy"], -450.0);
        assert_eq!(events[0]["data"]["coalesced"], 200);

        assert_eq!(events[1]["seq"], 2);
        assert_eq!(events[1]["data"]["action"], "pointer_down");
        assert_eq!(events[2]["seq"], 3);
        assert_eq!(events[2]["after_input"], 2);

        // Pointer throttle batches within 100ms and flushes on window/target/unit change.
        let mut pointer = Pointer::default();
        assert!(pointer
            .scrolled(1_000, 10, Some("scroller".into()), "px", 1.0, -2.0)
            .is_none());
        assert!(pointer
            .scrolled(50_000, 10, Some("scroller".into()), "px", 2.5, -3.0)
            .is_none());
        let (flushed_t, flushed_surface, flushed_data) = pointer
            .scrolled(101_000, 10, Some("scroller".into()), "px", 0.5, 1.0)
            .expect("100ms elapsed should flush prior batch");
        assert_eq!(flushed_t, 50_000);
        assert_eq!(flushed_surface, 10);
        assert_eq!(flushed_data["dx"], 3.5);
        assert_eq!(flushed_data["dy"], -5.0);
        assert_eq!(flushed_data["coalesced"], 2);

        let (flushed_t2, _, flushed_data2) = pointer
            .take_scroll()
            .expect("remaining scroll should flush on demand");
        assert_eq!(flushed_t2, 101_000);
        assert_eq!(flushed_data2["dx"], 0.5);
        assert_eq!(flushed_data2["dy"], 1.0);
        assert!(flushed_data2.get("coalesced").is_none());
    }

    #[test]
    fn closed_and_drained_stream_does_not_block_restart() {
        let mut q = Queue::default();
        assert!(!stream_is_finished(false, &q));

        q.push(json!({"kind": "closed", "data": {}}));
        assert!(!stream_is_finished(false, &q));
        assert!(!stream_is_finished(true, &q));

        let _ = wait(&mut q, 0).recv().unwrap().unwrap();
        assert!(stream_is_finished(true, &q));
    }

    #[test]
    fn oversized_event_preserves_metadata_and_redacts_safely() {
        let mut q = Queue::default();
        q.push(json!({
            "t_us": 1_000,
            "window": 1,
            "surface": 10,
            "kind": "start",
            "source": "gpui",
            "data": {
                "layer": "modal",
                "focus": "control",
                "focused": "addr_bar",
                "state": {"tab_count": 3},
                "name": "secret_user_label",
                "value": "secret_password",
                "controls": "a".repeat(MAX_EVENT)
            }
        }));
        let row = &q.events[0];
        let wire = row.to_string();
        assert!(wire.len() <= MAX_EVENT);
        assert_eq!(row["data"]["truncated"], true);
        assert_eq!(row["data"]["layer"], "modal");
        assert_eq!(row["data"]["focus"], "control");
        assert_eq!(row["data"]["focused"], "addr_bar");
        assert_eq!(row["data"]["state"], json!({"tab_count": 3}));
        assert!(!wire.contains("secret"));

        // Even if preserved metadata itself exceeds MAX_EVENT, fall back to {"truncated": true}.
        q.push(json!({
            "t_us": 2_000,
            "window": 1,
            "surface": 10,
            "kind": "change",
            "source": "gpui",
            "data": {
                "layer": "primary",
                "focus": "control",
                "state": {"huge": "x".repeat(MAX_EVENT)}
            }
        }));
        let fallback = &q.events[1];
        assert!(fallback.to_string().len() <= MAX_EVENT);
        assert_eq!(fallback["data"], json!({"truncated": true}));
    }
}
