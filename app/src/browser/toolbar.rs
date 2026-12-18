//! Top toolbar, address pill, chrome visibility, traffic lights, reload
//! animation, reusable icon buttons, and toast rendering.

use super::*;

/// pressed, and how far it turns: this much of a whole turn, to the right.
pub(super) const RELOAD_NUDGE: Duration = Duration::from_millis(480);
pub(super) const RELOAD_NUDGE_TURN: f32 = 0.2;

/// How far through its nudge Reload's arrow is turned, from not at all to
/// all the way and back: out quickly, over the first third, and back gently.
pub(super) fn nudge(along: f32) -> f32 {
    const OUT: f32 = 0.32;
    if along < OUT {
        1. - (1. - along / OUT).powi(3)
    } else {
        let back = (along - OUT) / (1. - OUT);
        1. - back * back * (3. - 2. * back)
    }
}

pub(super) const MAIN_ISLAND_INSET: f32 = 6.;
/// Corner radius of the inset main browser island.
pub(super) const MAIN_ISLAND_RADIUS: f32 = 14.;
/// Horizontal padding inside the top toolbar of the main island so controls
/// stay clear of the `MAIN_ISLAND_RADIUS` corner arcs.
pub(super) const MAIN_ISLAND_TOOLBAR_PAD_X: f32 = 12.;
pub(super) const TOOLBAR_BUTTON_SIZE: f32 = 32.;
pub(super) const TOOLBAR_BUTTON_GAP: f32 = 2.;
pub(super) const TOOLBAR_RIGHT_INSET: f32 = MAIN_ISLAND_INSET + 1. + MAIN_ISLAND_TOOLBAR_PAD_X;

/// Popovers start four pixels below the toolbar, inside the main island.
pub(super) fn toolbar_popup_top(top_tabs: bool) -> f32 {
    let inset = if top_tabs {
        top_tabs::top_tabs_extra_y(true)
    } else {
        MAIN_ISLAND_INSET
    };
    inset + 1. + TITLEBAR_HEIGHT + 4.
}

/// Corner radius of split panes inside the inset main island (`MAIN_ISLAND_RADIUS - PAGE_GAP`).
pub(in crate::browser) const SPLIT_PANE_RADIUS: f32 = 8.;
/// How far inside the sidebar's right padding the resize hit zone extends.
pub(super) const SIDEBAR_RESIZE_INSIDE: f32 = 7.;
/// Space between split panes.
pub(super) const PAGE_GAP: f32 = 6.;

/// Left offset of the right-hand main area (either the inset island or the
/// flush edge in agent/onboarding/fullscreen modes).
pub(super) fn main_island_left(sidebar_width: f32, docked: f32, inset_island: bool) -> f32 {
    let collapsed_left = if inset_island { MAIN_ISLAND_INSET } else { 0. };
    collapsed_left + ((sidebar_width + SIDEBAR_DIVIDER_GAP) - collapsed_left) * docked
}

/// Titlebar `(pad_top, height, pad_left)` for the sidebar header in each layout.
pub(super) fn sidebar_titlebar_geometry(layout: SidebarLayout) -> (f32, f32, f32) {
    match layout {
        SidebarLayout::Fullscreen => (0., TITLEBAR_HEIGHT, 0.),
        SidebarLayout::Window => (
            0.,
            TITLEBAR_HEIGHT,
            sidebar_toggle_left(false) - SIDEBAR_PAD_X,
        ),
        SidebarLayout::Peeking => (
            MAIN_ISLAND_INSET + 1.,
            TITLEBAR_HEIGHT + MAIN_ISLAND_INSET + 1.,
            sidebar_toggle_left(false) - SIDEBAR_PAD_X + MAIN_ISLAND_INSET + 1.,
        ),
    }
}

/// Window coordinates `(left_x, center_y)` of the sidebar toggle button inside
/// the sidebar titlebar.
#[cfg(test)]
pub(super) fn sidebar_titlebar_toggle_pos(layout: SidebarLayout) -> (f32, f32) {
    let (pad_top, height, pad_left) = sidebar_titlebar_geometry(layout);
    (SIDEBAR_PAD_X + pad_left, pad_top + (height - pad_top) / 2.)
}

