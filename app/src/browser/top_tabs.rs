//! Universal horizontal top tab bar (`TabBarLayout::Top`), inspired by
//! standard desktop browsers (Chrome / Safari / Firefox) while preserving
//! Sedna's `14px` rounded main island and `6px` shell gutter.
//!
//! Deliberately minimal in v1: traffic lights on the left, compact pinned /
//! favorite icon pills, horizontally scrollable tabs (with inline audio mute
//! button only when audible/muted and a compact close button), `+` new tab,
//! and a one-click button to switch back to the vertical sidebar.

use gpui::{
    div, prelude::*, px, rgba, AnyElement, Context, ElementId, InteractiveElement, MouseButton,
    Role, SharedString,
};

use super::{BrowserWindow, Tab, MAIN_ISLAND_INSET};
use crate::{
    i18n::t,
    settings::TabBarLayout,
    style::{
        canvas_bg, colors, icon, main_island_border, ring_active, window_drag_handle,
        TRAFFIC_LIGHTS_WIDTH,
    },
};

/// Height of the top tab strip above the inset main browser island.
pub(super) const TOP_TAB_STRIP_HEIGHT: f32 = 38.;
/// macOS traffic-light origin `(x, y)` vertically centered in `TOP_TAB_STRIP_HEIGHT`.
pub(super) const TOP_TRAFFIC_LIGHTS_ORIGIN: (f32, f32) = (14., 11.);
/// Gap between the top tab strip and the inset main island below it.
pub(super) const TOP_TAB_ISLAND_GAP: f32 = 2.;

/// Extra vertical offset added above the 44px main-island toolbar when
/// `TabBarLayout::Top` is active (`0.0` in Sidebar mode).
pub(in crate::browser) fn top_tabs_extra_y(top_tabs: bool) -> f32 {
    if top_tabs {
        TOP_TAB_STRIP_HEIGHT + TOP_TAB_ISLAND_GAP
    } else {
        0.
    }
}

/// Effective Y baseline of the bottom edge of the 44px toolbar, used to
/// anchor extension popovers, popups, Hub, and install prompts.
pub(in crate::browser) fn toolbar_anchor_base_y() -> f32 {
    crate::style::TITLEBAR_HEIGHT
        + top_tabs_extra_y(crate::settings::current().tab_bar_layout == TabBarLayout::Top)
}

impl BrowserWindow {
    pub(super) fn is_top_tabs(&self) -> bool {
        crate::settings::current().tab_bar_layout == TabBarLayout::Top
    }

    /// Flips between vertical sidebar and horizontal top tab bar and saves it.
    pub(super) fn toggle_tab_bar_layout(&mut self, cx: &mut Context<Self>) {
        let mut next = (*crate::settings::current()).clone();
        next.tab_bar_layout = match next.tab_bar_layout {
            TabBarLayout::Sidebar => TabBarLayout::Top,
            TabBarLayout::Top => TabBarLayout::Sidebar,
        };
        if next.tab_bar_layout == TabBarLayout::Top {
            self.peeking = false;
            self.peek_task = None;
            self.sidebar_drag = None;
        }
        crate::settings::set(next);
        cx.notify();
    }

