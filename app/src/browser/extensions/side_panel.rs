//! Extension side panels: scoped path/enabled state, Hub API, and BrowserWindow view.

use gpui::{
    div, prelude::*, px, rgba, AnyElement, App, Context, CursorStyle, Entity, MouseButton,
    MouseDownEvent, Role, SharedString, Subscription, Window,
};
use gpui_cef::{Webview, WebviewEvent, WebviewOptions};
use serde_json::{json, Value};

use super::windows::NOT_YET;
use super::Hub;
use crate::{
    browser::{BrowserWindow, PAGE_MARGIN, PAGE_MIN_WIDTH, PAGE_RADIUS},
    extensions::access,
    style::*,
};

pub(in crate::browser) const PANEL_DEFAULT_WIDTH: f32 = 360.;
pub(in crate::browser) const PANEL_MIN_WIDTH: f32 = 280.;
pub(in crate::browser) const PANEL_MAX_WIDTH: f32 = 720.;
pub(in crate::browser) const PANEL_DIVIDER_WIDTH: f32 = 8.;
const PANEL_HEADER_HEIGHT: f32 = 30.;
const PANEL_COLLAPSED_RAIL_WIDTH: f32 = 28.;

fn panel_should_hide(panel_key: PanelKey, visible_key: Option<PanelKey>, collapsed: bool) -> bool {
    collapsed || Some(panel_key) != visible_key
}

pub(in crate::browser) fn extension_panel_max_width(
    window_width: f32,
    docked_sidebar_width: f32,
) -> f32 {
    (window_width - docked_sidebar_width - PAGE_MIN_WIDTH - PANEL_DIVIDER_WIDTH - PAGE_MARGIN)
        .clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH)
}

