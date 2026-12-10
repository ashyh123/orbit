//! Shared GPUI chrome primitives and PopUp overlay host helpers.

use gpui::{
    div, prelude::*, px, relative, rgba, AnyElement, App, Bounds, Context, DisplayId, Div,
    ElementId, Entity, FocusHandle, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    Render, Result, Role, SharedString, Size, Stateful, Subscription, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use crate::{
    downloads::Item as DownloadItem,
    style::{colors, focus_ring, icon, pill_active_bg, ring_active},
};

/// A centered flex container (`flex().items_center().justify_center()`).
pub fn flex_center() -> Div {
    div().flex().items_center().justify_center()
}

/// Stops left-button mouse-down propagation so clicks inside a panel do not
/// reach its dismissible backdrop.
pub fn stop_click_prop<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Converts a 24-bit RGB color (`0xRRGGBB`) to an opaque 32-bit RGBA value (`0xRRGGBBFF`).
pub const fn rgb_to_rgba(rgb: u32) -> u32 {
    ((rgb & 0x00ff_ffff) << 8) | 0xff
}

/// A circular status indicator dot of `size_px` filled with `color` (RGBA).
pub fn status_dot(size_px: f32, color: u32) -> Div {
    div()
        .size(px(size_px))
        .rounded_full()
        .flex_shrink_0()
        .bg(rgba(color))
}

/// A small label that names a control under the pointer: what an
/// icon-only button does, since its picture alone may not say.
pub struct Tooltip {
    text: SharedString,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::style::menu_surface()
            .rounded(px(7.))
            .px(px(8.))
            .py(px(4.))
            .text_xs()
            .child(self.text.clone())
    }
}

/// A tooltip builder for `.tooltip(..)` that shows `text`.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    let text = text.into();
    move |_, cx| {
        let text = text.clone();
        cx.new(|_| Tooltip { text }).into()
    }
}

/// Names an icon-only control twice from one string: for VoiceOver
/// (`aria_label`) and for the pointer (a tooltip).
pub trait Labelled: StatefulInteractiveElement + Sized {
    fn labelled(self, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        self.aria_label(label.clone()).tooltip(tooltip(label))
    }
}

impl<E: StatefulInteractiveElement> Labelled for E {}

/// A square icon button with hover/active glass states when `enabled`.
pub fn icon_btn(
    id: impl Into<ElementId>,
    size_px: f32,
    radius_px: f32,
    label: &'static str,
    enabled: bool,
) -> Stateful<Div> {
    let base = div()
        .id(id.into())
        .role(Role::Button)
        .labelled(label)
        .focus_visible(|s| s.shadow(focus_ring()))
        .size(px(size_px))
        .rounded(px(radius_px))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center();
    if enabled {
        base.cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
    } else {
        base.opacity(0.4)
    }
}

/// A compact chip button with active/enabled states.
pub fn chip_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    enabled: bool,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focus_visible(|s| s.shadow(focus_ring()))
        .h(px(26.))
        .px(px(8.))
        .rounded(px(7.))
        .bg(rgba(if active {
            pill_active_bg()
        } else {
            colors().glass
        }))
        .border_1()
        .border_color(rgba(if active {
            ring_active()
        } else {
            colors().stroke
        }))
        .flex()
        .items_center()
        .gap(px(5.))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(if enabled {
            colors().text
        } else {
            colors().text_faint
        }));
    if enabled {
        base.cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
    } else {
        base.opacity(0.5)
    }
}

/// Shared download row used by both the sidebar (`downloads_ui`) and Hub.
pub fn render_download_row(
    row_id: impl Into<ElementId>,
    item: &DownloadItem,
    compact: bool,
    controls: Vec<AnyElement>,
    on_row_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(row_id.into())
        .role(Role::Group)
        .aria_label(SharedString::from(format!(
            "{}, {}",
            item.name(),
            item.status()
        )))
        .flex()
        .flex_col()
        .flex_shrink_0()
        .px(px(if compact { 6. } else { 8. }))
        .py(px(if compact { 3. } else { 5. }))
        .rounded(px(if compact { 7. } else { 10. }))
        .cursor_pointer()
        .hover(|s| s.bg(rgba(colors().glass_hover)))
        .on_click(on_row_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(icon("download", rgba(colors().text_dim)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgba(colors().text))
                                .child(SharedString::from(item.name())),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(colors().text_faint))
                                .child(SharedString::from(item.status())),
                        ),
                )
                .children(controls),
        )
        .children(item.is_active().then(|| {
            let done = item.progress().unwrap_or(0.);
            div()
                .mt_1()
                .h(px(3.))
                .w_full()
                .rounded(px(2.))
                .bg(rgba(colors().stroke))
                .child(
                    div()
                        .h_full()
                        .w(relative(done))
                        .rounded(px(2.))
                        .bg(rgba(colors().accent)),
                )
        }))
        .into_any_element()
}

/// Builds transparent `WindowKind::PopUp` options.
pub fn popup_window_options(
    bounds: Bounds<Pixels>,
    display_id: Option<DisplayId>,
    focus: bool,
    is_movable: bool,
    is_resizable: bool,
    window_min_size: Option<Size<Pixels>>,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus,
        show: true,
        kind: WindowKind::PopUp,
        is_movable,
        is_resizable,
        window_min_size,
        is_minimizable: false,
        display_id,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

/// Opens a transparent `WindowKind::PopUp` laid directly over `window` and
/// invokes `attach` on the root entity inside the new window.
pub fn open_popup_overlay<V: Render + 'static>(
    window: &Window,
    cx: &mut App,
    focus: bool,
    view: &Entity<V>,
    attach: impl FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Result<WindowHandle<V>> {
    let options = popup_window_options(
        window.bounds(),
        window.display(cx).map(|display| display.id()),
        focus,
        false,
        false,
        None,
    );
    let over = crate::window_chrome::screen_frame(window);
    let view = view.clone();
    cx.open_window(options, move |overlay_window, cx| {
        crate::window_chrome::lay_over(overlay_window, over, cx);
        view.update(cx, |v, cx| attach(v, overlay_window, cx));
        view
    })
}

/// Full-window transparent backdrop that dismisses on Escape or left-click.
pub fn dismissible_backdrop<V: 'static>(
    focus: &FocusHandle,
    cx: &mut Context<V>,
    on_dismiss: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
) -> Div {
    let on_key = on_dismiss.clone();
    div()
        .relative()
        .size_full()
        .track_focus(focus)
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" {
                on_key(this, window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                on_dismiss(this, window, cx);
            }),
        )
}

/// Observes window deactivation and runs `dismiss` when `should_dismiss` holds.
pub fn dismiss_on_deactivate<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    should_dismiss: impl Fn(&V) -> bool + 'static,
    dismiss: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Subscription {
    cx.observe_window_activation(window, move |this, window, cx| {
        if !window.is_window_active() && should_dismiss(this) {
            dismiss(this, cx);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_to_rgba_preserves_channels_with_opaque_alpha() {
        assert_eq!(rgb_to_rgba(0x7b9cff), 0x7b9c_ffff);
        assert_eq!(rgb_to_rgba(0x000000), 0x0000_00ff);
        assert_eq!(rgb_to_rgba(0xffffff), 0xffff_ffff);
        assert_eq!(rgb_to_rgba(0xaa12_3456), 0x1234_56ff);
    }
}