    /// Minimal one-click icon button to flip between Sidebar and Top Tabs.
    pub(super) fn render_layout_switch_button(
        &self,
        id: &'static str,
        to_top: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (icon_name, label) = if to_top {
            (
                "layout-sidebar-left-collapse",
                t("切换到顶部标签栏", "Switch to Top Tabs"),
            )
        } else {
            (
                "layout-sidebar-left-expand",
                t("切换到侧边栏", "Switch to Sidebar"),
            )
        };
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .active(|style| style.bg(rgba(colors().glass_active)))
            .focus_visible(|style| style.shadow(crate::style::focus_ring()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_tab_bar_layout(cx);
            }))
            .child(icon(icon_name, rgba(colors().text_dim)))
    }

    /// Renders the universal horizontal top tab strip on the window shell.
    pub(super) fn render_top_tab_strip(
        &self,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let space = self.space();
        let left_pad = if fullscreen {
            MAIN_ISLAND_INSET
        } else {
            TRAFFIC_LIGHTS_WIDTH
        };

        let mut pinned_items: Vec<AnyElement> = Vec::new();
        for tab in &space.favorites {
            pinned_items.push(self.render_top_pinned_tab(tab, cx));
        }
        for tab in &space.tabs {
            if tab.pinned {
                pinned_items.push(self.render_top_pinned_tab(tab, cx));
            }
        }
        let has_pinned = !pinned_items.is_empty();

        let regular_tabs: Vec<&Tab> = space.tabs.iter().filter(|tab| !tab.pinned).collect();
        let mut regular_items: Vec<AnyElement> = Vec::with_capacity(regular_tabs.len() * 2);
        for (idx, tab) in regular_tabs.iter().enumerate() {
            if idx > 0 {
                let prev_active = self.active == Some(regular_tabs[idx - 1].id);
                let cur_active = self.active == Some(tab.id);
                if !prev_active && !cur_active {
                    regular_items.push(
                        div()
                            .flex_shrink_0()
                            .w(px(1.))
                            .h(px(14.))
                            .bg(rgba(main_island_border()))
                            .into_any_element(),
                    );
                }
            }
            regular_items.push(self.render_top_regular_tab(tab, cx));
        }

        let new_tab_button = div()
            .id("top-new-tab")
            .role(Role::Button)
            .aria_label(t("新建标签页", "New Tab"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .active(|style| style.bg(rgba(colors().glass_active)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.open_new_tab_home(window, cx);
            }))
            .child(icon("plus", rgba(colors().text_dim)));

        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .w_full()
            .h(px(TOP_TAB_STRIP_HEIGHT))
            .pl(px(left_pad))
            .pr(px(MAIN_ISLAND_INSET))
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .child(
                div()
                    .id("top-tab-strip-scroll")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(3.))
                    .overflow_x_scroll()
                    .children(pinned_items)
                    .when(has_pinned, |strip| {
                        strip.child(
                            div()
                                .flex_shrink_0()
                                .w(px(1.))
                                .h(px(16.))
                                .mx(px(2.))
                                .bg(rgba(main_island_border())),
                        )
                    })
                    .children(regular_items)
                    .child(new_tab_button),
            )
            .child(self.render_layout_switch_button("switch-to-sidebar", false, cx))
    }

    fn render_top_pinned_tab(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let id = tab.id;
        let active = self.active == Some(id);
        let loading = tab
            .webview
            .as_ref()
            .is_some_and(|w| w.read(cx).is_loading());
        let title = SharedString::from(tab.name.clone().unwrap_or_else(|| tab.title(cx)));
        let mark_color: gpui::Hsla = rgba(if active {
            colors().text
        } else {
            colors().text_dim
        })
        .into();
        let mark = if loading {
            Self::render_loading_mark(id, mark_color)
        } else {
            Self::render_tab_icon(tab, mark_color)
        };
        div()
            .id(ElementId::NamedInteger("top-pin-tab".into(), id))
            .role(Role::Tab)
            .aria_label(title)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .w(px(32.))
            .h(px(28.))
            .rounded(px(9.))
            .cursor_pointer()
            .when(active, |el| {
                el.bg(rgba(canvas_bg()))
                    .border_1()
                    .border_color(rgba(main_island_border()))
            })
            .when(!active, |el| {
                el.hover(|style| style.bg(rgba(colors().glass_hover)))
            })
            .focus_visible(|style| style.border_1().border_color(rgba(ring_active())))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, _, cx| this.open_tab_menu(id, event, cx)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.activate(id, window, cx);
            }))
            .child(mark)
            .into_any_element()
    }

    fn render_top_regular_tab(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let id = tab.id;
        let active = self.active == Some(id);
        let loading = tab
            .webview
            .as_ref()
            .is_some_and(|w| w.read(cx).is_loading());
        let title = SharedString::from(tab.name.clone().unwrap_or_else(|| tab.title(cx)));
        let mark_color: gpui::Hsla = rgba(if active {
            colors().text
        } else {
            colors().text_dim
        })
        .into();
        let mark = if loading {
            Self::render_loading_mark(id, mark_color)
        } else {
            Self::render_tab_icon(tab, mark_color)
        };
        let audio_btn = self.render_audio_button(tab, cx);
        let close_group = SharedString::from(format!("top-tab-group-{id}"));
        let close_btn = div()
            .id(ElementId::NamedInteger("top-tab-close".into(), id))
            .role(Role::Button)
            .aria_label(t("关闭标签页", "Close Tab"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(18.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(!active, |btn| {
                btn.opacity(0.)
                    .group_hover(close_group.clone(), |btn| btn.opacity(1.))
            })
            .hover(|style| style.bg(rgba(colors().glass_active)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.close_tab(id, window, cx);
            }))
            .child(icon("x", rgba(colors().text_dim)));

        div()
            .id(ElementId::NamedInteger("top-tab".into(), id))
            .group(close_group)
            .role(Role::Tab)
            .aria_label(title.clone())
            .flex()
            .flex_1()
            .min_w(px(96.))
            .max_w(px(210.))
            .h(px(28.))
            .px(px(8.))
            .gap(px(6.))
            .items_center()
            .rounded(px(9.))
            .overflow_hidden()
            .cursor_pointer()
            .text_xs()
            .text_color(rgba(if active {
                colors().text
            } else {
                colors().text_dim
            }))
            .when(active, |el| {
                el.bg(rgba(canvas_bg()))
                    .border_1()
                    .border_color(rgba(main_island_border()))
            })
            .when(!active, |el| {
                el.hover(|style| style.bg(rgba(colors().glass_hover)))
            })
            .focus_visible(|style| style.border_1().border_color(rgba(ring_active())))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_tab(id, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, _, cx| this.open_tab_menu(id, event, cx)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.activate(id, window, cx);
            }))
            .child(mark)
            .child(div().flex_1().min_w_0().truncate().child(title))
            .children(audio_btn)
            .child(close_btn)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_tabs_extra_y_matches_layout() {
        assert_eq!(top_tabs_extra_y(false), 0.);
        assert_eq!(
            top_tabs_extra_y(true),
            TOP_TAB_STRIP_HEIGHT + TOP_TAB_ISLAND_GAP
        );
    }
}