pub(in crate::browser) fn extension_panel_drag_width(
    start_x: f32,
    start_width: f32,
    current_x: f32,
    max_width: f32,
) -> f32 {
    (start_width + (start_x - current_x)).clamp(PANEL_MIN_WIDTH, max_width)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PanelKey {
    pub(super) window_id: i64,
    pub(super) tab_id: Option<i64>,
}

pub(in crate::browser) struct SidePanel {
    pub(super) extension: String,
    pub(super) page: Entity<Webview>,
    hidden: std::cell::Cell<bool>,
    _events: Subscription,
}

/// Picks which open side panel, if any, should be visible in `window_id` for
/// `active_tab`: a tab-scoped panel on `active_tab` takes precedence over a
/// window-scoped panel, and a window-scoped panel is hidden when disabled for
/// `active_tab`.
fn resolve_visible_panel_key<'a>(
    window_id: i64,
    active_tab: Option<i64>,
    panels: impl IntoIterator<Item = (PanelKey, &'a str)>,
    mut is_enabled_for_tab: impl FnMut(&str, Option<i64>) -> bool,
) -> Option<PanelKey> {
    let mut window_panel: Option<(PanelKey, &'a str)> = None;
    for (key, extension) in panels {
        if key.window_id != window_id {
            continue;
        }
        if active_tab.is_some()
            && key.tab_id == active_tab
            && is_enabled_for_tab(extension, active_tab)
        {
            return Some(key);
        }
        if key.tab_id.is_none() {
            window_panel = Some((key, extension));
        }
    }
    window_panel
        .filter(|(_, extension)| is_enabled_for_tab(extension, active_tab))
        .map(|(key, _)| key)
}

/// Whether an open panel matches `sidePanel.close(options)`.
fn panel_matches_close(
    key: PanelKey,
    panel_extension: &str,
    extension: &str,
    options: &Value,
) -> bool {
    if panel_extension != extension {
        return false;
    }
    let tab_id = options["tabId"].as_i64();
    let window_id = options["windowId"].as_i64();
    tab_id.is_none_or(|id| key.tab_id == Some(id)) && window_id.is_none_or(|id| key.window_id == id)
}

/// Resolves the side panel path for `(extension, tab)` considering per-tab and
/// global `enabled` overrides, per-tab and global `path` overrides, and the
/// manifest default path.
fn resolve_panel_path(
    extension: &str,
    tab: Option<i64>,
    panel_paths: &super::ScopedMap<String>,
    panel_enabled: &super::ScopedMap<bool>,
    default_path: Option<&str>,
) -> Option<String> {
    let enabled = panel_enabled.get(extension, tab).copied().unwrap_or(true);
    if !enabled {
        return None;
    }
    panel_paths
        .get(extension, tab)
        .cloned()
        .or_else(|| default_path.map(str::to_string))
}

impl Hub {
    /// The panel page in force for an extension and tab, if any is.
    pub(super) fn panel_path(&self, extension: &str, tab: Option<i64>) -> Option<String> {
        let default_path = self
            .extension(extension)
            .and_then(|ext| ext.info.side_panel.as_deref());
        resolve_panel_path(
            extension,
            tab,
            &self.panel_paths,
            &self.panel_enabled,
            default_path,
        )
    }

    pub(super) fn visible_panel_key(
        &self,
        window_id: i64,
        active_tab: Option<i64>,
    ) -> Option<PanelKey> {
        resolve_visible_panel_key(
            window_id,
            active_tab,
            self.panels
                .iter()
                .map(|(key, panel)| (*key, panel.extension.as_str())),
            |extension, tab| self.panel_path(extension, tab).is_some(),
        )
    }

    pub(super) fn set_panel_options(
        &mut self,
        extension: &str,
        options: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = options["tabId"].as_i64();
        let path_changed = if let Some(path) = options["path"].as_str() {
            let page = access::own_page(extension, path)
                .ok_or_else(|| format!("Cannot use {path} as a side panel"))?;
            self.panel_paths.insert(extension, tab, page);
            true
        } else {
            false
        };
        if let Some(enabled) = options["enabled"].as_bool() {
            self.panel_enabled.insert(extension, tab, enabled);
            if !enabled {
                self.close_panels_where(cx, |panel_key, panel| {
                    panel.extension == extension
                        && match tab {
                            Some(id) => panel_key.tab_id == Some(id),
                            None => panel_key.tab_id.is_none(),
                        }
                });
            }
        }
        if path_changed {
            for (panel_key, panel) in &self.panels {
                if panel.extension != extension {
                    continue;
                }
                let applies = match tab {
                    Some(id) => panel_key.tab_id == Some(id),
                    None => true,
                };
                if !applies {
                    continue;
                }
                if let Some(resolved) = self.panel_path(extension, panel_key.tab_id) {
                    if let Some(page) = access::own_page(extension, &resolved) {
                        let url = format!("chrome-extension://{extension}/{page}");
                        let view = panel.page.read(cx);
                        if view.url() != url {
                            view.load_url(&url);
                        }
                    }
                }
            }
        }
        cx.notify();
        Ok(())
    }

    /// `sidePanel.open`: beside the page in the window asked for, or the
    /// focused one. A panel asked for from a window with none goes there too.
    pub(super) fn open_panel(
        &mut self,
        extension: &str,
        details: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = details["tabId"].as_i64();
        let path = self
            .panel_path(extension, tab)
            .ok_or("This extension has no side panel")?;
        let page = access::own_page(extension, &path)
            .ok_or_else(|| format!("Cannot use {path} as a side panel"))?;
        let of_tab = tab.and_then(|tab| {
            self.snapshot(cx)
                .tabs
                .iter()
                .find(|known| known["id"] == tab)
                .and_then(|known| known["windowId"].as_i64())
        });
        let wanted = details["windowId"].as_i64().or(of_tab);
        let (window_id, handle) = self
            .windows
            .iter()
            .find(|(id, _)| Some(*id) == wanted)
            .copied()
            .or_else(|| self.focused_window(cx))
            .ok_or("No window")?;
        // Whichever window it names: none beside a first run's welcome page.
        if handle.read(cx).is_ok_and(|this| this.is_onboarding()) {
            return Err(NOT_YET.into());
        }
        let url = format!("chrome-extension://{extension}/{page}");
        let key = PanelKey {
            window_id,
            tab_id: tab,
        };
        if let Some(panel) = self.panels.get(&key) {
            if panel.extension == extension && panel.page.read(cx).url() == url {
                handle
                    .update(cx, |this, _, cx| {
                        this.set_extension_panel_collapsed(false, cx);
                    })
                    .ok();
                cx.notify();
                return Ok(());
            }
        }
        self.close_panel(key, cx);
        let active_tab_in_window = self
            .snapshot(cx)
            .tabs
            .iter()
            .find(|t| t["active"] == true && t["windowId"] == window_id)
            .and_then(|t| t["id"].as_i64());
        let start_hidden = tab.is_some() && tab != active_tab_in_window;
        let page_options = self.page_options(url.clone());
        let view = handle
            .update(cx, |_, window, cx| {
                cx.new(|cx| {
                    Webview::new(
                        window,
                        cx,
                        WebviewOptions {
                            windowed: crate::dev::var("ORBIT_OSR").is_err(),
                            reserved_shortcuts: crate::actions::browser_shortcuts(),
                            corner_radius: PAGE_RADIUS,
                            hidden: start_hidden,
                            ..page_options
                        },
                    )
                })
            })
            .map_err(|error| error.to_string())?;
        let owner = extension.to_string();
        let events = cx.subscribe(&view, move |this, _, event: &WebviewEvent, cx| {
            this.on_extension_page_event(&owner, event, cx)
        });
        self.panels.insert(
            key,
            SidePanel {
                extension: extension.to_string(),
                page: view,
                hidden: std::cell::Cell::new(start_hidden),
                _events: events,
            },
        );
        handle
            .update(cx, |this, _, cx| {
                this.set_extension_panel_collapsed(false, cx);
            })
            .ok();
        let opened = match tab {
            Some(tab_id) => json!([{ "path": page, "windowId": window_id, "tabId": tab_id }]),
            None => json!([{ "path": page, "windowId": window_id }]),
        };
        self.send_event(extension, "sidePanel.onOpened", opened, cx);
        cx.notify();
        Ok(())
    }

    pub(super) fn close_panel(&mut self, key: PanelKey, cx: &mut Context<Self>) {
        if let Some(panel) = self.panels.remove(&key) {
            if !self.panels.keys().any(|k| k.window_id == key.window_id) {
                if let Some((_, handle)) = self
                    .windows
                    .iter()
                    .find(|(id, _)| *id == key.window_id)
                    .copied()
                {
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |this, _, cx| {
                                this.set_extension_panel_collapsed(false, cx);
                            })
                            .ok();
                    });
                }
            }
            let closed = match key.tab_id {
                Some(tab_id) => json!([{ "windowId": key.window_id, "tabId": tab_id }]),
                None => json!([{ "windowId": key.window_id }]),
            };
            self.send_event(&panel.extension, "sidePanel.onClosed", closed, cx);
            cx.notify();
        }
    }

    fn close_panels_where(
        &mut self,
        cx: &mut Context<Self>,
        mut pred: impl FnMut(PanelKey, &SidePanel) -> bool,
    ) {
        let keys: Vec<_> = self
            .panels
            .iter()
            .filter(|(key, panel)| pred(**key, panel))
            .map(|(key, _)| *key)
            .collect();
        for key in keys {
            self.close_panel(key, cx);
        }
    }

    pub(super) fn close_panels_of(&mut self, extension: &str, cx: &mut Context<Self>) {
        self.close_panels_where(cx, |_, panel| panel.extension == extension);
    }

    pub(super) fn close_panel_matching(
        &mut self,
        extension: &str,
        options: &Value,
        cx: &mut Context<Self>,
    ) {
        self.close_panels_where(cx, |key, panel| {
            panel_matches_close(key, &panel.extension, extension, options)
        });
    }

    /// The toolbar's way in: a press opens the panel, and closes it again.
    pub(super) fn toggle_panel_for_tab(
        &mut self,
        extension: &str,
        tab: Option<i64>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some((window_id, handle)) = self.focused_window(cx) {
            if let Some(key) = self.visible_panel_key(window_id, tab) {
                if self
                    .panels
                    .get(&key)
                    .is_some_and(|panel| panel.extension == extension)
                {
                    if handle
                        .read(cx)
                        .is_ok_and(|this| this.extension_panel_collapsed)
                    {
                        handle
                            .update(cx, |this, _, cx| {
                                this.set_extension_panel_collapsed(false, cx);
                            })
                            .ok();
                        return true;
                    }
                    self.close_panel(key, cx);
                    return true;
                }
            }
        }
        if self.panel_path(extension, tab).is_none() {
            return false;
        }
        let details = tab.map_or(Value::Null, |id| json!({ "tabId": id }));
        if let Err(error) = self.open_panel(extension, &details, cx) {
            log::warn!("could not open a side panel: {error}");
        }
        true
    }
}

