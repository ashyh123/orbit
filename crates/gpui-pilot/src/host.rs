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

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct WindowInfo {
    pub window: u64,
    pub kind: String,
    pub title: String,
    pub focused: bool,
    pub active: bool,
}

pub trait UiReviewHost: Send + Sync + 'static {
    fn surface(&self, cx: &gpui::App) -> Result<HostSurface, PilotError>;

    /// Name reported for the main surface when no overlay receives input.
    fn primary_layer(&self) -> &'static str {
        "primary"
    }

    /// State identifying the view receiving an action. Hosts with frequently
    /// changing telemetry should return only the stable identity fields.
    fn guard_context(&self, state: &Value) -> Value {
        state.clone()
    }

    /// Explicitly opt in non-sensitive business state for persistent timelines.
    /// Omit URLs, titles, user-entered text, paths and private identifiers.
    fn timeline_state(&self, _state: &Value) -> Value {
        serde_json::json!({})
    }

    fn list_windows(&self, cx: &gpui::App) -> Vec<WindowInfo> {
        let Ok(surface) = self.surface(cx) else {
            return Vec::new();
        };
        let window = surface.primary.window_id().as_u64();
        let focused = cx.active_window().is_some_and(|a| a == surface.primary);
        vec![WindowInfo {
            window,
            kind: "primary".to_owned(),
            title: String::new(),
            focused,
            active: true,
        }]
    }

    fn surface_for_window(
        &self,
        window_id: Option<u64>,
        cx: &gpui::App,
    ) -> Result<HostSurface, PilotError> {
        let surface = self.surface(cx)?;
        if let Some(id) = window_id {
            if surface.primary.window_id().as_u64() != id {
                return Err(PilotError::stale_ref(
                    "Requested window is no longer available. List windows again.",
                ));
            }
        }
        Ok(surface)
    }

    fn focus_kind(
        &self,
        view: &gpui::AnyView,
        window: &gpui::Window,
        cx: &gpui::App,
    ) -> &'static str;
}
