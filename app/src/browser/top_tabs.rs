//! Universal horizontal top tab bar (`TabBarLayout::Top`), inspired by
//! standard desktop browsers (Chrome / Safari / Firefox) while preserving
//! Sedna's `14px` rounded main island and `6px` shell gutter.
//!
//! Deliberately minimal in v1: traffic lights on the left, compact pinned /
//! favorite icon pills, horizontally scrollable tabs (with inline audio mute
//! button only when audible/muted and a compact close button), and `+` new tab.

use gpui::{
    div, prelude::*, px, rgba, AnyElement, Context, ElementId, InteractiveElement, MouseButton,
    Role, SharedString,
};

use super::{BrowserWindow, Tab, MAIN_ISLAND_INSET};
use crate::{
    i18n::t,
    settings::TabBarLayout,
    style::{
        canvas_bg, colors, edge_highlight, icon, main_island_border, pill_active_bg, ring_active,
        window_drag_handle, CONTROL_RADIUS, TRAFFIC_LIGHTS_WIDTH,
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

fn top_strip_icon_button(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
) -> gpui::Stateful<gpui::Div> {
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
        .child(icon(icon_name, rgba(colors().text_dim)))
}

impl BrowserWindow {
    pub(super) fn is_top_tabs(&self) -> bool {
        crate::settings::current().tab_bar_layout == TabBarLayout::Top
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
        let mut pinned_ids: Vec<u64> = Vec::new();
        for tab in &space.favorites {
            pinned_ids.push(tab.id);
            pinned_items.push(self.render_top_pinned_tab(tab, cx));
        }
        for tab in &space.tabs {
            if tab.pinned {
                pinned_ids.push(tab.id);
                pinned_items.push(self.render_top_pinned_tab(tab, cx));
            }
        }
        let has_pinned = !pinned_items.is_empty();

        let regular_tabs: Vec<&Tab> = space.tabs.iter().filter(|tab| !tab.pinned).collect();
        let regular_ids: Vec<u64> = regular_tabs.iter().map(|tab| tab.id).collect();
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

        if self.scroll_active_top_tab.replace(false) {
            if let Some(ix) = top_tab_scroll_child_index(&pinned_ids, &regular_ids, self.active) {
                self.top_tabs_scroll.scroll_to_item(ix);
            }
        }

        let new_tab_button =
            top_strip_icon_button("top-new-tab", "plus", t("新建标签页", "New Tab")).on_click(
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_new_tab_home(window, cx);
                }),
            );
        let toast_pill =
            (super::toast_placement(self.toast.is_some(), self.page_is_windowed(cx), true)
                == super::ToastPlacement::TopStrip)
                .then(|| self.toast.clone())
                .flatten()
                .map(|toast| {
                    div()
                        .id("top-strip-toast")
                        .role(Role::Status)
                        .aria_label(toast.clone())
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .h(px(24.))
                        .max_w(px(260.))
                        .px(px(10.))
                        .rounded_full()
                        .bg(rgba(canvas_bg()))
                        .border_1()
                        .border_color(rgba(main_island_border()))
                        .text_xs()
                        .text_color(rgba(colors().text))
                        .child(div().truncate().child(toast))
                });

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
                    .role(Role::TabList)
                    .aria_label(t("标签页", "Tabs"))
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(3.))
                    .overflow_x_scroll()
                    .track_scroll(&self.top_tabs_scroll)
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
            .children(toast_pill)
    }

    fn top_tab_shell(
        &self,
        tab: &Tab,
        prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> (gpui::Stateful<gpui::Div>, SharedString, AnyElement, bool) {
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
        let base = div()
            .id(ElementId::NamedInteger(prefix.into(), id))
            .role(Role::Tab)
            .aria_label(title.clone())
            .aria_selected(active)
            .flex()
            .items_center()
            .h(px(28.))
            .rounded(px(CONTROL_RADIUS))
            .cursor_pointer()
            .when(active, |el| {
                el.bg(rgba(pill_active_bg()))
                    .border_1()
                    .border_color(rgba(colors().stroke))
                    .shadow(vec![
                        edge_highlight(),
                        gpui::BoxShadow::new(px(0.), px(1.), rgba(colors().raised_shadow).into())
                            .blur_radius(px(4.)),
                    ])
            })
            .when(!active, |el| {
                el.hover(|style| style.bg(rgba(colors().glass_hover)))
            })
            .focus_visible(|style| style.border_1().border_color(rgba(ring_active())))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, window, cx| {
                    this.open_tab_menu(id, event, window, cx)
                }),
            )
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if this.is_renaming_tab(id) {
                        return;
                    }
                    if event.click_count() == 2 {
                        this.start_tab_rename(id, window, cx);
                    } else {
                        this.activate(id, window, cx);
                    }
                }),
            );
        (base, title, mark, active)
    }

    fn render_top_pinned_tab(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let renaming = self.is_renaming_tab(tab.id);
        let (base, _, mark, active) = self.top_tab_shell(tab, "top-pin-tab", cx);
        let base = base.flex_shrink_0().w(px(top_pinned_tab_width(renaming)));
        if renaming {
            base.px(px(8.))
                .gap(px(6.))
                .overflow_hidden()
                .text_xs()
                .text_color(rgba(if active {
                    colors().text
                } else {
                    colors().text_dim
                }))
                .child(mark)
                .child(self.render_single_tab_label(tab, cx))
                .into_any_element()
        } else {
            base.justify_center().child(mark).into_any_element()
        }
    }

    fn render_top_regular_tab(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let id = tab.id;
        let (base, _, mark, active) = self.top_tab_shell(tab, "top-tab", cx);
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

        base.group(close_group)
            .flex_1()
            .min_w(px(96.))
            .max_w(px(210.))
            .px(px(8.))
            .gap(px(6.))
            .overflow_hidden()
            .text_xs()
            .text_color(rgba(if active {
                colors().text
            } else {
                colors().text_dim
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_tab(id, window, cx);
                }),
            )
            .child(mark)
            .child(self.render_single_tab_label(tab, cx))
            .children(audio_btn)
            .child(close_btn)
            .into_any_element()
    }
}