fn panel_header_button(
    id: &'static str,
    label: &'static str,
    icon_name: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|style| style.bg(rgba(colors().glass_hover)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(icon(icon_name, rgba(colors().text_dim)))
}

impl BrowserWindow {
    /// The extension panel of this window, right of the page.
    pub(in crate::browser) fn render_extension_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if window.is_window_active() && !self.is_private() && !self.is_agent() {
            super::menus::set_active_menu_profile(&super::profile_key(self.extensions_profile()));
        }
        let handle = window.window_handle().downcast::<BrowserWindow>()?;
        let current_hub = self.space_hub(cx);
        for other_entity in super::all_hubs(cx) {
            if current_hub.as_ref() == Some(&other_entity) {
                continue;
            }
            let other = other_entity.read(cx);
            let Some(&(other_window_id, _)) =
                other.windows.iter().find(|(_, known)| *known == handle)
            else {
                continue;
            };
            for (key, panel) in &other.panels {
                if key.window_id == other_window_id && !panel.hidden.get() {
                    panel.hidden.set(true);
                    panel.page.read(cx).set_hidden(true);
                }
            }
        }
        let hub_entity = current_hub?;
        let hub = hub_entity.read(cx);
        let (window_id, _) = hub.windows.iter().find(|(_, known)| *known == handle)?;
        let window_id = *window_id;
        let active_tab = self.tab_for_badges(hub, cx);
        let visible_key = if self.is_onboarding() {
            None
        } else {
            hub.visible_panel_key(window_id, active_tab)
        };
        for (key, panel) in &hub.panels {
            if key.window_id == window_id {
                let want_hidden =
                    panel_should_hide(*key, visible_key, self.extension_panel_collapsed);
                if panel.hidden.get() != want_hidden {
                    panel.hidden.set(want_hidden);
                    panel.page.read(cx).set_hidden(want_hidden);
                }
            }
        }
        let key = visible_key?;
        let panel = hub.panels.get(&key)?;
        let name = hub
            .extension(&panel.extension)
            .map(|extension| extension.info.name.clone())
            .unwrap_or_default();
        if self.extension_panel_collapsed {
            return Some(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .w(px(PANEL_COLLAPSED_RAIL_WIDTH))
                    .h_full()
                    .py(px(PAGE_MARGIN))
                    .pr(px(PAGE_MARGIN))
                    .child(
                        div()
                            .id("extension-panel-expand")
                            .role(Role::Button)
                            .aria_label(SharedString::from(crate::i18n::tf(
                                || format!("展开 {name}"),
                                || format!("Expand {name}"),
                            )))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(22.))
                            .h(px(64.))
                            .rounded_full()
                            .bg(rgba(colors().glass))
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(rgba(colors().glass_hover))
                                    .border_color(rgba(ring_active()))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_extension_panel_collapsed(false, cx);
                            }))
                            .child(icon("chevron-left", rgba(colors().text_dim))),
                    )
                    .into_any_element(),
            );
        }
        let max_width = self.extension_panel_max_width(window);
        let effective_width = self.extension_panel_width.clamp(PANEL_MIN_WIDTH, max_width);
        let dragging = self.extension_panel_drag.is_some();
        let divider_line_width = if dragging { 2. } else { 1. };
        let close = {
            let hub = hub_entity.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                hub.update(cx, |hub, cx| hub.close_panel(key, cx));
            }
        };
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .h_full()
                .child(
                    div()
                        .id("extension-panel-resize")
                        .group("extension-panel-resize-handle")
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .w(px(PANEL_DIVIDER_WIDTH))
                        .h_full()
                        .py(px(PAGE_MARGIN))
                        .occlude()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                if event.click_count == 2 {
                                    this.extension_panel_drag = None;
                                    this.extension_panel_width = PANEL_DEFAULT_WIDTH;
                                    crate::prefs::set_extension_panel_width(PANEL_DEFAULT_WIDTH);
                                } else {
                                    let current = this.extension_panel_width.clamp(
                                        PANEL_MIN_WIDTH,
                                        this.extension_panel_max_width(window),
                                    );
                                    this.extension_panel_drag =
                                        Some((f32::from(event.position.x), current));
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .relative()
                                .flex()
                                .items_center()
                                .justify_center()
                                .h_full()
                                .w(px(divider_line_width))
                                .bg(rgba(if dragging {
                                    ring_active()
                                } else {
                                    colors().stroke
                                }))
                                .group_hover("extension-panel-resize-handle", |line| {
                                    line.w(px(2.)).bg(rgba(ring_active()))
                                })
                                .child(
                                    div()
                                        .w(px(4.))
                                        .h(px(36.))
                                        .rounded_full()
                                        .bg(rgba(if dragging {
                                            ring_active()
                                        } else {
                                            colors().stroke
                                        }))
                                        .group_hover("extension-panel-resize-handle", |pill| {
                                            pill.bg(rgba(ring_active()))
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .w(px(effective_width))
                        .h_full()
                        .py(px(PAGE_MARGIN))
                        .pr(px(PAGE_MARGIN))
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_between()
                                .h(px(PANEL_HEADER_HEIGHT))
                                .px_2()
                                .text_sm()
                                .text_color(rgba(colors().text_dim))
                                .child(div().min_w_0().truncate().child(SharedString::from(name)))
                                .child(
                                    div()
                                        .flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(2.))
                                        .child(panel_header_button(
                                            "extension-panel-collapse",
                                            crate::i18n::t("收起面板", "Collapse panel"),
                                            "chevron-right",
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.set_extension_panel_collapsed(true, cx);
                                            }),
                                        ))
                                        .child(panel_header_button(
                                            "extension-panel-close",
                                            crate::i18n::t("关闭面板", "Close panel"),
                                            "x",
                                            close,
                                        )),
                                ),
                        )
                        .child(
                            crate::actions::on_webview_edit_actions(
                                div().flex_1().min_h_0(),
                                panel.page.clone(),
                            )
                            .child(panel.page.clone()),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::ScopedMap;
    use super::*;

    #[test]
    fn resolve_panel_path_respects_per_tab_and_global_overrides() {
        let ext = "ext-id";
        let mut paths = ScopedMap::default();
        let mut enabled = ScopedMap::default();

        // Default manifest path works when nothing is disabled.
        assert_eq!(
            resolve_panel_path(ext, None, &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );

        // Global enabled: false disables tab: None and unspecified tabs.
        enabled.insert(ext, None, false);
        assert_eq!(
            resolve_panel_path(ext, None, &paths, &enabled, Some("sidepanel.html")),
            None
        );
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")),
            None
        );

        // Per-tab enabled: true overrides global enabled: false, while other tabs stay disabled.
        enabled.insert(ext, Some(1), true);
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );
        assert_eq!(
            resolve_panel_path(ext, Some(2), &paths, &enabled, Some("sidepanel.html")),
            None
        );

        // Per-tab enabled: false overrides global enabled: true.
        enabled.insert(ext, None, true);
        enabled.insert(ext, Some(2), false);
        assert_eq!(
            resolve_panel_path(ext, Some(2), &paths, &enabled, Some("sidepanel.html")),
            None
        );
        assert_eq!(
            resolve_panel_path(ext, Some(3), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("sidepanel.html")
        );

        // Per-tab path overrides global path and manifest default.
        paths.insert(ext, None, "global.html".to_string());
        paths.insert(ext, Some(1), "tab1.html".to_string());
        assert_eq!(
            resolve_panel_path(ext, Some(1), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("tab1.html")
        );
        assert_eq!(
            resolve_panel_path(ext, Some(3), &paths, &enabled, Some("sidepanel.html")).as_deref(),
            Some("global.html")
        );
    }

    #[test]
    fn resolve_visible_panel_key_scopes_panels_to_tabs_and_windows() {
        let tab_a = PanelKey {
            window_id: 1,
            tab_id: Some(10),
        };
        let window_1 = PanelKey {
            window_id: 1,
            tab_id: None,
        };
        let other_window = PanelKey {
            window_id: 2,
            tab_id: Some(20),
        };

        // Tab-scoped panel is shown ONLY on its own tab (hidden on Tab B).
        let panels = [(tab_a, "ext-a"), (other_window, "ext-b")];
        assert_eq!(
            resolve_visible_panel_key(1, Some(10), panels, |_, _| true),
            Some(tab_a)
        );
        assert_eq!(
            resolve_visible_panel_key(1, Some(11), panels, |_, _| true),
            None
        );

        // Falls back to window-scoped panel on tabs without a tab-scoped panel,
        // and prefers tab-scoped over window-scoped on the same tab.
        let both = [
            (window_1, "ext-win"),
            (tab_a, "ext-a"),
            (other_window, "ext-b"),
        ];
        assert_eq!(
            resolve_visible_panel_key(1, Some(10), both, |_, _| true),
            Some(tab_a)
        );
        assert_eq!(
            resolve_visible_panel_key(1, Some(11), both, |_, _| true),
            Some(window_1)
        );

        // Respects disabled tab override on window-scoped panel.
        assert_eq!(
            resolve_visible_panel_key(1, Some(11), both, |ext, tab| {
                !(ext == "ext-win" && tab == Some(11))
            }),
            None
        );

        // Respects global/tab disabled override on tab-scoped panel as well.
        assert_eq!(
            resolve_visible_panel_key(1, Some(10), panels, |ext, _| ext != "ext-a"),
            None
        );

        // Ignores panels from other windows.
        assert_eq!(
            resolve_visible_panel_key(1, Some(20), panels, |_, _| true),
            None
        );
        assert_eq!(
            resolve_visible_panel_key(2, Some(20), panels, |_, _| true),
            Some(other_window)
        );
    }

    #[test]
    fn panel_matches_close_respects_tab_window_and_unspecified_options() {
        let tab_panel = PanelKey {
            window_id: 1,
            tab_id: Some(10),
        };
        let win_panel = PanelKey {
            window_id: 1,
            tab_id: None,
        };
        let other_win_panel = PanelKey {
            window_id: 2,
            tab_id: Some(20),
        };

        // Different extension never matches.
        assert!(!panel_matches_close(
            tab_panel,
            "other-ext",
            "ext-a",
            &json!({})
        ));

        // Unspecified options close all panels of the extension.
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &json!({})));
        assert!(panel_matches_close(win_panel, "ext-a", "ext-a", &json!({})));
        assert!(panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &Value::Null
        ));

        // tabId filters to that exact tab.
        let by_tab = json!({ "tabId": 10 });
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &by_tab));
        assert!(!panel_matches_close(win_panel, "ext-a", "ext-a", &by_tab));
        assert!(!panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &by_tab
        ));

        // windowId filters to that window.
        let by_window = json!({ "windowId": 1 });
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &by_window));
        assert!(panel_matches_close(win_panel, "ext-a", "ext-a", &by_window));
        assert!(!panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &by_window
        ));

        // Both tabId and windowId must match together.
        let by_both = json!({ "windowId": 1, "tabId": 10 });
        assert!(panel_matches_close(tab_panel, "ext-a", "ext-a", &by_both));
        assert!(!panel_matches_close(win_panel, "ext-a", "ext-a", &by_both));
        assert!(!panel_matches_close(
            other_win_panel,
            "ext-a",
            "ext-a",
            &json!({ "windowId": 1, "tabId": 20 })
        ));
    }

    #[test]
    fn extension_panel_width_bounds_and_drag_math() {
        // Normal 1440px window without docked sidebar allows up to PANEL_MAX_WIDTH.
        assert_eq!(extension_panel_max_width(1440., 0.), PANEL_MAX_WIDTH);
        // With a 260px docked sidebar on a 1200px window: 1200 - 260 - 400 - 8 - 10 = 522.
        assert_eq!(extension_panel_max_width(1200., 260.), 522.);
        // Very narrow window clamps cleanly to PANEL_MIN_WIDTH.
        assert_eq!(extension_panel_max_width(700., 260.), PANEL_MIN_WIDTH);

        // Dragging left (smaller x) widens; dragging right (larger x) narrows.
        assert_eq!(extension_panel_drag_width(800., 360., 700., 600.), 460.);
        assert_eq!(extension_panel_drag_width(800., 360., 850., 600.), 310.);
        // Clamps to [PANEL_MIN_WIDTH, max_width].
        assert_eq!(
            extension_panel_drag_width(800., 360., 1200., 600.),
            PANEL_MIN_WIDTH
        );
        assert_eq!(extension_panel_drag_width(800., 360., 200., 522.), 522.);
    }

    #[test]
    fn panel_should_hide_respects_collapsed_and_visibility() {
        let active = PanelKey {
            window_id: 1,
            tab_id: Some(10),
        };
        let inactive = PanelKey {
            window_id: 1,
            tab_id: Some(20),
        };

        assert!(!panel_should_hide(active, Some(active), false));
        assert!(panel_should_hide(active, Some(active), true));
        assert!(panel_should_hide(inactive, Some(active), false));
        assert!(panel_should_hide(inactive, Some(active), true));
        assert!(panel_should_hide(active, None, false));
        assert!(panel_should_hide(active, None, true));
    }
}
