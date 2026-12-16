//! Host adapter trait for exposing a GPUI application's primary window and optional overlay.

use serde_json::Value;

use crate::protocol::PilotError;

pub struct OverlaySurface {
    pub layer: &'static str,
    pub window: gpui::AnyWindowHandle,
}

pub struct HostSurface {
    pub primary: gpui::AnyWindowHandle,
    pub overlay: Option<OverlaySurface>,
    pub state: Value,
}

pub trait UiReviewHost: Send + Sync + 'static {
    fn surface(&self, cx: &gpui::App) -> Result<HostSurface, PilotError>;
    fn focus_kind(
        &self,
        view: &gpui::AnyView,
        window: &gpui::Window,
        cx: &gpui::App,
    ) -> &'static str;
}
