//! Floating Agent Picture-in-Picture (PiP) monitor window and Sidebar Space
//! badge helpers.
//!
//! `AgentPipWindow` floats above other windows (`WindowKind::Floating`) so the
//! person can watch an active background Agent Space without switching away
//! from their own Space. For OSR webviews it renders the latest captured
//! `IOSurface` frame; for windowed native NSViews it renders a live status/URL
//! summary card and never steals or reparents native NSViews.

use std::{sync::Arc, time::Duration};

use gpui::{
    div, point, prelude::*, px, rgba, size, Animation, AnimationExt, AnyElement, Bounds, Context,
    FontWeight, ImageSource, MouseButton, RenderImage, Role, SharedString, Subscription, Task,
    WeakEntity, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions,
};

use super::{
    agent::{AgentState, AGENT_AURORA_A, AGENT_WAIT},
    BrowserWindow, Space,
};
use crate::style::{colors, floating_glass, icon, rail_bg, window_drag_handle};

pub(super) const PIP_DEFAULT_WIDTH: f32 = 340.;
pub(super) const PIP_DEFAULT_HEIGHT: f32 = 230.;
pub(super) const PIP_MIN_WIDTH: f32 = 260.;
pub(super) const PIP_MIN_HEIGHT: f32 = 180.;
pub(super) const PIP_MARGIN: f32 = 24.;
const PIP_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const PIP_JPEG_QUALITY: u8 = 75;
/// Distinct muted aurora color for `delivered_unread` Space badges.
pub(super) const DELIVERED_UNREAD_BADGE_COLOR: u32 = (AGENT_AURORA_A & 0xffff_ff00) | 0x99;

/// Priority color for a Space switcher badge dot:
/// `needs_attention` (amber) > `has_agent` (aurora) > `delivered_unread` (muted aurora).
pub(super) fn space_badge_color(
    has_agent: bool,
    needs_attention: bool,
    delivered_unread: bool,
) -> Option<u32> {
    if needs_attention {
        Some(AGENT_WAIT)
    } else if has_agent {
        Some(AGENT_AURORA_A)
    } else if delivered_unread {
        Some(DELIVERED_UNREAD_BADGE_COLOR)
    } else {
        None
    }
}

/// Computes clamped bottom-right anchored bounds for the floating Agent PiP
/// window within `screen` (normally `display.visible_bounds()`).
pub(super) fn pip_window_bounds(
    screen: Bounds<f32>,
    requested_width: f32,
    requested_height: f32,
) -> Bounds<f32> {
    let max_w = (screen.size.width - 2. * PIP_MARGIN).max(PIP_MIN_WIDTH);
    let max_h = (screen.size.height - 2. * PIP_MARGIN).max(PIP_MIN_HEIGHT);
    let width = requested_width.clamp(PIP_MIN_WIDTH, max_w);
    let height = requested_height.clamp(PIP_MIN_HEIGHT, max_h);
    let max_x = screen.origin.x + (screen.size.width - width).max(0.);
    let max_y = screen.origin.y + (screen.size.height - height).max(0.);
    let min_x = (screen.origin.x + PIP_MARGIN).min(max_x);
    let min_y = (screen.origin.y + PIP_MARGIN).min(max_y);
    let origin_x = (screen.origin.x + screen.size.width - width - PIP_MARGIN).clamp(min_x, max_x);
    let origin_y = (screen.origin.y + screen.size.height - height - PIP_MARGIN).clamp(min_y, max_y);
    Bounds {
        origin: point(origin_x, origin_y),
        size: size(width, height),
    }
}

/// Structured agent status displayed in the floating PiP header and controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PipAgentStatus {
    Working,
    NeedsInput,
    Paused,
    Finished,
}