/// Window coordinates `(left_x, center_y)` of the collapsed sidebar toggle
/// button inside the top toolbar.
#[cfg(test)]
pub(super) fn collapsed_toolbar_toggle_pos(inset_island: bool, fullscreen: bool) -> (f32, f32) {
    let island_offset = if inset_island {
        MAIN_ISLAND_INSET + 1.
    } else {
        0.
    };
    let left_pad = if fullscreen {
        MAIN_ISLAND_TOOLBAR_PAD_X
    } else {
        TRAFFIC_LIGHTS_WIDTH
    };
    (
        island_offset + left_pad,
        island_offset + TITLEBAR_HEIGHT / 2.,
    )
}

/// Desired macOS traffic light origin for the current sidebar/island state.
pub(super) fn effective_traffic_lights_origin(
    inset_island: bool,
    show_sidebar: bool,
    fullscreen: bool,
) -> (f32, f32) {
    if inset_island && !show_sidebar && !fullscreen {
        (
            TRAFFIC_LIGHTS_ORIGIN.0 + MAIN_ISLAND_INSET,
            TRAFFIC_LIGHTS_ORIGIN.1 + MAIN_ISLAND_INSET,
        )
    } else {
        TRAFFIC_LIGHTS_ORIGIN
    }
}

/// Desired macOS traffic light origin including `TabBarLayout::Top`.
pub(super) fn effective_traffic_lights_origin_for_layout(
    inset_island: bool,
    top_tabs: bool,
    show_sidebar: bool,
    fullscreen: bool,
) -> (f32, f32) {
    if inset_island && top_tabs && !fullscreen {
        top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
    } else {
        effective_traffic_lights_origin(inset_island, show_sidebar, fullscreen)
    }
}

/// Returns `(corner_radius, bottom_corners_only)` for the active webview.
pub(super) fn webview_corner_spec(
    inset_island: bool,
    is_agent: bool,
    is_split: bool,
) -> (f32, bool) {
    if is_agent {
        (PAGE_RADIUS, false)
    } else if inset_island && is_split {
        (SPLIT_PANE_RADIUS, false)
    } else if inset_island {
        (MAIN_ISLAND_RADIUS - 1., true)
    } else {
        (0., false)
    }
}

/// Horizontal hit span `(left, width)` for the sidebar resize handle.
///
/// Docked, the handle straddles `sidebar_width` (`[W - SIDEBAR_RESIZE_INSIDE,
/// W + SIDEBAR_DIVIDER_GAP]`) inside GPUI-owned space. Floating, `page_left`
/// Unified visibility of browser-level window chrome derived from window and
/// fullscreen state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChromeVisibility {
    pub(super) show_toolbar: bool,
    pub(super) allow_sidebar: bool,
    pub(super) hide_traffic_lights: bool,
}

/// Computes toolbar, sidebar/hover-peek, and native macOS traffic-light
/// visibility from one place so transitional or non-native page fullscreen
/// never leaves traffic lights floating over borderless page content.
///
/// In native fullscreen, AppKit moves the three standard buttons into its
/// auto-hiding fullscreen titlebar, so `hide_traffic_lights` stays `false`
/// there to avoid leaving the revealed fullscreen titlebar empty.
pub(super) fn chrome_visibility(
    onboarding: bool,
    is_agent: bool,
    page_fullscreen: bool,
    native_fullscreen: bool,
) -> ChromeVisibility {
    let normal_chrome = !onboarding && !is_agent && !page_fullscreen;
    ChromeVisibility {
        show_toolbar: normal_chrome,
        allow_sidebar: normal_chrome,
        hide_traffic_lights: (onboarding || page_fullscreen) && !native_fullscreen,
    }
}

/// The address pill's hover group: what shows only while the pointer is on
/// the pill belongs to it.
pub(in crate::browser) const ADDRESS_GROUP: &str = "address";

impl BrowserWindow {
    pub(super) fn chrome_visibility(&self, native_fullscreen: bool) -> ChromeVisibility {
        chrome_visibility(
            self.onboarding,
            self.is_agent(),
            self.is_page_fullscreen(),
            native_fullscreen,
        )
    }

