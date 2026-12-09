//! Full-window Spaces Overview Gallery: a Mission-Control grid of every space
//! with miniature workspace thumbnails, quick switching, deletion, and
//! one-click space creation.

use gpui::{
    div, prelude::*, px, relative, rgba, AnyElement, App, Context, ElementId, FontWeight,
    ImageSource, MouseButton, ObjectFit, Role, SharedString, Window,
};
use serde_json::{json, Value};

use super::{home_url, BrowserWindow, Space};
use crate::{style::*, url::display_host};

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

impl BrowserWindow {
    pub(super) fn toggle_spaces_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_spaces_overview_with_capture(window, cx);
        if self.overview_opening {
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
                if self.spaces_overview || self.overview_opening {
                    self.close_spaces_overview(window, cx);
                }
            }
            None => self.toggle_spaces_overview(window, cx),
        }
        (self.spaces_overview, self.overview_opening)
    }

    pub(crate) fn verify_window_snapshot(&self, cx: &App) -> Value {
        let active_space = self.spaces.get(self.current);
        let split_pane_count = match self.active_pane_count() {
            0 | 1 => 0,
            n => n,
        };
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
                    "has_preview_in_memory": self.space_previews.contains_key(&space.id),
                    "preview_file_exists": preview_file_exists,
                    "preview_file_bytes": preview_file_bytes,
                })
            })
            .collect();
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
            "overview_opening": self.overview_opening,
            "hub_open": self.is_hub_open(),
            "split_pane_count": split_pane_count,
            "spaces": spaces,
        })
    }

    pub(super) fn enter_spaces_overview_now(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overview_opening = false;
        self.spaces_overview = true;
        self.load_saved_space_previews(cx);
        if let Some(webview) = self.active_webview() {
            webview.read(cx).set_hidden(true);
        }
        self.hide_all_split_webviews(cx);
        self.sync_agent_island(window, cx);
        window.focus(&self.root_focus, cx);
        cx.notify();
    }

    pub(super) fn close_spaces_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overview_opening = false;
        if !self.spaces_overview {
            self.clear_space_previews_if_not_overview(cx);
            self.sync_agent_island(window, cx);
            return;
        }
        self.spaces_overview = false;
        self.clear_space_previews_in_memory(cx);
        if let Some(tab) = self.active_tab() {
            if tab.crashed.is_none() {
                if let Some(webview) = tab.webview.as_ref() {
                    webview.read(cx).set_hidden(false);
                }
            }
        }
        self.sync_agent_island(window, cx);
        cx.notify();
    }

    pub(super) fn create_quick_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_idx = self.spaces.len();
        let presets_len = crate::style::theme_presets().len().max(1);
        let space = Space::new(
            crate::prefs::new_space_id(),
            crate::i18n::tf(
                || format!("空间 {}", new_idx + 1),
                || format!("Space {}", new_idx + 1),
            ),
            "",
            crate::style::theme_preset(new_idx % presets_len),
        );
        self.spaces.push(space);
        self.save_spaces(cx);
        self.close_spaces_overview(window, cx);
        self.enter_space(new_idx, None, window, cx);
        self.open_tab(home_url(), window, cx);
    }

    pub(super) fn render_spaces_overview(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.spaces.len();
        let title = crate::i18n::tf(
            || format!("{count} 个空间"),
            || format!("{count} {}", if count == 1 { "Space" } else { "Spaces" }),
        );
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
                    .size(px(32.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgba(crate::style::pill_active_bg()))
                    .border_1()
                    .border_color(rgba(crate::style::ring_active()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_spaces_overview(window, cx);
                    }))
                    .child(render_overview_grid_icon()),
            );

        let persisted_count = self.spaces.iter().filter(|s| s.should_persist()).count();
        let mut items: Vec<AnyElement> = self
            .spaces
            .iter()
            .enumerate()
            .map(|(index, space)| {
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
            .child(
                div()
                    .w(px(grid_w))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(OVERVIEW_GAP))
                    .children(rows.into_iter().map(|row| {
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(OVERVIEW_GAP))
                            .children(row)
                    })),
            );

        div()
            .id("spaces-overview-root")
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
        let preview = self.space_previews.get(&space.id).cloned();

        let agent_glow = space.control.as_ref().map(|control| {
            if control.needs_attention() {
                super::agent::AGENT_WAIT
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

        let thumbnail = div()
            .id(ElementId::NamedInteger(
                "space-overview-card".into(),
                space.id,
            ))
            .group(group_name.clone())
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
                this.close_spaces_overview(window, cx);
                this.enter_space(index, None, window, cx);
            }));

        let thumbnail = if let Some(preview) = preview {
            thumbnail.child(
                gpui::img(ImageSource::Render(preview))
                    .size_full()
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
        }
        .when(can_delete, |card| {
            card.child(
                div()
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .invisible()
                    .group_hover(group_name, |style| style.visible())
                    .child(
                        div()
                            .id(ElementId::NamedInteger(
                                "space-overview-delete".into(),
                                space.id,
                            ))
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
                                this.confirm_delete_space(index, window, cx);
                            }))
                            .child(icon("x", rgba(colors().text_dim))),
                    ),
            )
        });

        let delivered_unread = space.delivered_unread;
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
                    .when(delivered_unread, |row| {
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
                    .text_color(rgba(colors().text_faint))
                    .child(profile_label.to_string()),
            );

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(card_w))
            .child(thumbnail)
            .child(caption)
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

/// Crisp 2x2 4-square grid icon built with GPUI divs for the top-right toggle.
fn render_overview_grid_icon() -> impl IntoElement {
    let dot = || div().size(px(5.)).rounded(px(1.5)).bg(rgba(colors().text));
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(div().flex().gap(px(2.)).child(dot()).child(dot()))
        .child(div().flex().gap(px(2.)).child(dot()).child(dot()))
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
}