impl PipAgentStatus {
    const fn from_mark(state: AgentState, needs_user: bool) -> Self {
        match state {
            AgentState::Working => Self::Working,
            AgentState::TakenOver if needs_user => Self::NeedsInput,
            AgentState::TakenOver => Self::Paused,
            AgentState::Finished => Self::Finished,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Working => crate::i18n::t("工作中", "Working"),
            Self::NeedsInput => crate::i18n::t("需要介入", "Needs Input"),
            Self::Paused => crate::i18n::t("已暂停", "Paused"),
            Self::Finished => crate::i18n::t("已完成", "Finished"),
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::Working => AGENT_AURORA_A,
            Self::NeedsInput | Self::Paused => AGENT_WAIT,
            Self::Finished => colors().text_faint,
        }
    }

    const fn is_working(self) -> bool {
        matches!(self, Self::Working)
    }

    const fn is_paused(self) -> bool {
        matches!(self, Self::Paused | Self::NeedsInput)
    }

    const fn needs_user(self) -> bool {
        matches!(self, Self::NeedsInput)
    }

    const fn is_finished(self) -> bool {
        matches!(self, Self::Finished)
    }
}

/// Returns whether an async OSR frame decoded for `(target_space_id, target_gen)`
/// still matches the PiP window's active `(current_space_id, current_gen)`.
const fn is_capture_current(
    current_space_id: u64,
    current_gen: u64,
    target_space_id: u64,
    target_gen: u64,
) -> bool {
    current_space_id == target_space_id && current_gen == target_gen
}

struct PipSnapshot {
    space_index: usize,
    space_name: String,
    agent_name: String,
    status: PipAgentStatus,
    tab_title: String,
    tab_url: String,
    tab_count: usize,
    is_windowed: bool,
    fallback_preview: Option<Arc<RenderImage>>,
    latest_activity: Option<String>,
}

/// Floating, always-on-top monitor for an active Agent Space.
pub(super) struct AgentPipWindow {
    browser: WeakEntity<BrowserWindow>,
    browser_window: WindowHandle<BrowserWindow>,
    space_id: u64,
    capture_gen: u64,
    preview_image: Option<Arc<RenderImage>>,
    last_frame_key: Option<(u32, u32)>,
    capturing: bool,
    _observe: Subscription,
    _refresh: Task<()>,
}

