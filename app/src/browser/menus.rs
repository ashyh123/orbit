//! Tab and folder context menus, plus inline rename editing state.

use super::*;

pub(super) struct MenuAndEditState {
    /// The tab whose right-click menu is open, and where it was clicked.
    pub(super) tab_menu: Option<(u64, gpui::Point<Pixels>)>,
    pub(super) tab_menu_focus: FocusHandle,
    pub(super) tab_menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The folder whose right-click menu is open, and where it was clicked.
    pub(super) folder_menu: Option<(u64, gpui::Point<Pixels>)>,
    /// The folder being renamed, and its name so far.
    pub(super) folder_edit: Option<(u64, Entity<TextInput>)>,
    pub(super) folder_edit_focus: FocusHandle,
    /// The tab being renamed, and its name so far.
    pub(super) tab_edit: Option<(u64, Entity<TextInput>)>,
    pub(super) tab_edit_focus: FocusHandle,
}

/// A row in a right-click menu. `danger` turns it red under the pointer; gpui
/// allows one hover style per element, so it is part of the one set here.
pub(super) fn menu_item(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    danger: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::MenuItem)
        .aria_label(label)
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(30.))
        .pl_2()
        .pr_3()
        .rounded(px(8.))
        .text_sm()
        .cursor_pointer()
        .hover(move |style| {
            let style = style.bg(rgba(colors().glass_hover));
            if danger {
                style.text_color(rgba(colors().danger))
            } else {
                style
            }
        })
        .child(icon(icon_name, rgba(colors().text_dim)))
        .child(div().min_w_0().truncate().child(label))
}

fn pinned_remove_label(favorite: bool, pinned: bool) -> (&'static str, bool) {
    if favorite {
        (t("移除收藏", "Remove Favorite"), true)
    } else if pinned {
        (t("取消固定并关闭标签页", "Remove Pin"), true)
    } else {
        (t("关闭标签页", "Close Tab"), false)
    }
}

fn pin_toggle_label(favorite: bool, pinned: bool) -> &'static str {
    if favorite {
        t("移至固定标签页", "Move to Pinned")
    } else if pinned {
        t("取消固定", "Unpin")
    } else {
        t("固定标签页", "Pin Tab")
    }
}

impl BrowserWindow {
    pub(super) fn dismiss_context_menus(&mut self) -> bool {
        let had_tab = self.menus.tab_menu.take().is_some();
        let had_folder = self.menus.folder_menu.take().is_some();
        had_tab || had_folder
    }

    pub(super) fn open_tab_menu(
        &mut self,
        id: u64,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.menus.folder_menu = None;
        self.menus.tab_menu = Some((id, event.position));
        window.focus(&self.menus.tab_menu_focus, cx);
        cx.notify();
    }

    pub(super) fn tab_menu_is_on(&self, id: u64) -> bool {
        self.menus.tab_menu.is_some_and(|(menu, _)| menu == id)
    }

