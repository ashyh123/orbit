//! Accessible GPUI prompt renderer for offscreen UI review mode.
//!
//! Normal macOS launches keep native AppKit `NSAlert` sheets. When running
//! under `background_ui_review`, `NSAlert` is invisible to GPUI/AccessKit, so
//! hosts call [`install_prompt_builder`] to render prompts as an accessible
//! GPUI modal dialog instead.

use gpui::{
    div, px, rgba, App, AppContext as _, Context, ElementId, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, PromptButton,
    PromptHandle, PromptLevel, PromptResponse, Render, RenderablePromptHandle, Role,
    StatefulInteractiveElement, Styled, Window,
};

/// Installs the accessible GPUI prompt builder on `cx`.
pub fn install_prompt_builder(cx: &mut App) {
    cx.set_prompt_builder(render_prompt);
}

fn render_prompt(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let view = cx.new(|cx| PilotPromptView {
        level,
        message: message.to_string(),
        detail: detail.map(ToString::to_string),
        actions: actions.to_vec(),
        focus: cx.focus_handle(),
    });
    handle.with_view(view, window, cx)
}

/// Modal prompt dialog rendered inside the GPUI window tree.
pub struct PilotPromptView {
    level: PromptLevel,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
}

impl PilotPromptView {
    fn cancel_index(&self) -> Option<usize> {
        if let Some(ix) = self.actions.iter().position(PromptButton::is_cancel) {
            return Some(ix);
        }
        (self.actions.len() > 1).then_some(self.actions.len() - 1)
    }
}

impl EventEmitter<PromptResponse> for PilotPromptView {}

impl Focusable for PilotPromptView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PilotPromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_destructive = matches!(self.level, PromptLevel::Warning | PromptLevel::Critical);
        let cancel_index = self.cancel_index();

        let buttons = self
            .actions
            .iter()
            .enumerate()
            .map(|(ix, button)| {
                let is_primary = ix == 0;
                let bg = if is_primary && is_destructive {
                    rgba(0xdc2626ff)
                } else if is_primary {
                    rgba(0x2563ebff)
                } else {
                    rgba(0xf3f4f6ff)
                };
                let text = if is_primary {
                    rgba(0xffffffff)
                } else {
                    rgba(0x111827ff)
                };
                let border = if is_primary { bg } else { rgba(0xd1d5dbff) };
                div()
                    .id(ElementId::NamedInteger(
                        "gpui-pilot-prompt-button".into(),
                        ix as u64,
                    ))
                    .role(Role::Button)
                    .aria_label(button.label().clone())
                    .tab_index(0)
                    .cursor_pointer()
                    .px(px(14.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_color(text)
                    .text_size(px(13.0))
                    .child(button.label().clone())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PromptResponse(ix));
                        cx.stop_propagation();
                    }))
            })
            .collect::<Vec<_>>();

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000066))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("gpui-pilot-prompt")
                    .role(Role::Dialog)
                    .aria_label(self.message.clone())
                    .track_focus(&self.focus)
                    .w(px(360.0))
                    .max_w_full()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .rounded(px(12.0))
                    .bg(rgba(0xffffffff))
                    .border_1()
                    .border_color(rgba(0xe5e7ebff))
                    .shadow_lg()
                    .cursor_default()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => {
                                if let Some(ix) = cancel_index {
                                    cx.emit(PromptResponse(ix));
                                    cx.stop_propagation();
                                }
                            }
                            "enter" if !this.actions.is_empty() => {
                                cx.emit(PromptResponse(0));
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgba(0x111827ff))
                            .child(self.message.clone()),
                    )
                    .children(self.detail.clone().map(|detail| {
                        div()
                            .text_size(px(13.0))
                            .text_color(rgba(0x4b5563ff))
                            .child(detail)
                    }))
                    .child(
                        div()
                            .pt(px(6.0))
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .children(buttons),
                    ),
            )
    }
}