impl AgentPipWindow {
    fn new(
        browser: gpui::Entity<BrowserWindow>,
        browser_window: WindowHandle<BrowserWindow>,
        space_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&browser, |_, _, cx| cx.notify());
        let refresh = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(PIP_REFRESH_INTERVAL).await;
            let keep_going = this
                .update_in(cx, |pip, window, cx| pip.tick(window, cx))
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        });
        let mut pip = Self {
            browser: browser.downgrade(),
            browser_window,
            space_id,
            capture_gen: 0,
            preview_image: None,
            last_frame_key: None,
            capturing: false,
            _observe: observe,
            _refresh: refresh,
        };
        cx.on_release(|this, cx| {
            if let Some(old) = this.preview_image.take() {
                cx.defer(move |cx| cx.drop_image(old, None));
            }
        })
        .detach();
        pip.refresh_osr_preview(cx);
        pip
    }

    fn set_preview_image(&mut self, next: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if let Some(old) = std::mem::replace(&mut self.preview_image, next) {
            cx.defer(move |cx| cx.drop_image(old, None));
        }
    }

    fn set_space(&mut self, space_id: u64, cx: &mut Context<Self>) {
        if self.space_id == space_id {
            return;
        }
        self.space_id = space_id;
        self.capture_gen = self.capture_gen.wrapping_add(1);
        self.set_preview_image(None, cx);
        self.last_frame_key = None;
        self.capturing = false;
        self.refresh_osr_preview(cx);
        cx.notify();
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(browser) = self.browser.upgrade() else {
            window.remove_window();
            return false;
        };
        let still_valid = browser
            .read(cx)
            .spaces
            .iter()
            .any(|s| s.id == self.space_id && s.control.is_some());
        if !still_valid {
            self.close_self(window, cx);
            return false;
        }
        self.refresh_osr_preview(cx);
        cx.notify();
        true
    }

    fn close_self(&self, window: &mut Window, cx: &mut Context<Self>) {
        let space_id = self.space_id;
        let _ = self.browser_window.update(cx, |browser, _, cx| {
            if browser
                .agent_pip
                .as_ref()
                .is_some_and(|(id, _)| *id == space_id)
            {
                browser.agent_pip = None;
                cx.notify();
            }
        });
        window.remove_window();
    }

    fn refresh_osr_preview(&mut self, cx: &mut Context<Self>) {
        if self.capturing {
            return;
        }
        let Some(browser) = self.browser.upgrade() else {
            return;
        };
        let handle = {
            let browser = browser.read(cx);
            let Some(space) = browser.spaces.iter().find(|s| s.id == self.space_id) else {
                return;
            };
            let tab = active_space_tab(space);
            let Some(webview) = tab.and_then(|t| t.webview.as_ref()) else {
                return;
            };
            let webview_ref = webview.read(cx);
            if webview_ref.is_windowed() {
                return;
            }
            webview_ref.capture_osr_frame()
        };
        let Some(handle) = handle else {
            return;
        };
        let key = (handle.surface_id(), handle.seed());
        if self.last_frame_key == Some(key) {
            return;
        }
        self.capturing = true;
        self.capture_gen = self.capture_gen.wrapping_add(1);
        let target_space_id = self.space_id;
        let target_gen = self.capture_gen;
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let encoded = handle.encode_cached(true, true, PIP_JPEG_QUALITY).ok()?;
                    super::space_preview::decode_disk_preview(&encoded.bytes)
                })
                .await;
            let _ = this.update(cx, |pip, cx| {
                if !is_capture_current(pip.space_id, pip.capture_gen, target_space_id, target_gen) {
                    return;
                }
                pip.capturing = false;
                if let Some(img) = decoded {
                    pip.set_preview_image(Some(img), cx);
                    pip.last_frame_key = Some(key);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn snapshot(&self, cx: &gpui::App) -> Option<PipSnapshot> {
        let browser_entity = self.browser.upgrade()?;
        let browser = browser_entity.read(cx);
        let space_index = browser.spaces.iter().position(|s| s.id == self.space_id)?;
        let space = &browser.spaces[space_index];
        let control = space.control.as_ref()?;
        let (agent_name, _, _, _, _) = control.mark.hub_summary();
        let status = PipAgentStatus::from_mark(control.mark.state, control.mark.needs_user);

        let active_tab = active_space_tab(space);
        let (tab_title, tab_url, is_windowed) = match active_tab {
            Some(tab) => (
                tab.title(cx),
                tab.url(cx),
                tab.webview
                    .as_ref()
                    .is_some_and(|w| w.read(cx).is_windowed()),
            ),
            None => (
                crate::i18n::t("无活动标签页", "No active tab").to_string(),
                String::new(),
                false,
            ),
        };

        let space_label = super::space_names(cx)
            .into_iter()
            .find(|(id, _)| *id == space.id)
            .map(|(_, label)| label)
            .unwrap_or_else(|| space.name.clone());
        let latest_activity = crate::agent::audit::latest_for_space(&space_label)
            .or_else(|| {
                let trimmed = space.name.trim();
                (!trimmed.is_empty())
                    .then_some(trimmed)
                    .and_then(crate::agent::audit::latest_for_space)
            })
            .map(|entry| {
                let target = entry
                    .target
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!entry.ok).then_some(entry.error_code.as_deref()).flatten());
                match target {
                    Some(t) => format!("{} · {} · {}ms", entry.tool, t, entry.ms),
                    None => format!("{} · {}ms", entry.tool, entry.ms),
                }
            });

        Some(PipSnapshot {
            space_index,
            space_name: if space.name.trim().is_empty() {
                crate::i18n::t("智能体空间", "Agent Space").to_string()
            } else {
                space.name.clone()
            },
            agent_name,
            status,
            tab_title,
            tab_url,
            tab_count: space.tabs.len(),
            is_windowed,
            fallback_preview: browser.previews.space_previews.get(&space.id).cloned(),
            latest_activity,
        })
    }
}

