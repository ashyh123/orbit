//! Thin adapter connecting Sedna's `cli.sock` dev-verify gate to `gpui-pilot`.

use gpui::{AnyView, App, Window};
use gpui_pilot::{HostSurface, OverlaySurface, PilotError, UiReviewHost, WindowInfo};
use orbit_agent::protocol::Error;
use serde_json::json;

use super::{send_reply, Replies, Reply, Request};
use crate::browser::{browser_windows_front_first, BrowserWindow, SettingsWindow};

pub(super) fn available() -> bool {
    (cfg!(debug_assertions) || option_env!("ORBIT_LOCAL_PREVIEW").is_some())
        && crate::dev::var("ORBIT_DEV_UI_REVIEW").as_deref() == Ok("1")
        && crate::dev::var("ORBIT_DEV_VERIFY").as_deref() == Ok("1")
}

struct SednaUiReviewHost;

fn ordered_windows(cx: &App) -> Vec<gpui::AnyWindowHandle> {
    let mut ordered = cx.window_stack().unwrap_or_default();
    let mut seen: std::collections::HashSet<_> = ordered.iter().map(|h| h.window_id()).collect();
    for handle in cx.windows() {
        if seen.insert(handle.window_id()) {
            ordered.push(handle);
        }
    }
    ordered
}

fn guard_context(state: &serde_json::Value) -> serde_json::Value {
    BrowserWindow::review_guard_context(state)
}

impl UiReviewHost for SednaUiReviewHost {
    fn primary_layer(&self) -> &'static str {
        "browser"
    }

    fn guard_context(&self, state: &serde_json::Value) -> serde_json::Value {
        guard_context(state)
    }

    fn surface(&self, cx: &App) -> Result<HostSurface, PilotError> {
        let browser = browser_windows_front_first(cx)
            .find(|handle| {
                handle
                    .read(cx)
                    .is_ok_and(|window| window.is_normal_window())
            })
            .ok_or_else(|| PilotError::failed("No ordinary browser window"))?;
        let view = browser.read(cx).map_err(|_| {
            PilotError::stale_ref("Window, focus or control changed. Observe again.")
        })?;
        let overlay = view
            .review_overlay()
            .map(|(layer, window)| OverlaySurface { layer, window });
        let state = view.review_visible_state(cx);
        Ok(HostSurface {
            primary: browser.into(),
            overlay,
            state,
        })
    }

    fn list_windows(&self, cx: &App) -> Vec<WindowInfo> {
        let active_handle = cx.active_window();
        let stack = ordered_windows(cx);
        let mut out = Vec::new();
        for handle in stack {
            let focused = active_handle.is_some_and(|a| a == handle);
            if let Some(browser) = handle.downcast::<BrowserWindow>() {
                if let Ok(view) = browser.read(cx) {
                    if !view.is_agent() && !view.is_opening() {
                        let is_private = view.is_private();
                        let kind = if is_private { "private" } else { "browser" };
                        let fallback = if is_private { "Private" } else { "Sedna" };
                        let title = view.verify_visible_state(cx)["active_space_name"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(fallback)
                            .to_owned();
                        out.push(WindowInfo {
                            window: handle.window_id().as_u64(),
                            kind: kind.to_owned(),
                            title,
                            focused,
                            active: out.is_empty(),
                        });
                    }
                }
            } else if let Some(settings) = handle.downcast::<SettingsWindow>() {
                if settings.read(cx).is_ok() {
                    out.push(WindowInfo {
                        window: handle.window_id().as_u64(),
                        kind: "settings".to_owned(),
                        title: crate::i18n::t("设置", "Settings").to_owned(),
                        focused,
                        active: out.is_empty(),
                    });
                }
            }
        }
        out
    }

    fn surface_for_window(
        &self,
        window_id: Option<u64>,
        cx: &App,
    ) -> Result<HostSurface, PilotError> {
        let Some(id) = window_id else {
            return self.surface(cx);
        };
        let stack = ordered_windows(cx);
        for handle in stack {
            if handle.window_id().as_u64() != id {
                continue;
            }
            if let Some(browser) = handle.downcast::<BrowserWindow>() {
                let view = browser.read(cx).map_err(|_| {
                    PilotError::stale_ref(
                        "Requested window is no longer available. List windows again.",
                    )
                })?;
                if view.is_agent() || view.is_opening() {
                    break;
                }
                let overlay = view
                    .review_overlay()
                    .map(|(layer, window)| OverlaySurface { layer, window });
                return Ok(HostSurface {
                    primary: browser.into(),
                    overlay,
                    state: view.review_visible_state(cx),
                });
            }
            if let Some(settings) = handle.downcast::<SettingsWindow>() {
                let view = settings.read(cx).map_err(|_| {
                    PilotError::stale_ref(
                        "Requested window is no longer available. List windows again.",
                    )
                })?;
                return Ok(HostSurface {
                    primary: settings.into(),
                    overlay: None,
                    state: json!({
                        "window_kind": "settings",
                        "url": view.review_url(),
                    }),
                });
            }
        }
        Err(PilotError::stale_ref(
            "Requested window is no longer available. List windows again.",
        ))
    }

    fn focus_kind(&self, view: &AnyView, window: &Window, cx: &App) -> &'static str {
        view.clone()
            .downcast::<BrowserWindow>()
            .ok()
            .map_or("control", |root| root.read(cx).review_focus(window, cx))
    }
}

pub(super) fn handle(request: Request, replies: Replies, cx: &mut App) {
    let id = request.id;
    gpui_pilot::handle_request(&SednaUiReviewHost, request.params, cx, move |result| {
        let reply = match result {
            Ok(value) => Reply::ok(id, value),
            Err(err) => Reply::error(id, Error::new(err.code, err.message)),
        };
        send_reply(&replies, reply);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_guard_context_preserves_space_and_sanitizes_tab_url() {
        let host = SednaUiReviewHost;
        let ctx = host.guard_context(&json!({
            "window_kind": "browser",
            "active_space_id": 3,
            "active_tab_id": "t4",
            "active_tab_url": "https://token:pw@example.com/app?q=1#top",
            "spaces_overview": false,
            "panes": ["t4"],
        }));
        assert_eq!(ctx["window_kind"], "browser");
        assert_eq!(ctx["active_space_id"], 3);
        assert_eq!(ctx["active_tab_id"], "t4");
        assert_eq!(ctx["active_tab_url"], "https://example.com/app");
        assert_eq!(ctx["spaces_overview"], false);
        assert_eq!(ctx["panes"], json!(["t4"]));

        let private = guard_context(&json!({
            "window_kind": "private",
            "active_space_id": 3,
            "active_tab_id": "t4",
            "active_tab_url": "https://example.com/app",
            "spaces_overview": false,
            "panes": ["t4"],
        }));
        assert_eq!(private["window_kind"], "private");
        assert_ne!(private, ctx);

        let overview = guard_context(&json!({
            "window_kind": "browser",
            "active_space_id": 3,
            "active_tab_id": "t4",
            "active_tab_url": "https://example.com/app",
            "spaces_overview": true,
            "panes": ["t4"],
        }));
        assert_eq!(overview["spaces_overview"], true);
        assert!(overview["active_tab_url"].is_null());

        let missing_tab = guard_context(&json!({
            "window_kind": "browser",
            "active_space_id": 3,
            "active_tab_id": null,
            "active_tab_url": null,
            "spaces_overview": false,
            "panes": [],
        }));
        assert!(missing_tab["active_tab_id"].is_null());
        assert!(missing_tab["active_tab_url"].is_null());
    }
}
