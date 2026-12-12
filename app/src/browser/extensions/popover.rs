//! Toolbar Extensions popover: lists pinned and unpinned extensions with quick
//! activation, pin/unpin toggles, and a Manage Extensions footer link.
//!
//! Uses a transparent `WindowKind::PopUp` laid over the browser window so
//! windowed CEF `NSView`s cannot occlude it.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    div, img, prelude::*, px, rgba, AnyElement, App, Context, ElementId, EventEmitter, FocusHandle,
    FontWeight, KeyDownEvent, MouseButton, RenderImage, Role, SharedString, Subscription, Window,
};

use super::{Hub, MAX_PINNED};
use crate::{
    browser::{
        close_overlay, toolbar_popup_top, BrowserWindow, SIDEBAR_PAD_X, TOOLBAR_BUTTON_GAP,
        TOOLBAR_BUTTON_SIZE, TOOLBAR_RIGHT_INSET,
    },
    extensions,
    style::*,
};

const POPOVER_WIDTH: f32 = 320.;
const LIST_MAX_HEIGHT: f32 = 340.;
const TOGGLE_DEBOUNCE: Duration = Duration::from_millis(220);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExtensionMenuItem {
    pub(super) id: String,
    pub(super) key: String,
    pub(super) name: String,
    pub(super) icon_path: Option<PathBuf>,
    pub(super) dynamic_icon: Option<Arc<RenderImage>>,
    pub(super) pinned: bool,
}

/// Partitions extension items into `(pinned, unpinned)` while preserving their
/// original relative order within each group.
pub(super) fn partition_extension_menu_items(
    items: &[ExtensionMenuItem],
) -> (Vec<&ExtensionMenuItem>, Vec<&ExtensionMenuItem>) {
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    for item in items {
        if item.pinned {
            pinned.push(item);
        } else {
            unpinned.push(item);
        }
    }
    (pinned, unpinned)
}

pub(super) enum ExtensionsPopoverEvent {
    Dismissed { deactivated: bool },
    Activate { id: String },
    TogglePin { key: String },
    Manage,
}

pub(in crate::browser) struct ExtensionsPopover {
    items: Vec<ExtensionMenuItem>,
    focus: FocusHandle,
    done: bool,
    _activation: Option<Subscription>,
}

impl EventEmitter<ExtensionsPopoverEvent> for ExtensionsPopover {}

impl ExtensionsPopover {
    fn new(items: Vec<ExtensionMenuItem>, cx: &mut Context<Self>) -> Self {
        Self {
            items,
            focus: cx.focus_handle(),
            done: false,
            _activation: None,
        }
    }

    fn set_items(&mut self, items: Vec<ExtensionMenuItem>, cx: &mut Context<Self>) {
        self.items = items;
        cx.notify();
    }

    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._activation = Some(super::attach_popup(&self.focus, window, cx, |this, cx| {
            this.finish(true, cx);
        }));
    }

    fn finish(&mut self, deactivated: bool, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.done, true) {
            cx.emit(ExtensionsPopoverEvent::Dismissed { deactivated });
        }
    }

    fn activate(&mut self, id: String, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.done, true) {
            cx.emit(ExtensionsPopoverEvent::Activate { id });
        }
    }

    fn toggle_pin(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.done {
            cx.emit(ExtensionsPopoverEvent::TogglePin { key });
        }
    }

    fn manage(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.done, true) {
            cx.emit(ExtensionsPopoverEvent::Manage);
        }
    }

    fn render_section_header(label: &'static str) -> impl IntoElement {
        div()
            .px_2()
            .pt(px(6.))
            .pb(px(2.))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgba(colors().text_faint))
            .child(label)
    }

    fn render_row(
        &self,
        index: usize,
        item: &ExtensionMenuItem,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let symbol: AnyElement = match &item.dynamic_icon {
            Some(image) => img(image.clone()).size(px(16.)).into_any_element(),
            None => match &item.icon_path {
                Some(path) => img(path.clone()).size(px(16.)).into_any_element(),
                None => icon("puzzle", rgba(colors().text_dim)).into_any_element(),
            },
        };
        let id = item.id.clone();
        let key = item.key.clone();
        let pinned = item.pinned;
        let pin_label = if pinned {
            crate::i18n::tf(
                || format!("取消固定 {}", item.name),
                || format!("Unpin {}", item.name),
            )
        } else {
            crate::i18n::tf(
                || format!("固定 {}", item.name),
                || format!("Pin {}", item.name),
            )
        };

        div()
            .id(ElementId::NamedInteger(
                "ext-popover-row".into(),
                index as u64,
            ))
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(36.))
            .flex_shrink_0()
            .px(px(8.))
            .rounded(px(8.))
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .child(
                div()
                    .id(ElementId::NamedInteger(
                        "ext-popover-activate".into(),
                        index as u64,
                    ))
                    .role(Role::Button)
                    .aria_label(SharedString::from(item.name.clone()))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.activate(id.clone(), cx);
                    }))
                    .child(
                        div()
                            .size(px(18.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(symbol),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(rgba(colors().text))
                            .child(SharedString::from(item.name.clone())),
                    ),
            )
            .child(
                div()
                    .id(ElementId::NamedInteger(
                        "ext-popover-pin".into(),
                        index as u64,
                    ))
                    .role(Role::Button)
                    .aria_label(SharedString::from(pin_label))
                    .size(px(28.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .bg(rgba(if pinned {
                        pill_active_bg()
                    } else {
                        0x0000_0000
                    }))
                    .hover(|s| s.bg(rgba(colors().glass_active)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_pin(key.clone(), cx);
                    }))
                    .child(icon(
                        "pin",
                        rgba(if pinned {
                            colors().accent
                        } else {
                            colors().text_faint
                        }),
                    )),
            )
    }
}