fn active_space_tab(space: &Space) -> Option<&super::Tab> {
    let active_id = space
        .control
        .as_ref()
        .and_then(|c| c.active_tab)
        .or(space.last_active);
    active_id
        .and_then(|id| space.tabs.iter().find(|t| t.id == id))
        .or_else(|| space.tabs.first())
}

impl Render for AgentPipWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = floating_glass()
            .id("agent-pip-window")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(14.))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, window_drag_handle);

        let Some(snap) = self.snapshot(cx) else {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgba(colors().text_dim))
                    .child(crate::i18n::t("智能体空间已关闭", "Agent Space closed")),
            );
        };

        let space_id = self.space_id;
        let space_index = snap.space_index;
        let state_color = snap.status.color();

        let dot: AnyElement = if snap.status.is_working() || snap.status.needs_user() {
            div()
                .flex_none()
                .size(px(8.))
                .rounded_full()
                .bg(rgba(state_color))
                .with_animation(
                    "agent-pip-dot",
                    Animation::new(Duration::from_millis(1600))
                        .repeat()
                        .with_easing(gpui::ease_in_out)
                        .with_max_fps(super::PULSE_FPS),
                    |dot, delta| {
                        let pulse = 1. - (2. * delta - 1.).abs();
                        dot.opacity(0.45 + 0.55 * pulse)
                    },
                )
                .into_any_element()
        } else {
            div()
                .flex_none()
                .size(px(8.))
                .rounded_full()
                .bg(rgba(state_color))
                .into_any_element()
        };

        let header = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .h(px(24.))
            .px(px(4.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .child(dot)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgba(colors().text))
                            .child(SharedString::from(format!(
                                "{} · {}",
                                snap.agent_name, snap.space_name
                            ))),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(rgba(rail_bg()))
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .text_xs()
                            .text_color(rgba(colors().text_dim))
                            .child(snap.status.label()),
                    ),
            )
            .child(
                crate::ui::stop_click_prop(crate::ui::icon_btn(
                    "agent-pip-header-close",
                    22.,
                    11.,
                    crate::i18n::t("关闭画中画", "Close PiP"),
                    true,
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_self(window, cx);
                }))
                .child(icon("x", rgba(colors().text_dim))),
            );

        let preview_image = if !snap.is_windowed {
            self.preview_image.clone().or(snap.fallback_preview)
        } else {
            None
        };

        let preview_body: AnyElement = if let Some(img) = preview_image {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .rounded(px(8.))
                .overflow_hidden()
                .bg(rgba(rail_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .child(
                    gpui::img(ImageSource::Render(img))
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                )
                .into_any_element()
        } else {
            let url_line = if snap.tab_url.is_empty() {
                crate::i18n::t("正在等待页面…", "Waiting for page…").to_string()
            } else {
                snap.tab_url.clone()
            };
            let mode_badge = if snap.is_windowed {
                crate::i18n::t("窗口化标签页（实时视图）", "Windowed tab (live view)")
            } else {
                crate::i18n::t("后台渲染标签页", "OSR background tab")
            };
            div()
                .flex_1()
                .min_h_0()
                .rounded(px(8.))
                .bg(rgba(rail_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .p(px(10.))
                .flex()
                .flex_col()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgba(colors().text))
                                .truncate()
                                .child(SharedString::from(snap.tab_title)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgba(colors().text_dim))
                                .truncate()
                                .child(SharedString::from(url_line)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child(mode_badge)
                        .child(SharedString::from(crate::i18n::tf(
                            || format!("{} 个标签页", snap.tab_count),
                            || format!("{} tab(s)", snap.tab_count),
                        ))),
                )
                .into_any_element()
        };

        let pause_label = if snap.status.is_paused() {
            crate::i18n::t("继续", "Resume")
        } else {
            crate::i18n::t("暂停", "Pause")
        };
        let activity_text = snap.latest_activity.unwrap_or_else(|| {
            crate::i18n::t("空闲 — 暂无最近工具调用", "Idle — no recent tool calls").to_string()
        });

        let footer = div()
            .flex()
            .flex_shrink_0()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .px(px(4.))
                    .truncate()
                    .text_xs()
                    .text_color(rgba(colors().text_faint))
                    .child(SharedString::from(activity_text)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(4.))
                    .when(!snap.status.is_finished(), |row| {
                        row.child(
                            pip_button("agent-pip-pause", pause_label, snap.status.is_paused())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let _ = this.browser_window.update(cx, |browser, _, cx| {
                                        browser.toggle_agent_pause_for_space(space_id, cx);
                                    });
                                }))
                                .child(pause_label),
                        )
                    })
                    .child(
                        pip_button(
                            "agent-pip-focus",
                            crate::i18n::t("切换到此空间", "Focus Space"),
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this.browser_window.update(cx, |browser, window, cx| {
                                window.activate_window();
                                browser.enter_space(space_index, None, window, cx);
                            });
                        }))
                        .child(crate::i18n::t("切换到此空间", "Focus Space")),
                    )
                    .child(
                        pip_button("agent-pip-close", crate::i18n::t("关闭", "Close"), false)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_self(window, cx);
                            }))
                            .child(crate::i18n::t("关闭", "Close")),
                    ),
            );

        let _ = window;
        root.child(header).child(preview_body).child(footer)
    }
}

