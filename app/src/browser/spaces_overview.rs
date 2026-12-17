//! Full-window Spaces Overview Gallery: a Mission-Control grid of every space
//! with miniature workspace thumbnails, quick switching, deletion, and
//! one-click space creation.

use std::{collections::HashMap, time::Duration};

use gpui::{
    div, prelude::*, px, relative, rgba, Animation, AnimationExt, AnyElement, App, BoxShadow,
    Context, ElementId, FocusHandle, FontWeight, ImageSource, KeyDownEvent, Keystroke, MouseButton,
    ObjectFit, Role, ScrollHandle, SharedString, Window,
};
use serde_json::{json, Value};

use super::{
    agent::{with_alpha, ToolbarAgentIndicator},
    home_url, BrowserWindow, Space, PULSE_FPS,
};
use crate::{
    i18n::{t, tf},
    style::*,
    url::display_host,
};

const OVERVIEW_H_PAD: f32 = 24.;
const OVERVIEW_GAP: f32 = 20.;
const OVERVIEW_ASPECT: f32 = 0.625;
const MIN_CARD_W: f32 = 280.;
const MAX_CARD_W: f32 = 680.;
const MAX_OVERVIEW_COLS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq)]
struct OverviewLayout {
    cols: usize,
    card_w: f32,
    card_h: f32,
}

fn compute_overview_layout(viewport_width: f32, space_count: usize) -> OverviewLayout {
    let avail_w = (viewport_width - OVERVIEW_H_PAD * 2.).max(1.);
    let total_items = space_count + 1;
    let max_cols = MAX_OVERVIEW_COLS.min(total_items);
    for cols in (1..=max_cols).rev() {
        let gaps = (cols.saturating_sub(1) as f32) * OVERVIEW_GAP;
        let candidate = ((avail_w - gaps) / cols as f32).floor();
        if candidate >= MIN_CARD_W {
            let card_w = candidate.min(MAX_CARD_W);
            return OverviewLayout {
                cols,
                card_w,
                card_h: (card_w * OVERVIEW_ASPECT).floor(),
            };
        }
    }

    let card_w = avail_w.min(MAX_CARD_W).floor().max(1.);
    OverviewLayout {
        cols: 1,
        card_w,
        card_h: (card_w * OVERVIEW_ASPECT).floor().max(1.),
    }
}

fn overview_space_tier(space: &Space) -> u8 {
    if space.control.as_ref().is_some_and(|c| c.needs_attention()) {
        0
    } else if space.is_agent_controlled() {
        1
    } else {
        2
    }
}

fn overview_display_order_by_tiers(tiers: impl IntoIterator<Item = u8>) -> Vec<usize> {
    let tiers: Vec<u8> = tiers.into_iter().collect();
    let mut order: Vec<usize> = (0..tiers.len()).collect();
    order.sort_by_key(|&idx| tiers[idx]);
    order
}

fn overview_display_order(spaces: &[Space]) -> Vec<usize> {
    overview_display_order_by_tiers(spaces.iter().map(overview_space_tier))
}