impl Render for ExtensionsPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let top = toolbar_popup_top(
            crate::settings::current().tab_bar_layout == crate::settings::TabBarLayout::Top,
        );
        let (pinned, unpinned) = partition_extension_menu_items(&self.items);
        let pinned_count = pinned.len();
        let show_headers = !pinned.is_empty() && !unpinned.is_empty();

        let mut list = div()
            .id("extensions-popover-list")
            .min_h_0()
            .max_h(px(LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.));

        if self.items.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py(px(16.))
                    .text_xs()
                    .text_color(rgba(colors().text_dim))
                    .child(crate::i18n::t("未安装扩展程序", "No extensions installed")),
            );
        } else {
            let mut row_index = 0usize;
            if !pinned.is_empty() {
                if show_headers {
                    list = list.child(Self::render_section_header(crate::i18n::t(
                        "已固定",
                        "Pinned",
                    )));
                }
                for item in pinned {
                    list = list.child(self.render_row(row_index, item, cx));
                    row_index += 1;
                }
            }
            if !unpinned.is_empty() {
                if show_headers {
                    list = list.child(Self::render_section_header(crate::i18n::t("更多", "More")));
                }
                for item in unpinned {
                    list = list.child(self.render_row(row_index, item, cx));
                    row_index += 1;
                }
            }
        }

        let panel = menu_surface()
            .p_0()
            .absolute()
            .top(px(top))
            .right(px(
                TOOLBAR_RIGHT_INSET + 2. * (TOOLBAR_BUTTON_SIZE + TOOLBAR_BUTTON_GAP)
            ))
            .max_h(window.viewport_size().height - px(top + 16.))
            .w(px(POPOVER_WIDTH))
            .rounded(px(16.))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_shrink_0()
                    .px_3()
                    .py(px(10.))
                    .border_b_1()
                    .border_color(rgba(colors().stroke))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(crate::i18n::t("扩展程序", "Extensions")),
                    )
                    .when(!self.items.is_empty(), |row| {
                        row.child(div().text_xs().text_color(rgba(colors().text_dim)).child(
                            SharedString::from(crate::i18n::tf(
                                || format!("已固定 {pinned_count}/{MAX_PINNED}"),
                                || format!("{pinned_count}/{MAX_PINNED} pinned"),
                            )),
                        ))
                    }),
            )
            .child(list)
            .child(div().h(px(1.)).flex_shrink_0().bg(rgba(colors().stroke)))
            .child(
                div().flex_shrink_0().p(px(6.)).child(
                    div()
                        .id("extensions-popover-manage")
                        .role(Role::Button)
                        .aria_label(crate::i18n::t("管理扩展程序", "Manage Extensions"))
                        .h(px(36.))
                        .px(px(8.))
                        .rounded(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_sm()
                        .text_color(rgba(colors().text))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(colors().glass_hover)))
                        .on_click(cx.listener(|this, _, _, cx| this.manage(cx)))
                        .child(icon("puzzle", rgba(colors().text_dim)))
                        .child(crate::i18n::t("管理扩展程序", "Manage Extensions")),
                ),
            );

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.finish(false, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish(false, cx)),
            )
            .child(panel)
    }
}

impl BrowserWindow {
    pub(in crate::browser) fn is_extensions_popover_open(&self) -> bool {
        self.page_ui.extensions_popover.is_some()
    }

    fn extension_menu_items(&self, cx: &App) -> Vec<ExtensionMenuItem> {
        let Some(hub_entity) = self.space_hub(cx) else {
            return Vec::new();
        };
        let hub = hub_entity.read(cx);
        let tab = self.tab_for_badges(hub, cx);
        hub.extensions
            .iter()
            .map(|extension| ExtensionMenuItem {
                id: extension.id.clone(),
                key: extensions::folder_key(&extension.info.dir),
                name: extension.info.name.clone(),
                icon_path: extension.info.icon.clone(),
                dynamic_icon: hub.dynamic_icon(&extension.id, tab),
                pinned: hub.is_pinned(&extension.info),
            })
            .collect()
    }

