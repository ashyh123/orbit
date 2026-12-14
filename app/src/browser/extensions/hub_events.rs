//! Extension snapshot diffing, window-bounds refresh, sync scheduling, and event broadcast.

use std::collections::HashSet;

use gpui::{App, Context};
use serde_json::{json, Value};

use super::types::{changes, Snapshot, SYNC_DELAY, TAB_ID_RETRY};
use super::Hub;
use crate::extensions::access;

impl Hub {
    pub(super) fn snapshot(&self, cx: &App) -> Snapshot {
        let focused_page = self.focused_page_window(cx);
        let mut snapshot = Snapshot {
            focused: focused_page
                .or(self.focused_window(cx).map(|(id, _)| id))
                .unwrap_or(-1),
            ..Default::default()
        };
        for (id, handle) in &self.windows {
            let Ok(browser) = handle.read(cx) else {
                continue;
            };
            snapshot
                .tabs
                .extend(browser.extension_tabs(*id, &self.tab_ids, cx));
            let window = self.window_info(*id, "normal", *id == snapshot.focused);
            snapshot.windows.push(window);
        }
        self.add_page_windows(&mut snapshot, cx);
        snapshot
    }

    /// A window, as `chrome.windows` gives them out.
    pub(super) fn window_info(&self, id: i64, kind: &str, focused: bool) -> Value {
        let mut window = json!({
            "id": id,
            "focused": focused,
            "incognito": false,
            "type": kind,
            "state": "normal",
            "alwaysOnTop": false,
        });
        if let Some(bounds) = self.window_bounds.get(&id) {
            window["left"] = f32::from(bounds.origin.x).round().into();
            window["top"] = f32::from(bounds.origin.y).round().into();
            window["width"] = f32::from(bounds.size.width).round().into();
            window["height"] = f32::from(bounds.size.height).round().into();
        }
        window
    }

    pub(super) fn refresh_bounds(&mut self, cx: &mut App) {
        for (id, handle) in self.windows.clone() {
            if let Ok(bounds) = handle.update(cx, |_, window, _| window.bounds()) {
                self.window_bounds.insert(id, bounds);
            }
        }
        for window in &self.page_windows {
            if let Ok(bounds) = window.handle.update(cx, |_, window, _| window.bounds()) {
                self.window_bounds.insert(window.id, bounds);
            }
        }
    }

    pub(super) fn schedule_sync(&mut self, cx: &mut Context<Self>) {
        if self.extensions.is_empty() || self.sync.is_some() {
            return;
        }
        self.sync = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYNC_DELAY).await;
            this.update(cx, |this, cx| {
                this.sync = None;
                this.send_events(cx);
            })
            .ok();
        }));
    }

    /// Whether a loaded page's tab id has yet to be heard. If so, asks for
    /// them all again.
    pub(super) fn request_tab_ids(&self, cx: &App) -> bool {
        let unknown = self.windows.iter().any(|(_, handle)| {
            handle.read(cx).is_ok_and(|browser| {
                browser.has_page_without_tab_id(self.profile.as_deref(), &self.tab_ids, cx)
            })
        }) || self.has_page_window_without_tab_id(cx);
        if unknown {
            if let Some((core, _)) = &self.core {
                core.read(cx).eval("window.__orbitTargets?.()");
            }
        }
        unknown
    }

    /// Tells extensions what changed since last time.
    pub(super) fn send_events(&mut self, cx: &mut Context<Self>) {
        self.prune_windows(cx);
        let open: HashSet<i64> = self.windows.iter().map(|(id, _)| *id).collect();
        let closed_window_panels: Vec<_> = self
            .panels
            .keys()
            .filter(|key| !open.contains(&key.window_id))
            .copied()
            .collect();
        for key in closed_window_panels {
            self.close_panel(key, cx);
        }
        self.refresh_bounds(cx);
        if self.request_tab_ids(cx) {
            // Until it comes, or the core's page is up to answer.
            self.sync = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TAB_ID_RETRY).await;
                this.update(cx, |this, cx| {
                    this.sync = None;
                    this.send_events(cx);
                })
                .ok();
            }));
        }
        self.answer_later(cx);
        let now = self.snapshot(cx);
        if now == self.seen {
            return;
        }
        let events = changes(&self.seen, &now);
        self.prune_for_tabs(&now, cx);
        self.seen = now;
        for (name, args) in events {
            for extension in &self.extensions {
                let granted = self.granted_tabs(&extension.id);
                let Some(args) = access::event_for(name, &extension.info.access, &granted, &args)
                else {
                    continue;
                };
                let script = format!("window.__orbitEvent?.({}, {args})", Value::from(name));
                extension.host.read(cx).eval(&script);
            }
        }
    }

    /// Tells one extension of something only it should hear.
    pub(super) fn send_event(&self, extension: &str, name: &str, args: Value, cx: &App) {
        let script = format!("window.__orbitEvent?.({}, {args})", Value::from(name));
        if let Some(extension) = self.extension(extension) {
            extension.host.read(cx).eval(&script);
        }
    }
}