/// Picks `"<prefix> N"` starting from `existing_names.len() + 1` and skipping
/// any name already in use (after trimming).
pub(super) fn next_default_space_name<I, S>(existing_names: I, prefix: &str) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let existing: Vec<String> = existing_names
        .into_iter()
        .map(|s| s.as_ref().trim().to_string())
        .collect();
    let mut n = existing.len() + 1;
    loop {
        let candidate = format!("{prefix} {n}");
        if !existing.iter().any(|name| name == &candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Picks the first preset theme starting at `start_idx` not already used by
/// `existing_themes`, falling back to `start_idx % presets.len()` when all
/// presets are taken.
pub(super) fn next_unused_space_theme<'a>(
    existing_themes: impl IntoIterator<Item = &'a SpaceTheme>,
    start_idx: usize,
) -> SpaceTheme {
    let presets = crate::style::theme_presets();
    if presets.is_empty() {
        return crate::style::theme_preset(start_idx);
    }
    let existing: Vec<&SpaceTheme> = existing_themes.into_iter().collect();
    for offset in 0..presets.len() {
        let idx = (start_idx + offset) % presets.len();
        if !existing.iter().any(|theme| *theme == &presets[idx]) {
            return presets[idx].clone();
        }
    }
    presets[start_idx % presets.len()].clone()
}

/// Focus follows a Space even if an agent attention change reorders the grid.
#[derive(Default)]
pub(super) struct OverviewNavigation {
    cards: HashMap<u64, FocusHandle>,
    scroll: ScrollHandle,
}

/// Arrows move among existing Spaces only. Tab still reaches the separate
/// delete, close and create controls, and GPUI activates focused buttons on Enter.
fn overview_arrow_target(
    key: &Keystroke,
    position: usize,
    count: usize,
    cols: usize,
) -> Option<usize> {
    if key.modifiers.modified() || position >= count {
        return None;
    }
    let target = match key.key.as_str() {
        "left" => position.saturating_sub(1),
        "right" => (position + 1).min(count - 1),
        "up" if position >= cols => position - cols,
        "down" if position / cols < (count - 1) / cols => (position + cols).min(count - 1),
        "up" | "down" => position,
        _ => return None,
    };
    Some(target)
}

impl BrowserWindow {
    pub(super) fn toggle_spaces_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_spaces_overview_with_capture(window, cx);
        if self.previews.overview_opening {
            self.sync_agent_island(window, cx);
        }
    }

    pub(crate) fn is_normal_window(&self) -> bool {
        !self.is_agent() && !self.is_private() && !self.opening
    }

    pub(crate) fn dev_verify_open_tab(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab(url, window, cx);
    }

    pub(crate) fn dev_verify_toggle_overview(
        &mut self,
        open: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, bool) {
        match open {
            Some(true) => {
                if !self.spaces_overview {
                    self.open_spaces_overview_with_capture(window, cx);
                }
            }
            Some(false) => {
                if self.spaces_overview || self.previews.overview_opening {
                    self.close_spaces_overview(window, cx);
                }
            }
            None => self.toggle_spaces_overview(window, cx),
        }
        (self.spaces_overview, self.previews.overview_opening)
    }

    pub(crate) fn verify_window_snapshot(&self, cx: &App) -> Value {
        let spaces: Vec<Value> = self
            .spaces
            .iter()
            .map(|space| {
                let (preview_file_exists, preview_file_bytes) =
                    super::space_preview::preview_file_info(space.id);
                let mut loaded_tab_count = 0usize;
                let mut osr_tab_count = 0usize;
                let mut tab_urls = Vec::with_capacity(space.tabs.len() + space.favorites.len());
                for tab in space.favorites.iter().chain(&space.tabs) {
                    tab_urls.push(tab.url(cx));
                    if let Some(webview) = &tab.webview {
                        loaded_tab_count += 1;
                        if !webview.read(cx).is_windowed() {
                            osr_tab_count += 1;
                        }
                    }
                }
                json!({
                    "id": space.id,
                    "name": space.name,
                    "profile": space.profile,
                    "ownership": space.ownership().as_str(),
                    "created_for_task": space.control.as_ref().is_some_and(|c| c.created_for_task),
                    "is_agent": space.is_agent_controlled(),
                    "delivered_unread": space.delivered_unread,
                    "tab_count": space.tabs.len() + space.favorites.len(),
                    "loaded_tab_count": loaded_tab_count,
                    "osr_tab_count": osr_tab_count,
                    "tab_urls": tab_urls,
                    "has_preview_in_memory": self.previews.space_previews.contains_key(&space.id),
                    "preview_file_exists": preview_file_exists,
                    "preview_file_bytes": preview_file_bytes,
                })
            })
            .collect();
        let mut snapshot = self.verify_visible_state(cx);
        snapshot["spaces"] = Value::Array(spaces);
        snapshot
    }

    pub(crate) fn verify_visible_state(&self, cx: &App) -> Value {
        let active_space = self.spaces.get(self.current);
        let split_pane_count = match self.active_pane_count() {
            0 | 1 => 0,
            n => n,
        };
        let active_tab_id = self.active.map(|id| format!("t{id}"));
        let active_tab_url = self
            .active
            .and_then(|id| self.all_tabs().find(|tab| tab.id == id))
            .map(|tab| tab.url(cx));
        json!({
            "active_space_id": active_space.map(|s| s.id),
            "active_space_name": active_space.map(|s| s.name.as_str()).unwrap_or(""),
            "active_tab_id": active_tab_id,
            "active_tab_url": active_tab_url,
            "spaces_overview": self.spaces_overview,
            "overview_opening": self.previews.overview_opening,
            "hub_open": self.is_hub_open(),
            "split_pane_count": split_pane_count,
            "tab_count": active_space.map_or(0, |space| space.tabs.len() + space.favorites.len()),
            "sidebar_visible": !self.is_top_tabs() && self.sidebar_visible(),
            "tab_layout": if self.is_top_tabs() { "top" } else { "sidebar" },
            "panes": self.visible_pane_ids().into_iter().map(|id| format!("t{id}")).collect::<Vec<_>>(),
        })
    }

    pub(super) fn enter_spaces_overview_now(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.previews.overview_opening = false;
        self.spaces_overview = true;
        self.load_saved_space_previews(cx);
        for tab in self.all_tabs() {
            if let Some(webview) = &tab.webview {
                if webview.read(cx).is_windowed() {
                    webview.read(cx).set_hidden(true);
                }
            }
        }
        self.hide_all_split_webviews(cx);
        self.sync_agent_island(window, cx);
        let current = cx.focus_handle().tab_stop(true);
        window.focus(&current, cx);
        self.overview_nav.cards.insert(self.space().id, current);
        let layout =
            compute_overview_layout(f32::from(window.viewport_size().width), self.spaces.len());
        if let Some(position) = overview_display_order(&self.spaces)
            .iter()
            .position(|&i| i == self.current)
        {
            self.overview_nav
                .scroll
                .scroll_to_item(position / layout.cols);
        }
        cx.notify();
    }

    pub(super) fn close_spaces_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.previews.overview_opening = false;
        if !self.spaces_overview {
            self.clear_space_previews_if_not_overview(cx);
            self.sync_agent_island(window, cx);
            return;
        }
        self.spaces_overview = false;
        self.overview_nav = OverviewNavigation::default();
        self.clear_space_previews_in_memory(cx);
        if self.active.is_none() {
            let next = self
                .space()
                .last_active
                .filter(|id| self.in_view(*id))
                .or_else(|| self.most_recent_tab_in_view());
            if let Some(id) = next {
                self.activate(id, window, cx);
            }
        } else if let Some(tab) = self.active_tab() {
            if tab.crashed.is_none() {
                if let Some(webview) = &tab.webview {
                    webview.read(cx).set_hidden(false);
                }
            }
        }
        self.sync_agent_island(window, cx);
        cx.notify();
    }

    pub(super) fn create_quick_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_idx = self.spaces.len();
        let name = next_default_space_name(
            self.spaces.iter().map(|s| s.name.as_str()),
            crate::i18n::t("空间", "Space"),
        );
        let theme = next_unused_space_theme(self.spaces.iter().map(|s| &s.theme), new_idx);
        let space = Space::new(crate::prefs::new_space_id(), name, "", theme);
        self.spaces.push(space);
        self.save_spaces(cx);
        self.close_spaces_overview(window, cx);
        self.enter_space(new_idx, None, window, cx);
        self.open_tab(home_url(), window, cx);
    }

    pub(super) fn render_spaces_overview(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.spaces.len();
        let indicator = self.toolbar_agent_indicator();
        let title = tf(
            || format!("{count} 个空间"),
            || format!("{count} {}", if count == 1 { "Space" } else { "Spaces" }),
        );
        let title = if indicator.count > 0 {
            format!("{title} · {}", indicator.summary())
        } else {
            title
        };
        let layout = compute_overview_layout(f32::from(window.viewport_size().width), count);

        let header = div()
            .w_full()
            .h(px(56.))
            .flex_shrink_0()
            .px(px(20.))
            .flex()
            .items_center()
            .justify_between()
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .child(div().w(px(32.)).flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(colors().text))
                    .child(title),
            )
            .child(
                div()
                    .id("spaces-overview-close")
                    .role(Role::Button)
                    .aria_label(crate::i18n::t("关闭空间概览", "Close Spaces Overview"))
                    .tab_index(0)
                    .focus_visible(|style| style.shadow(focus_ring()))
                    .size(px(32.))
                    .flex_shrink_0()
                    .rounded_full()
                    .when(indicator.waiting == 0, |btn| btn.bg(rgba(pill_active_bg())))
                    .hover(|style| style.bg(rgba(colors().glass_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_spaces_overview(window, cx);
                        this.focus_page(window, cx);
                    }))
                    .child(indicator.icon()),
            );

        let persisted_count = self.spaces.iter().filter(|s| s.should_persist()).count();
        let mut focus_order = Vec::with_capacity(count);
        let mut items: Vec<AnyElement> = overview_display_order(&self.spaces)
            .into_iter()
            .map(|index| {
                let space = &self.spaces[index];
                let focus = self
                    .overview_nav
                    .cards
                    .entry(space.id)
                    .or_insert_with(|| cx.focus_handle().tab_stop(true));
                focus_order.push(focus.clone());
                let deletable = !space.should_persist() || persisted_count > 1;
                self.render_space_card(index, space, layout.card_w, layout.card_h, deletable, cx)
            })
            .collect();
        items.push(self.render_add_space_card(layout.card_w, layout.card_h, cx));

        let mut rows: Vec<Vec<AnyElement>> = Vec::new();
        let mut current_row: Vec<AnyElement> = Vec::with_capacity(layout.cols);
        for item in items {
            if current_row.len() >= layout.cols {
                rows.push(current_row);
                current_row = Vec::with_capacity(layout.cols);
            }
            current_row.push(item);
        }
        if !current_row.is_empty() {
            rows.push(current_row);
        }

        let grid_w = (layout.cols as f32) * layout.card_w
            + (layout.cols.saturating_sub(1) as f32) * OVERVIEW_GAP;

        let gallery = div()
            .id("spaces-overview-grid")
            .flex()
            .flex_col()
            .items_center()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .px(px(OVERVIEW_H_PAD))
            .py(px(16.))
            .track_scroll(&self.overview_nav.scroll)
            .gap(px(OVERVIEW_GAP))
            .children(rows.into_iter().map(|row| {
                div()
                    .w(px(grid_w))
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(OVERVIEW_GAP))
                    .children(row)
            }));

        div()
            .id("spaces-overview-root")
            .role(Role::Group)
            .aria_label(t("空间概览", "Spaces Overview"))
            .tab_group()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let Some(position) = focus_order.iter().position(|card| card.is_focused(window))
                else {
                    return;
                };
                if let Some(next) = overview_arrow_target(
                    &event.keystroke,
                    position,
                    focus_order.len(),
                    layout.cols,
                ) {
                    window.focus(&focus_order[next], cx);
                    this.overview_nav.scroll.scroll_to_item(next / layout.cols);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(crate::style::canvas_bg()))
            .text_color(rgba(colors().text))
            .child(header)
            .child(gallery)
            .into_any_element()
    }

    fn render_space_card(
        &self,
        index: usize,
        space: &Space,
        card_w: f32,
        card_h: f32,
        can_delete: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_current = index == self.current;
        let preview = self.previews.space_previews.get(&space.id).cloned();

        let waiting = space.control.as_ref().is_some_and(|c| c.needs_attention());
        let agent_glow = space.control.as_ref().map(|_| {
            if waiting {
                attention_color()
            } else {
                super::agent::AGENT_AURORA_A
            }
        });
        let space_name = if space.name.is_empty() {
            crate::i18n::t("空间", "Space")
        } else {
            space.name.as_str()
        };
        let profile_label = space
            .control
            .as_ref()
            .and_then(|c| c.bound_space.as_ref())
            .map(|b| b.name.as_str())
            .unwrap_or_else(|| {
                space
                    .profile
                    .as_deref()
                    .unwrap_or_else(|| crate::i18n::t("个人", "Personal"))
            });
        let group_name = SharedString::from(format!("space-overview-card-{}", space.id));
        let space_id = space.id;
        let mut label = space_name.to_string();
        if is_current {
            label.push_str(crate::i18n::t("，当前空间", ", current space"));
        }
        if waiting {
            label.push_str(t("，待你处理", ", needs attention"));
        }

        let thumbnail = div()
            .id(ElementId::NamedInteger(
                "space-overview-card".into(),
                space.id,
            ))
            .role(Role::Button)
            .aria_label(label)
            .aria_selected(is_current)
            .track_focus(&self.overview_nav.cards[&space.id])
            .focus(|style| style.shadow(focus_ring()))
            .relative()
            .w(px(card_w))
            .h(px(card_h))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(rgba(crate::style::canvas_bg()))
            .flex()
            .cursor_pointer()
            .when_some(agent_glow, |card, glow| {
                card.border_2()
                    .border_color(rgba(super::agent::with_alpha(glow, 0xcc)))
                    .shadow(vec![gpui::BoxShadow {
                        color: rgba(super::agent::with_alpha(glow, 0x44)).into(),
                        offset: gpui::point(px(0.), px(0.)),
                        blur_radius: px(14.),
                        spread_radius: px(1.),
                        inset: false,
                    }])
            })
            .when(agent_glow.is_none() && is_current, |card| {
                card.border_2()
                    .border_color(rgba(crate::style::ring_active()))
            })
            .when(agent_glow.is_none() && !is_current, |card| {
                card.border_1()
                    .border_color(rgba(colors().stroke))
                    .hover(|style| style.border_color(rgba(crate::style::ring_active())))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(index) = this.spaces.iter().position(|s| s.id == space_id) {
                    this.close_spaces_overview(window, cx);
                    if index == this.current {
                        this.focus_page(window, cx);
                    } else {
                        this.enter_space(index, None, window, cx);
                    }
                }
            }));

        let thumbnail = if let Some(preview) = preview {
            // GPUI clips an image to its own radii. Follow the inner edge of
            // the card so a bright preview can't cover the status outline.
            let inset = if agent_glow.is_some() || is_current {
                2.
            } else {
                1.
            };
            thumbnail.child(
                gpui::img(ImageSource::Render(preview))
                    .size_full()
                    .rounded(px(12. - inset))
                    .object_fit(ObjectFit::Cover),
            )
        } else {
            let active_tab_id = if is_current {
                self.active.or(space.last_active)
            } else {
                space.last_active
            };
            let active_tab = active_tab_id
                .and_then(|id| {
                    space
                        .tabs
                        .iter()
                        .chain(&space.favorites)
                        .find(|tab| tab.id == id)
                })
                .or_else(|| space.tabs.first())
                .or_else(|| space.favorites.first());

            let mini_rail = div()
                .w(relative(0.24))
                .h_full()
                .flex_shrink_0()
                .bg(rgba(crate::style::rail_bg()))
                .border_r_1()
                .border_color(rgba(colors().stroke))
                .p(px(6.))
                .flex()
                .flex_col()
                .gap(px(3.))
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .mb(px(4.))
                        .child(crate::ui::status_dot(4., colors().stroke))
                        .child(crate::ui::status_dot(4., colors().stroke))
                        .child(crate::ui::status_dot(4., colors().stroke)),
                )
                .children(space.tabs.iter().take(5).map(|tab| {
                    let selected = active_tab_id == Some(tab.id);
                    let label = tab.label(cx);
                    div()
                        .w_full()
                        .h(px(14.))
                        .px(px(4.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .when(selected, |row| row.bg(rgba(crate::style::pill_active_bg())))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(8.))
                                .text_color(rgba(if selected {
                                    colors().text
                                } else {
                                    colors().text_faint
                                }))
                                .child(label),
                        )
                }));

            let top_bar_host = active_tab
                .map(|tab| {
                    let host = display_host(&tab.url(cx));
                    if host.is_empty() {
                        tab.label(cx)
                    } else {
                        host
                    }
                })
                .unwrap_or_else(|| crate::i18n::t("新标签页", "New Tab").to_string());

            let mini_content = match active_tab {
                Some(tab) => {
                    let tab_title = tab.label(cx);
                    let tab_host = display_host(&tab.url(cx));
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(4.))
                        .overflow_hidden()
                        .child(
                            div()
                                .max_w_full()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgba(colors().text))
                                .child(tab_title),
                        )
                        .when(!tab_host.is_empty(), |box_el| {
                            box_el.child(
                                div()
                                    .max_w_full()
                                    .truncate()
                                    .text_size(px(10.))
                                    .text_color(rgba(colors().text_faint))
                                    .child(tab_host),
                            )
                        })
                }
                None => div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgba(colors().text_dim))
                            .child(crate::brand::SHORT_NAME),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgba(colors().text_faint))
                            .child(crate::i18n::t("新标签页", "New Tab")),
                    ),
            };

            let mini_workspace = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(rgba(crate::style::canvas_bg()))
                .child(
                    div()
                        .w_full()
                        .h(px(18.))
                        .flex_shrink_0()
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(rgba(colors().stroke))
                        .bg(rgba(crate::style::rail_bg()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(8.))
                                .text_color(rgba(colors().text_faint))
                                .child(top_bar_host),
                        ),
                )
                .child(mini_content);

            thumbnail.child(mini_rail).child(mini_workspace)
        };
        // Keep the delete action separate from the card in the accessibility
        // tree, and reveal it on keyboard focus as well as pointer hover.
        let thumbnail = div()
            .relative()
            .group(group_name.clone())
            .w(px(card_w))
            .h(px(card_h))
            .child(thumbnail)
            .when(can_delete, |card| {
                card.child(
                    div()
                        .absolute()
                        .top(px(6.))
                        .right(px(6.))
                        .id(ElementId::NamedInteger(
                            "space-overview-delete".into(),
                            space.id,
                        ))
                        .role(Role::Button)
                        .aria_label(crate::i18n::tf(
                            || format!("删除空间“{space_name}”"),
                            || format!("Delete space “{space_name}”"),
                        ))
                        .tab_index(0)
                        .opacity(0.)
                        .group_hover(group_name, |style| style.opacity(1.))
                        .focus(|style| {
                            style
                                .opacity(1.)
                                .border_color(rgba(crate::style::ring_active()))
                        })
                        .size(px(24.))
                        .rounded_full()
                        .bg(rgba(colors().menu))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_active)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if let Some(index) = this.spaces.iter().position(|s| s.id == space_id) {
                                this.confirm_delete_space(index, window, cx);
                            }
                        }))
                        .child(icon("x", rgba(colors().text_dim))),
                )
            });

        let delivered_unread = space.delivered_unread;
        let control = space.control.as_ref();
        let subtitle_task = control
            .filter(|c| !c.created_for_task)
            .and_then(|c| c.task_title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != space_name);
        let live_step = control
            .map(|c| {
                let doing = c.mark.doing().trim();
                if !doing.is_empty() {
                    doing
                } else {
                    c.last_step.trim()
                }
            })
            .filter(|s| !s.is_empty());
        let step_count = control.map_or(0, |c| c.step_count);
        let step_total = control.and_then(|c| c.step_total);
        let task_meta_text = match (subtitle_task, live_step) {
            (Some(task), Some(step)) => Some(format!("{task} · {step}")),
            (Some(task), None) => Some(task.to_string()),
            (None, Some(step)) => Some(step.to_string()),
            (None, None) => None,
        };
        let caption = div()
            .mt(px(8.))
            .px(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .text_xs()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(waiting, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .size(px(10.))
                                .rounded_full()
                                .border_2()
                                .border_color(rgba(attention_color()))
                                .shadow(vec![BoxShadow::new(
                                    px(0.),
                                    px(0.),
                                    rgba(with_alpha(attention_color(), 0x80)).into(),
                                )
                                .blur_radius(px(5.))]),
                        )
                    })
                    .when(delivered_unread && !waiting, |row| {
                        row.child(
                            div()
                                .w(px(6.))
                                .h(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(gpui::rgb(space.theme.accent())),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text))
                            .child(space_name.to_string()),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(px(card_w * 0.55))
                    .truncate()
                    .text_color(rgba(if waiting {
                        colors().text
                    } else {
                        colors().text_faint
                    }))
                    .child(if waiting {
                        format!("{} · {profile_label}", t("待你处理", "Needs attention"))
                    } else {
                        profile_label.to_string()
                    }),
            );

        let task_meta_row = (task_meta_text.is_some() || step_count > 0).then(|| {
            let tone = if waiting {
                super::agent::AGENT_WAIT
            } else {
                super::agent::AGENT_AURORA_A
            };
            let step_badge = step_count_label(step_count, step_total);
            div()
                .mt(px(3.))
                .px(px(4.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .text_size(px(11.))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_color(rgba(if waiting {
                            super::agent::AGENT_WAIT
                        } else {
                            colors().text_dim
                        }))
                        .child(task_meta_text.unwrap_or_default()),
                )
                .when_some(step_badge, |row, badge| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgba(with_alpha(tone, 0x1e)))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(if waiting {
                                super::agent::AGENT_WAIT
                            } else {
                                colors().text_dim
                            }))
                            .child(badge),
                    )
                })
        });

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(card_w))
            .child(thumbnail)
            .child(caption)
            .children(task_meta_row)
            .into_any_element()
    }

    fn render_add_space_card(
        &self,
        card_w: f32,
        card_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const ADD_CARD_GROUP: &str = "space-overview-add";

        div()
            .id("spaces-overview-add")
            .role(Role::Button)
            .tab_index(0)
            .focus(|style| {
                style
                    .border_2()
                    .border_color(rgba(crate::style::ring_active()))
            })
            .aria_label(crate::i18n::t("新建空间", "New Space"))
            .group(ADD_CARD_GROUP)
            .w(px(card_w))
            .h(px(card_h))
            .flex_shrink_0()
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(colors().stroke))
            .bg(rgba(crate::style::rail_bg()))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| {
                style
                    .border_color(rgba(crate::style::ring_active()))
                    .bg(rgba(colors().glass_hover))
            })
            .active(|style| style.bg(rgba(colors().glass_active)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.create_quick_space(window, cx);
            }))
            .child(
                gpui::svg()
                    .path(SharedString::from("icons/plus.svg"))
                    .size(px(28.))
                    .flex_shrink_0()
                    .text_color(rgba(colors().text_faint))
                    .group_hover(ADD_CARD_GROUP, |style| {
                        style.text_color(rgba(colors().text))
                    }),
            )
            .into_any_element()
    }
}