    /// What a right-click on a tab offers. It floats where the tab was
    /// clicked, kept inside the sidebar: a windowed page would cover it.
    pub(super) fn render_tab_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let (id, position) = self.menus.tab_menu?;
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        let top_tabs = self.is_top_tabs();
        let left = if top_tabs {
            let max_left = (f32::from(window.viewport_size().width) - TAB_MENU_WIDTH - 6.).max(6.);
            position.x.min(px(max_left)).max(px(6.))
        } else {
            position
                .x
                .min(px(self.sidebar.visible_sidebar_width - TAB_MENU_WIDTH - 6.))
                .max(px(6.))
        };
        let favorite = self.favorite_index(id).is_some();
        let (loaded, pinned) = (tab.webview.is_some(), tab.pinned);
        let split = self.links.splits.partner(id).is_some();
        let can_split = !favorite && !split && self.active.is_some_and(|active| active != id);
        let in_folder = tab.folder.is_some();
        let action = |run: fn(&mut Self, u64, &mut Window, &mut Context<Self>)| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.menus.tab_menu = None;
                run(this, id, window, cx);
                if this.menus.tab_menu_focus.is_focused(window) {
                    this.focus_page(window, cx);
                }
                cx.notify();
            })
        };
        let move_targets: Vec<(usize, String, u32)> = if !self.is_private() && self.spaces.len() > 1
        {
            self.spaces
                .iter()
                .enumerate()
                .filter(|(idx, _)| *idx != self.current)
                .map(|(idx, space)| (idx, space.name.clone(), space.theme.accent()))
                .collect()
        } else {
            Vec::new()
        };
        let (remove_label, remove_danger) = pinned_remove_label(favorite, pinned);
        let menu = menu_surface()
            .id("tab-menu")
            .role(Role::Menu)
            .track_focus(&self.menus.tab_menu_focus)
            .occlude()
            .w(px(TAB_MENU_WIDTH))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.dismiss_context_menus();
                    this.focus_page(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.menus.tab_menu = None;
                if this.menus.tab_menu_focus.is_focused(window) {
                    this.focus_page(window, cx);
                }
                cx.notify();
            }))
            .when(pinned && loaded, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-unload",
                        "minus",
                        t("休眠标签页", "Unload Tab"),
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.close_tab(id, window, cx)
                    })),
                )
            })
            // A favorite is only an icon, so it has no name to show.
            .when(!favorite, |menu| {
                menu.child(
                    menu_item("tab-menu-rename", "pencil", t("重命名", "Rename"), false).on_click(
                        action(|this, id, window, cx| this.start_tab_rename(id, window, cx)),
                    ),
                )
                .child(
                    menu_item(
                        "tab-menu-favorite",
                        "star",
                        t("添加到收藏夹", "Add to Favorites"),
                        false,
                    )
                    .on_click(action(|this, id, _, cx| this.add_to_favorites(id, cx))),
                )
            })
            .child(
                menu_item(
                    "tab-menu-duplicate",
                    "copy",
                    t("复制标签页", "Duplicate Tab"),
                    false,
                )
                .on_click(action(|this, id, window, cx| {
                    this.duplicate_tab(id, window, cx)
                })),
            )
            .when(can_split, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-split",
                        "layout-columns",
                        t("在分屏视图中打开", "Open in Split View"),
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.split_with(id, window, cx)
                    })),
                )
            })
            .when(split, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-separate",
                        "layout-columns",
                        t("拆分分屏视图", "Separate Split View"),
                        false,
                    )
                    .on_click(action(|this, id, _, cx| this.separate_split(id, cx))),
                )
            })
            .when(pinned && !favorite, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-folder",
                        "folder",
                        t("新建文件夹", "New folder"),
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.new_folder_around(id, window, cx)
                    })),
                )
            })
            .when(in_folder, |menu| {
                menu.child(
                    menu_item(
                        "tab-menu-unfile",
                        "folder",
                        t("移出文件夹", "Move out of folder"),
                        false,
                    )
                    .on_click(action(|this, id, _, cx| this.move_out_of_folder(id, cx))),
                )
            })
            .child(
                menu_item(
                    "tab-menu-pin",
                    "pin",
                    pin_toggle_label(favorite, pinned),
                    false,
                )
                .on_click(action(|this, id, _, cx| this.toggle_pin(id, cx))),
            )
            .when(!self.is_private(), |menu| {
                let agent_pinned = crate::agent::pinned_context::is_pinned(id, cx);
                menu.child(
                    menu_item(
                        "tab-menu-agent-pin",
                        "map-pin",
                        if agent_pinned {
                            t("取消为 Agent 固定", "Unpin from Agents")
                        } else {
                            t("为 Agent 固定", "Pin for Agents")
                        },
                        false,
                    )
                    .on_click(action(|this, id, window, cx| {
                        this.toggle_pin_context_for_tab(id, window, cx)
                    })),
                )
            })
            .when(!move_targets.is_empty(), |menu| {
                menu.child(menu_separator())
                    .child(
                        div()
                            .px(px(10.))
                            .py(px(4.))
                            .text_xs()
                            .text_color(rgba(colors().text_faint))
                            .child(t("移至空间", "Move to Space")),
                    )
                    .children(move_targets.into_iter().map(|(target_idx, name, accent)| {
                        div()
                            .id(ElementId::NamedInteger(
                                "tab-menu-move-space".into(),
                                target_idx as u64,
                            ))
                            .role(Role::MenuItem)
                            .aria_label(SharedString::from(tf(
                                || format!("移至 {name}"),
                                || format!("Move to {name}"),
                            )))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .h(px(30.))
                            .pl_2()
                            .pr_3()
                            .rounded(px(8.))
                            .text_sm()
                            .text_color(rgba(colors().text))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(colors().glass_hover)))
                            .active(|style| style.bg(rgba(colors().glass_active)))
                            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                                this.menus.tab_menu = None;
                                this.move_tab_to_space(id, target_idx, window, cx);
                                if this.menus.tab_menu_focus.is_focused(window) {
                                    this.focus_page(window, cx);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(16.))
                                    .child(div().size(px(7.)).rounded_full().bg(rgb(accent))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(SharedString::from(name)),
                            )
                    }))
            })
            .child(menu_separator())
            .child(
                menu_item(
                    "tab-menu-remove",
                    if remove_danger { "trash" } else { "x" },
                    remove_label,
                    remove_danger,
                )
                .on_click(action(|this, id, window, cx| {
                    this.remove_tab_asking(id, window, cx)
                })),
            );
        let menu = if top_tabs {
            let menu_bounds = self.menus.tab_menu_bounds.clone();
            menu.relative().child(
                canvas(
                    move |bounds, window, _| {
                        if menu_bounds.get() != Some(bounds) {
                            menu_bounds.set(Some(bounds));
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        } else {
            menu
        };
        Some(gpui::deferred(
            gpui::anchored()
                .position(point(left, position.y))
                .snap_to_window_with_margin(px(8.))
                .child(menu),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{with_language, UiLanguage};

    #[test]
    fn pinned_tab_pin_and_remove_labels_differ_in_zh_and_en() {
        for lang in [UiLanguage::ZhCn, UiLanguage::En] {
            with_language(lang, || {
                let pin = pin_toggle_label(false, true);
                let (remove, danger) = pinned_remove_label(false, true);
                assert!(danger);
                assert_ne!(pin, remove);
            });
        }
    }
}