    pub(in crate::browser) fn toggle_extensions_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_extensions_popover_open() {
            self.close_extensions_popover(cx);
            window.activate_window();
            self.focus_page(window, cx);
            cx.notify();
            return;
        }
        if self
            .page_ui
            .extensions_popover_closed_at
            .take()
            .is_some_and(|at| at.elapsed() < TOGGLE_DEBOUNCE)
        {
            return;
        }
        self.open_extensions_popover(window, cx);
    }

    pub(in crate::browser) fn open_extensions_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_hub(cx);
        self.close_site_info(cx);
        self.close_extensions_popover(cx);

        let items = self.extension_menu_items(cx);
        let popover = cx.new(|cx| ExtensionsPopover::new(items, cx));
        let options = super::popup_window_options(window, true, cx);
        let over = crate::window_chrome::screen_frame(window);
        let opened = cx.open_window(options, {
            let popover = popover.clone();
            move |window, cx| {
                crate::window_chrome::lay_over(window, over, cx);
                popover.update(cx, |popover, cx| popover.attach(window, cx));
                popover
            }
        });
        match opened {
            Ok(handle) => {
                let popover_entity = popover.clone();
                let sub = cx.subscribe_in(&popover, window, move |this, _, event, window, cx| {
                    match event {
                        ExtensionsPopoverEvent::Dismissed { deactivated } => {
                            this.close_extensions_popover(cx);
                            if *deactivated {
                                this.page_ui.extensions_popover_closed_at = Some(Instant::now());
                            } else {
                                window.activate_window();
                                this.focus_page(window, cx);
                            }
                            cx.notify();
                        }
                        ExtensionsPopoverEvent::Activate { id } => {
                            this.close_extensions_popover(cx);
                            window.activate_window();
                            this.focus_page(window, cx);
                            let id = id.clone();
                            let bounds = window.bounds();
                            let anchor = super::PopupAnchor::for_window(
                                window,
                                cx,
                                bounds.origin.x + bounds.size.width - px(SIDEBAR_PAD_X),
                                bounds.origin.y
                                    + px(crate::browser::top_tabs::toolbar_anchor_base_y() + 4.),
                                true,
                            );
                            if let Some(hub_entity) = this.space_hub(cx) {
                                cx.defer(move |cx| {
                                    hub_entity.update(cx, |hub: &mut Hub, cx| {
                                        hub.press(&id, anchor, cx);
                                    });
                                });
                            }
                            cx.notify();
                        }
                        ExtensionsPopoverEvent::TogglePin { key } => {
                            let key = key.clone();
                            if let Some(hub_entity) = this.space_hub(cx) {
                                hub_entity.update(cx, |hub: &mut Hub, cx| {
                                    hub.toggle_pin(&key, cx);
                                });
                            }
                            let fresh = this.extension_menu_items(cx);
                            popover_entity.update(cx, |p, cx| p.set_items(fresh, cx));
                            cx.notify();
                        }
                        ExtensionsPopoverEvent::Manage => {
                            this.close_extensions_popover(cx);
                            window.activate_window();
                            this.focus_page(window, cx);
                            this.manage_extensions(cx);
                            cx.notify();
                        }
                    }
                });
                self.page_ui.extensions_popover = Some((handle, sub));
                cx.notify();
            }
            Err(error) => log::error!("could not open extensions popover: {error}"),
        }
    }

    pub(in crate::browser) fn close_extensions_popover(&mut self, cx: &mut App) {
        if let Some((handle, _)) = self.page_ui.extensions_popover.take() {
            close_overlay(handle.into(), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, pinned: bool) -> ExtensionMenuItem {
        ExtensionMenuItem {
            id: id.into(),
            key: format!("key-{id}"),
            name: format!("Ext {id}"),
            icon_path: None,
            dynamic_icon: None,
            pinned,
        }
    }

    #[test]
    fn partition_splits_pinned_and_unpinned_preserving_order() {
        let items = vec![
            item("a", false),
            item("b", true),
            item("c", false),
            item("d", true),
            item("e", true),
        ];
        let (pinned, unpinned) = partition_extension_menu_items(&items);
        let pinned_ids: Vec<&str> = pinned.iter().map(|i| i.id.as_str()).collect();
        let unpinned_ids: Vec<&str> = unpinned.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(pinned_ids, ["b", "d", "e"]);
        assert_eq!(unpinned_ids, ["a", "c"]);
    }

    #[test]
    fn partition_handles_empty_and_single_group_lists() {
        let (pinned, unpinned) = partition_extension_menu_items(&[]);
        assert!(pinned.is_empty());
        assert!(unpinned.is_empty());

        let only_pinned = vec![item("1", true), item("2", true)];
        let (pinned, unpinned) = partition_extension_menu_items(&only_pinned);
        assert_eq!(pinned.len(), 2);
        assert!(unpinned.is_empty());
    }
}