fn step_count_label(step_count: u32, step_total: Option<u32>) -> Option<String> {
    if step_count == 0 {
        return None;
    }
    Some(match step_total.filter(|&total| total > 0) {
        Some(total) => format!("{step_count}/{total}"),
        None => tf(
            || format!("{step_count} 步"),
            || {
                format!(
                    "{step_count} {}",
                    if step_count == 1 { "step" } else { "steps" }
                )
            },
        ),
    })
}

fn attention_color() -> u32 {
    if is_dark() {
        0xffd951ff
    } else {
        0xeab308ff
    }
}

impl ToolbarAgentIndicator {
    fn summary(self) -> String {
        let Self { count, waiting } = self;
        let agents = if count == 1 { "Agent" } else { "Agents" };
        if waiting > 0 {
            tf(
                || format!("{count} 个 Agent，{waiting} 个待你处理"),
                || format!("{count} {agents}, {waiting} awaiting input"),
            )
        } else {
            tf(
                || format!("{count} 个 Agent"),
                || format!("{count} {agents}"),
            )
        }
    }

    pub(super) fn label(self) -> SharedString {
        let title = t("空间概览", "Spaces Overview");
        if self.count == 0 {
            title.into()
        } else {
            format!("{title} · {}", self.summary()).into()
        }
    }

