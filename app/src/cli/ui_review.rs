//! Thin adapter connecting Sedna's `cli.sock` dev-verify gate to `gpui-pilot`.

use gpui::{AnyView, App, Window};
use gpui_pilot::{HostSurface, OverlaySurface, PilotError, UiReviewHost};
use orbit_agent::protocol::Error;

use super::{send_reply, Replies, Reply, Request};
use crate::browser::{browser_windows_front_first, BrowserWindow};

pub(super) fn available() -> bool {
    (cfg!(debug_assertions) || option_env!("ORBIT_LOCAL_PREVIEW").is_some())
        && crate::dev::var("ORBIT_DEV_UI_REVIEW").as_deref() == Ok("1")
        && crate::dev::var("ORBIT_DEV_VERIFY").as_deref() == Ok("1")
}

struct SednaUiReviewHost;

impl UiReviewHost for SednaUiReviewHost {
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
        let state = view.verify_visible_state(cx);
        Ok(HostSurface {
            primary: browser.into(),
            overlay,
            state,
        })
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