pub(super) fn top_tab_scroll_child_index(
    pinned_ids: &[u64],
    regular_ids: &[u64],
    active_id: Option<u64>,
) -> Option<usize> {
    let active = active_id?;
    if let Some(pos) = pinned_ids.iter().position(|&id| id == active) {
        return Some(pos);
    }
    let mut child_ix = pinned_ids.len();
    if !pinned_ids.is_empty() {
        child_ix += 1;
    }
    for (idx, &id) in regular_ids.iter().enumerate() {
        if idx > 0 {
            let prev_active = regular_ids[idx - 1] == active;
            let cur_active = id == active;
            if !prev_active && !cur_active {
                child_ix += 1;
            }
        }
        if id == active {
            return Some(child_ix);
        }
        child_ix += 1;
    }
    None
}

fn top_pinned_tab_width(renaming: bool) -> f32 {
    if renaming {
        140.
    } else {
        32.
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

    #[test]
    fn top_pinned_tab_widens_while_renaming() {
        assert_eq!(top_pinned_tab_width(false), 32.);
        assert!(top_pinned_tab_width(true) > top_pinned_tab_width(false));
    }

    #[test]
    fn top_tab_scroll_child_index_accounts_for_pinned_and_dividers() {
        assert_eq!(top_tab_scroll_child_index(&[], &[1, 2, 3], None), None);
        assert_eq!(top_tab_scroll_child_index(&[], &[1, 2, 3], Some(99)), None);

        // No pinned tabs: [t1, div, t2, div, t3] with active hiding adjacent dividers.
        assert_eq!(
            top_tab_scroll_child_index(&[], &[1, 2, 3], Some(1)),
            Some(0)
        );
        assert_eq!(
            top_tab_scroll_child_index(&[], &[1, 2, 3], Some(2)),
            Some(1)
        );
        assert_eq!(
            top_tab_scroll_child_index(&[], &[1, 2, 3], Some(3)),
            Some(3)
        );

        // With 2 pinned tabs + 1 pinned divider before regular tabs:
        // [p10, p11, pin_div, t1, div, t2, div, t3]
        assert_eq!(
            top_tab_scroll_child_index(&[10, 11], &[1, 2, 3], Some(10)),
            Some(0)
        );
        assert_eq!(
            top_tab_scroll_child_index(&[10, 11], &[1, 2, 3], Some(11)),
            Some(1)
        );
        assert_eq!(
            top_tab_scroll_child_index(&[10, 11], &[1, 2, 3], Some(1)),
            Some(3)
        );
        assert_eq!(
            top_tab_scroll_child_index(&[10, 11], &[1, 2, 3], Some(2)),
            Some(4)
        );
        assert_eq!(
            top_tab_scroll_child_index(&[10, 11], &[1, 2, 3], Some(3)),
            Some(6)
        );
    }
}