    pub(super) fn capsule(self) -> impl IntoElement {
        let is_waiting = self.waiting > 0;
        let count_text = if self.count > 99 {
            "99+".to_string()
        } else {
            self.count.to_string()
        };
        if is_waiting {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgba(super::agent::AGENT_WAIT))
                .child("!")
                .child(count_text)
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgba(colors().text))
                .child(crate::ui::status_dot(6., super::agent::AGENT_AURORA_A))
                .child(count_text)
        }
    }

    pub(super) fn icon(self) -> impl IntoElement {
        div()
            .relative()
            .size(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .when(self.waiting > 0, |icon| icon.child(attention_ring()))
            .when_else(
                self.count == 0,
                |icon| icon.child(sized_icon("layout-grid", 19., rgba(colors().text_dim))),
                |icon| icon.child(self.grid()),
            )
    }

    fn grid(self) -> impl IntoElement {
        let (side, cell, gap) = if self.count <= 4 {
            (2, 7., 3.)
        } else {
            (3, 5., 2.)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(gap))
            .children((0..side).map(|row| {
                div().flex().gap(px(gap)).children((0..side).map(|col| {
                    let index = row * side + col;
                    let tile = div().size(px(cell)).rounded(px(cell * 0.26));
                    let color = if index < self.waiting {
                        attention_color()
                    } else {
                        colors().accent
                    };
                    // Smaller cells would be hard to count. Keep the exact total
                    // in the tooltip, accessible name and overview title.
                    if index == 8 && self.count > 9 {
                        tile.flex()
                            .items_center()
                            .justify_center()
                            .child(div().absolute().h(px(1.5)).w_full().bg(rgba(color)))
                            .child(div().absolute().w(px(1.5)).h_full().bg(rgba(color)))
                    } else if index < self.waiting {
                        tile.rounded_full().bg(rgba(color))
                    } else if index < self.count {
                        tile.bg(rgba(color))
                    } else {
                        tile.border_1().border_color(rgba(colors().text_faint))
                    }
                }))
            }))
    }
}