fn pip_button(id: &'static str, label: &'static str, active: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex_none()
        .flex()
        .items_center()
        .h(px(22.))
        .px(px(8.))
        .rounded_full()
        .bg(rgba(if active { colors().accent } else { rail_bg() }))
        .border_1()
        .border_color(rgba(colors().stroke))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(if active {
            colors().on_accent
        } else {
            colors().text
        }))
        .cursor_pointer()
        .hover(|s| {
            if active {
                s.opacity(0.9)
            } else {
                s.bg(rgba(colors().glass_hover))
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl BrowserWindow {
    /// Returns whether the floating Agent PiP monitor is currently open for `space_id`.
    #[allow(dead_code)]
    pub(super) fn is_agent_pip_open_for(&self, space_id: u64) -> bool {
        self.agent_pip
            .as_ref()
            .is_some_and(|(id, _)| *id == space_id)
    }

    /// Toggles the floating Agent PiP monitor for the current or first active
    /// agent-controlled Space.
    pub(super) fn toggle_agent_pip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_pip.is_some() {
            self.close_agent_pip(cx);
            return;
        }
        let target = if self.space().is_agent_controlled() {
            Some(self.space().id)
        } else {
            self.spaces
                .iter()
                .find(|s| s.is_agent_controlled())
                .map(|s| s.id)
        };
        let Some(space_id) = target else {
            self.show_toast(
                crate::i18n::t(
                    "没有可监视的活跃智能体空间",
                    "No active agent Space to monitor",
                ),
                cx,
            );
            return;
        };
        self.open_agent_pip(space_id, window, cx);
    }

    /// Toggles or switches the floating Agent PiP monitor to `space_id`.
    pub(super) fn toggle_agent_pip_for_space(
        &mut self,
        space_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((open_id, handle)) = self.agent_pip {
            if open_id == space_id {
                self.close_agent_pip(cx);
                return;
            }
            if handle
                .update(cx, |pip, _, cx| pip.set_space(space_id, cx))
                .is_ok()
            {
                self.agent_pip = Some((space_id, handle));
                cx.notify();
                return;
            }
            self.agent_pip = None;
        }
        if !self
            .spaces
            .iter()
            .any(|s| s.id == space_id && s.control.is_some())
        {
            return;
        }
        self.open_agent_pip(space_id, window, cx);
    }

    pub(super) fn close_agent_pip(&mut self, cx: &mut Context<Self>) {
        if let Some((_, handle)) = self.agent_pip.take() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
            cx.notify();
        }
    }

    fn open_agent_pip(&mut self, space_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(browser_window) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let browser = cx.entity();
        let display = window.display(cx).or_else(|| cx.primary_display());
        let screen = display
            .as_ref()
            .map(|d| d.visible_bounds())
            .unwrap_or_else(|| window.bounds());
        let f32_bounds = pip_window_bounds(
            Bounds {
                origin: point(f32::from(screen.origin.x), f32::from(screen.origin.y)),
                size: size(f32::from(screen.size.width), f32::from(screen.size.height)),
            },
            PIP_DEFAULT_WIDTH,
            PIP_DEFAULT_HEIGHT,
        );
        let window_bounds = Bounds {
            origin: point(px(f32_bounds.origin.x), px(f32_bounds.origin.y)),
            size: size(px(f32_bounds.size.width), px(f32_bounds.size.height)),
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(window_bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::Floating,
            is_movable: true,
            is_resizable: true,
            window_min_size: Some(size(px(PIP_MIN_WIDTH), px(PIP_MIN_HEIGHT))),
            is_minimizable: false,
            display_id: display.map(|d| d.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        cx.defer(move |cx| {
            let opened = cx.open_window(options, |window, cx| {
                crate::window_chrome::make_resizable(window);
                crate::window_chrome::set_traffic_lights_hidden(window, true);
                cx.new(|cx| {
                    AgentPipWindow::new(browser.clone(), browser_window, space_id, window, cx)
                })
            });
            match opened {
                Ok(handle) => {
                    let _ = browser_window.update(cx, |this, _, cx| {
                        if let Some((_, old)) = this.agent_pip.replace((space_id, handle)) {
                            let _ = old.update(cx, |_, window, _| window.remove_window());
                        }
                        cx.notify();
                    });
                }
                Err(error) => log::error!("could not open agent PiP window: {error}"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_badge_color_respects_priority_and_distinct_unread() {
        assert_eq!(space_badge_color(false, false, false), None);
        assert_eq!(
            space_badge_color(false, false, true),
            Some(DELIVERED_UNREAD_BADGE_COLOR)
        );
        assert_ne!(DELIVERED_UNREAD_BADGE_COLOR, AGENT_AURORA_A);
        assert_eq!(space_badge_color(true, false, false), Some(AGENT_AURORA_A));
        assert_eq!(space_badge_color(true, false, true), Some(AGENT_AURORA_A));
        assert_eq!(space_badge_color(true, true, true), Some(AGENT_WAIT));
        assert_eq!(space_badge_color(false, true, false), Some(AGENT_WAIT));
    }

    #[test]
    fn pip_window_bounds_anchors_bottom_right_and_clamps_sizes() {
        let screen = Bounds {
            origin: point(0., 0.),
            size: size(1440., 900.),
        };
        let default_bounds = pip_window_bounds(screen, PIP_DEFAULT_WIDTH, PIP_DEFAULT_HEIGHT);
        assert_eq!(default_bounds.size.width, 340.);
        assert_eq!(default_bounds.size.height, 230.);
        assert_eq!(default_bounds.origin.x, 1440. - 340. - PIP_MARGIN);
        assert_eq!(default_bounds.origin.y, 900. - 230. - PIP_MARGIN);

        // Below minimum size is clamped up to PIP_MIN_*.
        let too_small = pip_window_bounds(screen, 100., 90.);
        assert_eq!(too_small.size.width, PIP_MIN_WIDTH);
        assert_eq!(too_small.size.height, PIP_MIN_HEIGHT);

        // Oversized request is clamped to fit within screen margins.
        let small_screen = Bounds {
            origin: point(100., 50.),
            size: size(400., 300.),
        };
        let clamped = pip_window_bounds(small_screen, 800., 600.);
        assert_eq!(clamped.size.width, 400. - 2. * PIP_MARGIN);
        assert_eq!(clamped.size.height, 300. - 2. * PIP_MARGIN);
        assert_eq!(clamped.origin.x, 100. + PIP_MARGIN);
        assert_eq!(clamped.origin.y, 50. + PIP_MARGIN);
    }

    #[test]
    fn pip_window_bounds_respects_visible_bounds_insets_for_dock_and_menu_bar() {
        // 1440x900 display with 38px menu bar at top and 72px Dock at bottom.
        let visible = Bounds {
            origin: point(0., 38.),
            size: size(1440., 790.),
        };
        let placed = pip_window_bounds(visible, PIP_DEFAULT_WIDTH, PIP_DEFAULT_HEIGHT);
        assert!(placed.origin.y >= visible.origin.y);
        assert_eq!(
            placed.origin.y + placed.size.height,
            visible.origin.y + visible.size.height - PIP_MARGIN
        );
        assert!(placed.origin.y + placed.size.height < 900. - 72.);

        // Tight visible area with left Dock stays within visible bounds.
        let tight = Bounds {
            origin: point(70., 38.),
            size: size(280., 200.),
        };
        let placed_tight = pip_window_bounds(tight, PIP_DEFAULT_WIDTH, PIP_DEFAULT_HEIGHT);
        assert!(placed_tight.origin.x >= tight.origin.x);
        assert!(placed_tight.origin.y >= tight.origin.y);
        assert!(
            placed_tight.origin.x + placed_tight.size.width <= tight.origin.x + tight.size.width
        );
        assert!(
            placed_tight.origin.y + placed_tight.size.height <= tight.origin.y + tight.size.height
        );
    }

    #[test]
    fn pip_agent_status_localizes_and_classifies_structured_states() {
        use crate::i18n::{with_language, UiLanguage};

        let working = PipAgentStatus::from_mark(AgentState::Working, false);
        let needs_input = PipAgentStatus::from_mark(AgentState::TakenOver, true);
        let paused = PipAgentStatus::from_mark(AgentState::TakenOver, false);
        let finished = PipAgentStatus::from_mark(AgentState::Finished, false);

        assert!(working.is_working() && !working.is_paused() && !working.is_finished());
        assert!(needs_input.needs_user() && needs_input.is_paused() && !needs_input.is_working());
        assert!(paused.is_paused() && !paused.needs_user() && !paused.is_finished());
        assert!(finished.is_finished() && !finished.is_working() && !finished.is_paused());

        with_language(UiLanguage::ZhCn, || {
            assert_eq!(working.label(), "工作中");
            assert_eq!(needs_input.label(), "需要介入");
            assert_eq!(paused.label(), "已暂停");
            assert_eq!(finished.label(), "已完成");
        });
        with_language(UiLanguage::En, || {
            assert_eq!(working.label(), "Working");
            assert_eq!(needs_input.label(), "Needs Input");
            assert_eq!(paused.label(), "Paused");
            assert_eq!(finished.label(), "Finished");
        });
    }

    #[test]
    fn capture_generation_guard_rejects_stale_space_or_generation() {
        assert!(is_capture_current(10, 3, 10, 3));
        // Different space_id after switching spaces.
        assert!(!is_capture_current(11, 3, 10, 3));
        // Returned to the same space_id, but an older capture_gen finished late.
        assert!(!is_capture_current(10, 5, 10, 3));
        // Both space_id and capture_gen differ.
        assert!(!is_capture_current(12, 4, 10, 3));
    }
}