    pub(super) fn minimize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_overlays = self.command_bar.is_some() || self.leaving_command_bar.is_some();
        self.close_command_bar(cx);
        if !had_overlays {
            window.minimize_window();
            return;
        }
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            cx.update(|window, _| window.minimize_window()).ok();
        })
        .detach();
    }

    pub(super) fn show_toast(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        // The only trace of a toast outside the window, for the smoke test.
        log::debug!("toast: {text}");
        self.toast = Some(text);
        self.toast_generation += 1;
        let generation = self.toast_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            this.update(cx, |this, cx| {
                if this.toast_generation == generation {
                    this.toast = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// A round, borderless icon button that turns to glass under the pointer.
    /// When `enabled` is false it is dimmed and clicking does nothing.
    pub(super) fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon_name: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let button = self.bare_icon_button(id, icon_name, enabled, cx, on_click);
        if enabled {
            button
                .hover(|style| style.bg(rgba(colors().glass_hover)))
                .active(|style| style.bg(rgba(colors().glass_active)))
        } else {
            button
        }
    }

    /// An icon button with no glass under the pointer: what [`Self::icon_button`]
    /// is made from.
    pub(super) fn bare_icon_button(
        &self,
        id: impl Into<ElementId>,
        icon_name: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let base = div()
            .id(id.into())
            .role(Role::Button)
            .focus_visible(|s| s.shadow(crate::style::focus_ring()))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            // Inside a drag handle, a press on a button must not move the window.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(
                icon_name,
                if enabled {
                    rgba(colors().text_dim)
                } else {
                    rgba(colors().text_faint)
                },
            ));

        if enabled {
            base.cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    on_click(this, window, cx)
                }))
        } else {
            base
        }
    }

    /// A button on a tab's row: close, unload, remove. The row is already
    /// lit under the pointer, so the button lights a small tile of its own,
    /// brighter than the row, and its icon with it: which of the row's
    /// buttons a press would land on, and that it is not the tab itself.
    pub(super) fn tab_button(
        &self,
        id: impl Into<ElementId>,
        icon_name: &'static str,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        const GROUP: &str = "tab-button";
        let symbol = gpui::svg()
            .path(SharedString::from(format!("icons/{icon_name}.svg")))
            .size(px(16.))
            .flex_shrink_0()
            .text_color(rgba(colors().text_dim))
            .group_hover(GROUP, |style| style.text_color(rgba(colors().text)));
        div()
            .id(id.into())
            .role(Role::Button)
            .group(GROUP)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .cursor_pointer()
            // A press on a button must not start dragging the tab.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_click(this, window, cx)
            }))
            .child(
                div()
                    .id("tile")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded(px(6.))
                    .group_hover(GROUP, |style| style.bg(rgba(colors().glass_active)))
                    .group_active(GROUP, |style| style.bg(rgba(colors().glass_hover)))
                    .child(symbol),
            )
    }

    pub(super) fn render_sidebar_toggle(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.icon_button(
            id,
            if self.sidebar.show_sidebar {
                "layout-sidebar-left-collapse"
            } else {
                "layout-sidebar-left-expand"
            },
            true,
            cx,
            |this, _, cx| this.toggle_sidebar(cx),
        )
        .labelled(if self.sidebar.show_sidebar {
            t("隐藏边栏", "Hide Sidebar")
        } else {
            t("显示边栏", "Show Sidebar")
        })
    }

    /// Back, forward, and reload/stop.
    pub(super) fn render_nav_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_go_back, can_go_forward, has_page) = match self.active_webview() {
            Some(webview) => {
                let webview = webview.read(cx);
                (webview.can_go_back(), webview.can_go_forward(), true)
            }
            None => (false, false, false),
        };

        div()
            .id("navigation")
            .role(Role::Toolbar)
            .aria_label(t("导航", "Navigation"))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                self.icon_button("back", "arrow-left", can_go_back, cx, |this, _, cx| {
                    this.navigate_page(cx, |page| page.go_back())
                })
                .labelled(t("后退", "Back")),
            )
            .child(
                self.icon_button(
                    "forward",
                    "arrow-right",
                    can_go_forward,
                    cx,
                    |this, _, cx| this.navigate_page(cx, |page| page.go_forward()),
                )
                .labelled(t("前进", "Forward")),
            )
            .child(self.render_reload_button(has_page, cx))
    }

    /// Reload, as Arc has it: an arrow going round, which a press turns a
    /// little way to the right and lets fall back. Pressed while the page
    /// loads, it stops the load.
    pub(super) fn render_reload_button(
        &self,
        has_page: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let color = if has_page {
            colors().text_dim
        } else {
            colors().text_faint
        };
        // While the page loads a press stops it, so the button says so: an x
        // and "Stop", where the arrow would promise a reload it won't do.
        let loading = has_page
            && self
                .active_webview()
                .is_some_and(|page| page.read(cx).is_loading());
        let arrow = gpui::svg()
            .path(if loading {
                "icons/x.svg"
            } else {
                "icons/arrow-clockwise.svg"
            })
            .size(px(16.))
            .flex_shrink_0()
            .text_color(rgba(color));
        let nudged = self
            .reload_pressed
            .filter(|(at, _)| !loading && at.elapsed() < RELOAD_NUDGE);
        let arrow = match nudged {
            // Each press its own, so one straight after another starts over.
            Some((_, press)) => arrow
                .with_animation(
                    ElementId::NamedInteger("reload-nudge".into(), press),
                    Animation::new(RELOAD_NUDGE),
                    |arrow, along| {
                        let turn = gpui::percentage(RELOAD_NUDGE_TURN * nudge(along));
                        arrow.with_transformation(gpui::Transformation::rotate(turn))
                    },
                )
                .into_any_element(),
            None => arrow.into_any_element(),
        };
        let button = div()
            .id("reload")
            .role(Role::Button)
            .labelled(if loading {
                t("停止", "Stop")
            } else {
                t("重新加载", "Reload")
            })
            .focus_visible(|s| s.shadow(crate::style::focus_ring()))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            // Inside a drag handle, a press on a button must not move the window.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(arrow);
        if !has_page {
            return button;
        }
        button
            .cursor_pointer()
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .active(|style| style.bg(rgba(colors().glass_active)))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.navigate_page(cx, |page| {
                    if page.is_loading() {
                        page.stop();
                    } else {
                        page.reload();
                    }
                });
                // Drawn again when the nudge is over, to come to rest.
                let press = this.reload_pressed.map_or(0, |(_, press)| press + 1);
                this.reload_pressed = Some((Instant::now(), press));
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(RELOAD_NUDGE).await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
            }))
    }

    /// The strip at the top of the sidebar. It drags the window.
    ///
    /// Windowed, it leaves room for the traffic lights, puts the sidebar toggle
    /// on the left, and the inline filter toggle on the right. Navigation
    /// controls live in the top toolbar.
    pub(super) fn render_titlebar(
        &self,
        layout: SidebarLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let filter_active =
            self.sidebar.sidebar_filter_input.is_some() || !self.sidebar.sidebar_filter.is_empty();
        let filter_toggle = div()
            .id("sidebar-filter-toggle")
            .role(Role::Button)
            .aria_label(t("筛选标签页与历史记录", "Filter tabs & history"))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(filter_active, |btn| btn.bg(rgba(pill_active_bg())))
            .hover(|style| style.bg(rgba(colors().glass_hover)))
            .active(|style| style.bg(rgba(colors().glass_active)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                if this.sidebar.sidebar_filter_input.is_some() {
                    this.close_sidebar_filter(window, cx);
                } else {
                    this.open_sidebar_filter(window, cx);
                }
            }))
            .child(icon(
                "search",
                rgba(if filter_active {
                    colors().text
                } else {
                    colors().text_dim
                }),
            ));

        let (pad_top, height, pad_left) = sidebar_titlebar_geometry(layout);
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .when(pad_top > 0., |strip| strip.pt(px(pad_top)))
            .h(px(height))
            .when(pad_left > 0., |strip| strip.pl(px(pad_left)))
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .child(self.render_sidebar_toggle("sidebar", cx))
            .child(div().flex_1())
            .child(filter_toggle)
    }

    /// The address pill in the top toolbar: clean full-width pill showing the
    /// active host or prompt. Clicking it opens the command bar on the URL.
    pub(super) fn render_address_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let raw_url = self.active_tab().map(|tab| tab.url(cx)).unwrap_or_default();
        let url = if is_new_tab_url(&raw_url) {
            String::new()
        } else {
            crate::extensions::display_url(&raw_url)
        };
        let empty = url.is_empty();
        let show_site_info =
            show_site_info_in_address(f32::from(self.address_bar_bounds.get().size.width));
        let address_bounds = self.address_bar_bounds.clone();
        let locate = canvas(
            move |bounds, _, _| address_bounds.set(bounds),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        div()
            .id("address")
            .relative()
            .overflow_hidden()
            .role(Role::Button)
            .aria_label(if empty {
                SharedString::from(t("搜索或输入网址", "Search or enter address"))
            } else {
                SharedString::from(tf(|| format!("网址：{url}"), || format!("Address: {url}")))
            })
            .group(ADDRESS_GROUP)
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(if show_site_info { 8. } else { 4. }))
            .h(px(32.))
            .pl(px(if show_site_info { 12. } else { 8. }))
            .pr(px(8.))
            .rounded(px(CONTROL_RADIUS))
            .bg(rgba(field_bg()))
            .border_1()
            .border_color(rgba(colors().stroke))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(field_hover_bg())))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_command_bar(false, window, cx)))
            .when(self.address_hidden, |pill| pill.opacity(0.))
            .child(locate)
            .when(empty, |pill| {
                pill.child(icon("search", rgba(colors().text_dim)))
            })
            .child(div().flex_1().min_w_0().child(Self::render_url(&url)))
            .children(
                self.render_site_info_button(cx)
                    .filter(|_| !empty && show_site_info),
            )
    }

    pub(super) fn toolbar_button(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        open: bool,
    ) -> Stateful<Div> {
        Self::toolbar_button_with_hover(id, label, open, colors().glass_hover)
    }

    fn toolbar_button_with_hover(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        open: bool,
        hover_bg: u32,
    ) -> Stateful<Div> {
        div()
            .id(id.into())
            .role(Role::Button)
            .labelled(label)
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(TOOLBAR_BUTTON_SIZE))
            .rounded(px(CONTROL_RADIUS))
            .cursor_pointer()
            .when(open, |btn| btn.bg(rgba(pill_active_bg())))
            .when(!open, |btn| btn.hover(move |s| s.bg(rgba(hover_bg))))
            .active(|s| s.bg(rgba(colors().glass_active)))
            .focus_visible(|s| s.shadow(focus_ring()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    /// Full-width navigation, address bar and toolbar actions.
    pub(super) fn render_top_toolbar(
        &self,
        fullscreen: bool,
        top_tabs: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let show_collapsed_toggle = !self.sidebar.show_sidebar && !top_tabs;

        let agent_indicator = self.toolbar_agent_indicator();
        let spaces_overview_button = if agent_indicator.count == 0 {
            Self::toolbar_button(
                "spaces-overview-button",
                agent_indicator.label(),
                self.previews.overview_opening,
            )
            .child(agent_indicator.icon())
        } else {
            let is_waiting = agent_indicator.waiting > 0;
            let tone = if is_waiting {
                agent::AGENT_WAIT
            } else {
                agent::AGENT_AURORA_A
            };
            let hover_bg = agent::with_alpha(tone, if is_waiting { 0x3a } else { 0x28 });
            Self::toolbar_button_with_hover(
                "spaces-overview-button",
                agent_indicator.label(),
                self.previews.overview_opening,
                hover_bg,
            )
            .w_auto()
            .min_w(px(TOOLBAR_BUTTON_SIZE))
            .max_w(px(52.))
            .px(px(8.))
            .bg(rgba(agent::with_alpha(
                tone,
                if is_waiting { 0x2a } else { 0x1a },
            )))
            .border_1()
            .border_color(rgba(agent::with_alpha(
                tone,
                if is_waiting { 0xaa } else { 0x55 },
            )))
            .child(agent_indicator.capsule())
        }
        .on_click(cx.listener(|this, _, window, cx| {
            cx.stop_propagation();
            this.toggle_spaces_overview(window, cx);
        }));

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .w_full()
            .h(px(TITLEBAR_HEIGHT))
            .px(px(MAIN_ISLAND_TOOLBAR_PAD_X))
            .when(show_collapsed_toggle, |bar| {
                bar.pl(px(if fullscreen {
                    MAIN_ISLAND_TOOLBAR_PAD_X
                } else {
                    TRAFFIC_LIGHTS_WIDTH
                }))
            })
            .gap(px(8.))
            .bg(rgba(island_surface_bg()))
            .border_b_1()
            .border_color(rgba(main_island_border()))
            .on_mouse_down(MouseButton::Left, window_drag_handle)
            .when(show_collapsed_toggle, |bar| {
                bar.child(self.render_sidebar_toggle("toolbar-sidebar-toggle", cx))
            })
            .child(self.render_nav_buttons(cx))
            .child(self.render_address_bar(cx))
            .child({
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(TOOLBAR_BUTTON_GAP))
                    .child(self.render_extensions_button(cx))
                    .child(spaces_overview_button)
                    .child(self.render_hub_button(cx))
            })
    }

    /// `www.`. Other addresses (files, extension pages) show in full, the
    /// host bright and the rest dimmed. Truncates at the start, so the end
    /// of a host, which says whose site it is, always shows; the command bar
    /// has the whole URL.
    pub(super) fn render_url(url: &str) -> impl IntoElement {
        // `accounts.google.com.security-check.evil.tld` must not be cut down
        // to what it is pretending to be.
        let text = div()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_start()
            .text_size(px(14.));
        if url.is_empty() {
            return text
                .text_color(rgba(colors().text_dim))
                .child(t("搜索或输入网址...", "Search or Enter URL..."));
        }
        let scheme = url
            .split_once(':')
            .map(|(scheme, _)| scheme.to_ascii_lowercase());
        if matches!(scheme.as_deref(), Some("http" | "https")) {
            let host = display_host(url);
            if !host.is_empty() {
                // The names before the site itself are dimmer than it.
                let names = HighlightStyle {
                    color: Some(rgba(colors().text_dim).into()),
                    ..Default::default()
                };
                let site = site_start(&host);
                return text
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(colors().text))
                    .child(
                        StyledText::new(SharedString::from(host))
                            .with_highlights((site > 0).then_some((0..site, names))),
                    );
            }
        }
        let host = HighlightStyle {
            color: Some(rgba(colors().text).into()),
            ..Default::default()
        };
        text.text_color(rgba(colors().text_dim)).child(
            StyledText::new(SharedString::from(url.to_string()))
                .with_highlights(host_range(url).map(|range| (range, host))),
        )
    }

    pub(super) fn render_toast(&self, text: SharedString) -> impl IntoElement {
        div()
            .absolute()
            .bottom(px(20.))
            .left_0()
            .w_full()
            .flex()
            .justify_center()
            .child(
                floating_glass()
                    .id("floating-toast")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .px_4()
                    .py_2()
                    .rounded_full()
                    .text_sm()
                    .text_color(rgba(colors().text))
                    .child(text)
                    .with_animation(
                        ElementId::NamedInteger("toast".into(), self.toast_generation),
                        Animation::new(Duration::from_millis(220))
                            .with_easing(gpui::ease_out_quint()),
                        |toast, delta| toast.opacity(delta).mt(px(8. * (1. - delta))),
                    ),
            )
    }
}

pub(super) fn show_site_info_in_address(width: f32) -> bool {
    !(width > 0. && width < 140.)
}

#[cfg(test)]
mod tests {
    use super::show_site_info_in_address;

    #[test]
    fn site_info_hides_only_at_measured_narrow_address_widths() {
        assert!(!show_site_info_in_address(40.0));
        assert!(!show_site_info_in_address(100.0));
        assert!(show_site_info_in_address(200.0));
        assert!(show_site_info_in_address(800.0));
        assert!(show_site_info_in_address(0.0));
    }
}