/// Only outstanding handoffs and approvals animate. The outline remains visible
/// even in the dimmest frame and when GPUI suppresses motion.
fn attention_ring() -> impl IntoElement {
    let gold = attention_color();
    div()
        .absolute()
        .inset_0()
        .rounded_full()
        .border_1()
        .border_color(rgba(gold))
        .with_animation(
            "spaces-attention-ring",
            Animation::new(Duration::from_millis(2400))
                .repeat()
                .with_easing(gpui::ease_in_out)
                .with_max_fps(PULSE_FPS),
            move |ring, delta| {
                let pulse = 1. - (2. * delta - 1.).abs();
                ring.bg(rgba(with_alpha(gold, (18. + 24. * pulse) as u8)))
                    .shadow(vec![BoxShadow::new(
                        px(0.),
                        px(0.),
                        rgba(with_alpha(gold, (85. + 90. * pulse) as u8)).into(),
                    )
                    .blur_radius(px(5. + 4. * pulse))])
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_grid_never_overflows_available_width() {
        for viewport_width in [240., 480., 720., 800., 1000., 1280., 1440., 1600., 2000.] {
            let avail_w = (viewport_width - OVERVIEW_H_PAD * 2.).max(1.);
            for space_count in 0..=8 {
                let layout = compute_overview_layout(viewport_width, space_count);
                assert!(
                    layout.cols >= 1,
                    "expected cols >= 1 for viewport={viewport_width}, spaces={space_count}: {layout:?}"
                );
                assert!(
                    layout.cols <= MAX_OVERVIEW_COLS,
                    "expected cols <= {MAX_OVERVIEW_COLS} for viewport={viewport_width}, spaces={space_count}: {layout:?}"
                );
                assert!(
                    layout.cols <= space_count + 1,
                    "expected cols <= {} for viewport={viewport_width}, spaces={space_count}: {layout:?}",
                    space_count + 1
                );
                assert!(
                    layout.card_w <= MAX_CARD_W,
                    "expected card_w <= {MAX_CARD_W} for viewport={viewport_width}, spaces={space_count}: {layout:?}"
                );
                assert_eq!(
                    layout.card_h,
                    (layout.card_w * OVERVIEW_ASPECT).floor().max(1.),
                    "unexpected card_h for viewport={viewport_width}, spaces={space_count}: {layout:?}"
                );
                let row_w = (layout.cols as f32) * layout.card_w
                    + (layout.cols.saturating_sub(1) as f32) * OVERVIEW_GAP;
                assert!(
                    row_w <= avail_w,
                    "row width {row_w} exceeded avail_w {avail_w} for viewport={viewport_width}, spaces={space_count}: {layout:?}"
                );
            }
        }
    }

    #[test]
    fn small_space_counts_stay_single_row_on_desktop() {
        for viewport_width in [1280., 1440., 1920.] {
            for space_count in 0..=2 {
                let layout = compute_overview_layout(viewport_width, space_count);
                assert_eq!(
                    layout.cols,
                    space_count + 1,
                    "expected cols={} at viewport={viewport_width}, got {layout:?}",
                    space_count + 1
                );
            }
        }

        for viewport_width in [1440., 1920.] {
            let avail_w = viewport_width - OVERVIEW_H_PAD * 2.;
            let layout = compute_overview_layout(viewport_width, 2);
            let row_w = (layout.cols as f32) * layout.card_w
                + (layout.cols.saturating_sub(1) as f32) * OVERVIEW_GAP;
            assert!(
                row_w / avail_w >= 0.95,
                "expected >=95% width utilization at viewport={viewport_width}, got {:.1}% ({layout:?})",
                (row_w / avail_w) * 100.
            );
        }
    }

    #[test]
    fn narrow_viewports_wrap_to_preserve_card_readability() {
        let medium = compute_overview_layout(1000., 3);
        assert_eq!(medium.cols, 3);
        assert_eq!(medium.card_w, 304.);

        let compact = compute_overview_layout(720., 3);
        assert_eq!(compact.cols, 2);
        assert_eq!(compact.card_w, 326.);

        let phone = compute_overview_layout(480., 2);
        assert_eq!(phone.cols, 1);
        assert_eq!(phone.card_w, 432.);

        let narrow = compute_overview_layout(240., 2);
        assert_eq!(narrow.cols, 1);
        assert_eq!(narrow.card_w, 192.);
    }

    #[test]
    fn wide_viewports_cap_card_width_and_columns() {
        for space_count in [2, 5] {
            let layout = compute_overview_layout(2560., space_count);
            assert_eq!(layout.cols, MAX_OVERVIEW_COLS);
            assert_eq!(layout.card_w, MAX_CARD_W);
        }
    }

    #[test]
    fn overview_arrows_follow_grid_and_skip_the_create_button() {
        let target =
            |key, pos, cols| overview_arrow_target(&Keystroke::parse(key).unwrap(), pos, 5, cols);
        assert_eq!(target("right", 0, 3), Some(1));
        assert_eq!(target("left", 1, 3), Some(0));
        assert_eq!(target("down", 0, 3), Some(3));
        assert_eq!(target("down", 2, 3), Some(4));
        assert_eq!(target("up", 4, 3), Some(1));
        assert_eq!(target("up", 2, 3), Some(2));
        assert_eq!(target("right", 4, 3), Some(4));
        assert_eq!(target("down", 4, 3), Some(4));
        assert_eq!(target("down", 2, 1), Some(3));
        for key in ["cmd-right", "shift-down", "tab", "escape", "enter"] {
            assert_eq!(target(key, 1, 3), None);
        }
    }

    #[test]
    fn overview_display_order_preserves_user_space_indices() {
        assert_eq!(overview_display_order(&[]), Vec::<usize>::new());
        let spaces = vec![
            Space::new(1, "Work", "", theme_preset(0)),
            Space::new(2, "Personal", "", theme_preset(1)),
            Space::new(3, "Play", "", theme_preset(2)),
        ];
        assert_eq!(overview_display_order(&spaces), vec![0, 1, 2]);
        for (pos, &idx) in overview_display_order(&spaces).iter().enumerate() {
            assert_eq!(spaces[idx].id, (pos + 1) as u64);
        }
    }

    #[test]
    fn overview_display_order_ranks_attention_agent_user_and_preserves_tier_stability() {
        // Tiers: 0 = needs attention, 1 = working agent, 2 = regular user space.
        let tiers = [2, 1, 0, 2, 1, 0, 2];
        let order = overview_display_order_by_tiers(tiers);
        assert_eq!(order, vec![2, 5, 1, 4, 0, 3, 6]);
    }

    #[test]
    fn step_count_label_formats_compactly() {
        assert_eq!(step_count_label(0, None), None);
        assert_eq!(step_count_label(2, Some(4)).as_deref(), Some("2/4"));
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(step_count_label(1, None).as_deref(), Some("1 step"));
            assert_eq!(step_count_label(3, None).as_deref(), Some("3 steps"));
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(step_count_label(3, None).as_deref(), Some("3 步"));
        });
    }

    #[test]
    fn deleting_middle_space_avoids_duplicate_name_and_theme_on_next_create() {
        let mut spaces = vec![
            Space::new(1, "Space 1", "", theme_preset(0)),
            Space::new(2, "Space 2", "", theme_preset(1)),
            Space::new(3, "Space 3", "", theme_preset(2)),
        ];
        for id in [4u64, 5u64] {
            let idx = spaces.len();
            let name = next_default_space_name(spaces.iter().map(|s| s.name.as_str()), "Space");
            let theme = next_unused_space_theme(spaces.iter().map(|s| &s.theme), idx);
            spaces.push(Space::new(id, name, "", theme));
        }
        assert_eq!(spaces[3].name, "Space 4");
        assert_eq!(spaces[4].name, "Space 5");

        // Delete Space 4, leaving Space 5 behind.
        spaces.remove(3);
        let idx = spaces.len();
        let next_name = next_default_space_name(spaces.iter().map(|s| s.name.as_str()), "Space");
        let next_theme = next_unused_space_theme(spaces.iter().map(|s| &s.theme), idx);

        assert_eq!(next_name, "Space 6");
        assert!(spaces.iter().all(|s| s.theme != next_theme));
    }
}
