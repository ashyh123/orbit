//! Top-center Apple Liquid Glass Dynamic Island floating control pill for
//! active Agent-controlled Spaces.

use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgba, size, Animation, AnimationExt, AnyElement, App, Bounds, Context,
    FontWeight, MouseButton, Role, SharedString, Subscription, Task, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use super::{
    agent::{with_alpha, AgentState, AGENT_AURORA_A, AGENT_WAIT},
    BrowserWindow,
};
use crate::{
    i18n::t,
    style::is_dark,
    ui::Labelled,
    window_chrome::{
        capture_parent_window, configure_liquid_glass_island, detach_floating_island,
        sync_floating_island, ParentWindowRef,
    },
};

pub(super) const ISLAND_HEIGHT: f64 = 42.0;
pub(super) const ISLAND_CORNER_RADIUS: f64 = 21.0;
pub(super) const ISLAND_TOP_OFFSET: f64 = 12.0;
const ISLAND_POLL_INTERVAL: Duration = Duration::from_millis(120);
const NUDGE_DURATION: Duration = Duration::from_millis(380);
/// Extra width the island takes when it shows the agent's line, so a short
/// reason ("Please sign in") reads whole instead of cut to a word.
const ISLAND_DOING_EXTRA_WIDTH: f64 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AgentIslandMode {
    Working,
    TakenOver,
    NeedsUser,
    Finished,
    /// The agent asked to do something that needs the person's yes.
    Confirming,
}

impl AgentIslandMode {
    pub(super) const fn from_state(state: AgentState, needs_user: bool) -> Self {
        match state {
            AgentState::Working => Self::Working,
            AgentState::TakenOver if needs_user => Self::NeedsUser,
            AgentState::TakenOver => Self::TakenOver,
            AgentState::Finished => Self::Finished,
        }
    }

    pub(super) const fn width(self) -> f64 {
        match self {
            Self::Working => 268.0,
            Self::TakenOver => 220.0,
            Self::NeedsUser => 236.0,
            Self::Finished => 252.0,
            Self::Confirming => 340.0,
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Working => t("Agent 正在控制", "Agent Controlling"),
            Self::TakenOver => t("已接管", "Taken Over"),
            Self::NeedsUser => t("需要你操作", "Your Turn"),
            Self::Finished => t("已完成", "Done"),
            Self::Confirming => t("需要确认", "Confirm Action"),
        }
    }

    /// Whether the agent's own line (what it is doing, or why it needs the
    /// person) belongs under the title. A manual take-over's line is stale.
    pub(super) const fn shows_doing(self) -> bool {
        matches!(self, Self::Working | Self::NeedsUser)
    }

    /// The island's width, with room for the agent's line when it has one.
    pub(super) fn width_for(self, doing: &str) -> f64 {
        if self.shows_doing() && !doing.trim().is_empty() {
            self.width() + ISLAND_DOING_EXTRA_WIDTH
        } else {
            self.width()
        }
    }

    pub(super) fn button_label(self) -> &'static str {
        match self {
            Self::Working => t("接管", "Take Over"),
            Self::TakenOver | Self::NeedsUser => t("交回 Agent", "Resume Agent"),
            Self::Finished => t("在我的窗口打开", "Open Here"),
            Self::Confirming => t("允许本次", "Allow Once"),
        }
    }
}

/// Whether the island hides for a moment: while the window opens, during
/// onboarding, and while Spaces are shown together or slide past.
pub(super) fn island_suppressed_by_flags(
    opening: bool,
    onboarding: bool,
    spaces_overview: bool,
    overview_opening: bool,
    space_switch_active: bool,
    sideways_swipe_active: bool,
    swipe_release_active: bool,
) -> bool {
    opening
        || onboarding
        || spaces_overview
        || overview_opening
        || space_switch_active
        || sideways_swipe_active
        || swipe_release_active
}

/// What the island shows for the active Space, with the agent's line, or
/// `None` when it hides. A pending approval outranks the agent's state.
fn island_mode_for_browser(browser: &BrowserWindow) -> Option<(AgentIslandMode, SharedString)> {
    if browser.is_agent_island_suppressed() {
        return None;
    }
    let agent = browser.active_space_agent()?;
    if !browser.should_show_agent_island_on_active_tab(agent) {
        return None;
    }
    let mode = if agent.pending_approval.is_some() {
        AgentIslandMode::Confirming
    } else {
        AgentIslandMode::from_state(agent.state, agent.needs_user)
    };
    Some((mode, agent.doing().clone()))
}

fn should_configure_glass(configured_dark: Option<bool>, dark: bool) -> bool {
    configured_dark != Some(dark)
}

pub(super) struct AgentIslandWindow {
    browser: WeakEntity<BrowserWindow>,
    browser_window: WindowHandle<BrowserWindow>,
    parent_ref: ParentWindowRef,
    configured_dark: Option<bool>,
    visible: bool,
    /// Visibility, mode, width and page area last given to the window, so a
    /// browser frame that changes none of them moves nothing.
    last_synced: Option<(bool, Option<AgentIslandMode>, f64, [f32; 4])>,
    nudge_until: Option<Instant>,
    nudge_seq: u64,
    _observe: Subscription,
    _observe_release: Subscription,
    _poll: Option<Task<()>>,
}

impl AgentIslandWindow {
    fn new(
        browser: gpui::Entity<BrowserWindow>,
        browser_window: WindowHandle<BrowserWindow>,
        parent_ref: ParentWindowRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dark = is_dark();
        configure_liquid_glass_island(window, ISLAND_CORNER_RADIUS, dark);
        let observe = cx.observe(&browser, |this, _, cx| {
            if this.visible {
                cx.notify();
            }
        });
        let observe_release = cx.observe_release_in(&browser, window, |this, _, window, _| {
            detach_floating_island(window, &this.parent_ref);
            window.remove_window();
        });
        Self {
            browser: browser.downgrade(),
            browser_window,
            parent_ref,
            configured_dark: Some(dark),
            visible: false,
            last_synced: None,
            nudge_until: None,
            nudge_seq: 0,
            _observe: observe,
            _observe_release: observe_release,
            _poll: None,
        }
    }

    fn spawn_poll(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(ISLAND_POLL_INTERVAL).await;
            let keep_going = this
                .update_in(cx, |island, window, cx| island.tick(window, cx))
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        })
    }

    fn ensure_glass_configured(&mut self, window: &Window, dark: bool) {
        if should_configure_glass(self.configured_dark, dark) {
            configure_liquid_glass_island(window, ISLAND_CORNER_RADIUS, dark);
            self.configured_dark = Some(dark);
        }
    }

    fn set_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let changed = self.visible != visible;
        self.visible = visible;
        if visible {
            if self._poll.is_none() {
                self._poll = Some(Self::spawn_poll(window, cx));
            }
        } else {
            self._poll = None;
            self.nudge_until = None;
            if changed {
                // Render one inert frame so any repeating wave animations stop.
                cx.notify();
            }
        }
        changed
    }

    pub(super) fn trigger_nudge(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        self.nudge_until = Some(Instant::now() + NUDGE_DURATION);
        self.nudge_seq = self.nudge_seq.wrapping_add(1);
        cx.notify();
    }

    pub(super) fn is_nudging(&self) -> bool {
        self.nudge_until.is_some_and(|until| Instant::now() < until)
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.visible {
            return false;
        }
        let Some(browser) = self.browser.upgrade() else {
            detach_floating_island(window, &self.parent_ref);
            window.remove_window();
            return false;
        };

        let clicks = {
            let guard = browser.read(cx);
            guard
                .active_space_agent()
                .and_then(|agent| agent.overlay.as_ref())
                .map(|overlay| overlay.take_shield_clicks())
                .unwrap_or(0)
        };
        if clicks > 0 {
            self.trigger_nudge(cx);
            let _ = self.browser_window.update(cx, |this, _, cx| {
                this.show_toast(
                    t(
                        "界面已锁定 · 点击「接管」或按 ESC",
                        "Locked · Click Take Over or press ESC",
                    ),
                    cx,
                );
            });
        }

        if let Some(until) = self.nudge_until {
            if Instant::now() >= until {
                self.nudge_until = None;
                cx.notify();
            }
        }
        true
    }

    fn current_mode(&self, cx: &gpui::App) -> Option<(AgentIslandMode, SharedString)> {
        let browser = self.browser.upgrade()?;
        island_mode_for_browser(browser.read(cx))
    }

    fn pending_summary(&self, cx: &gpui::App) -> Option<SharedString> {
        let browser = self.browser.upgrade()?;
        let guard = browser.read(cx);
        guard
            .active_space_agent()
            .and_then(|agent| agent.pending_approval.as_ref())
            .map(|pending| pending.summary.clone())
    }

    fn active_task_title(&self, cx: &gpui::App) -> Option<SharedString> {
        let browser = self.browser.upgrade()?;
        let guard = browser.read(cx);
        let current_space_id = guard.spaces.get(guard.current)?.id;
        guard
            .active_agent_tasks()
            .into_iter()
            .find(|task| task.space_id == current_space_id)
            .map(|task| task.task_title)
            .filter(|title| !title.trim().is_empty())
            .map(SharedString::from)
    }
}

impl gpui::Render for AgentIslandWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("agent-liquid-glass-island");
        }
        let dark = is_dark();
        self.ensure_glass_configured(window, dark);

        let (mode, doing) = self
            .current_mode(cx)
            .unwrap_or((AgentIslandMode::Working, SharedString::default()));
        let doing = Some(SharedString::from(doing.trim().to_string()))
            .filter(|doing| mode.shows_doing() && !doing.is_empty());
        let nudging = self.is_nudging();

        let text_color = if dark { 0xF8FAFCFF } else { 0x0F172AF0 };
        let muted_color = if dark { 0xCBD5E1A6 } else { 0x334155A6 };
        let outer_tint = if dark { 0xFFFFFF18 } else { 0xFFFFFF4D };
        let outer_border = if nudging {
            with_alpha(AGENT_AURORA_A, 0xCC)
        } else if dark {
            0xFFFFFF4A
        } else {
            0xFFFFFFCC
        };
        let inner_btn_bg = if dark { 0xFFFFFF24 } else { 0x0F172A14 };
        let inner_btn_hover = if dark { 0xFFFFFF38 } else { 0x0F172A22 };
        let inner_btn_border = if dark { 0xFFFFFF38 } else { 0xFFFFFF99 };

        let leading: AnyElement = match mode {
            AgentIslandMode::Working => div()
                .flex_none()
                .size(px(24.))
                .rounded_full()
                .bg(rgba(if dark { 0x38BDF82E } else { 0x0EA5E924 }))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(2.5))
                .child(wave_bar(
                    "island-wave-1",
                    10.0,
                    if dark { 0x38BDF8FF } else { 0x0284C7FF },
                    0.0,
                ))
                .child(wave_bar(
                    "island-wave-2",
                    14.0,
                    if dark { 0x818CF8FF } else { 0x4F46E5FF },
                    0.35,
                ))
                .child(wave_bar(
                    "island-wave-3",
                    8.5,
                    if dark { 0x67E8F9FF } else { 0x0891B2FF },
                    0.65,
                ))
                .into_any_element(),
            AgentIslandMode::TakenOver | AgentIslandMode::NeedsUser => div()
                .flex_none()
                .size(px(24.))
                .rounded_full()
                .bg(rgba(with_alpha(AGENT_WAIT, 0x2E)))
                .flex()
                .items_center()
                .justify_center()
                .child(div().size(px(8.)).rounded_full().bg(rgba(AGENT_WAIT)))
                .into_any_element(),
            AgentIslandMode::Finished => div()
                .flex_none()
                .size(px(24.))
                .rounded_full()
                .bg(rgba(0x34D3992E))
                .flex()
                .items_center()
                .justify_center()
                .child(div().size(px(8.)).rounded_full().bg(rgba(0x34D399FF)))
                .into_any_element(),
            AgentIslandMode::Confirming => div()
                .flex_none()
                .size(px(24.))
                .rounded_full()
                .bg(rgba(with_alpha(AGENT_WAIT, 0x2E)))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("island-confirm-pulse")
                        .size(px(8.))
                        .rounded_full()
                        .bg(rgba(AGENT_WAIT))
                        .with_animation(
                            "island-confirm-pulse",
                            Animation::new(Duration::from_millis(1200))
                                .repeat()
                                .with_easing(gpui::ease_in_out)
                                .with_max_fps(super::PULSE_FPS),
                            |dot, delta| {
                                let pulse = 1. - (2. * delta - 1.).abs();
                                dot.opacity(0.45 + 0.55 * pulse)
                            },
                        ),
                )
                .into_any_element(),
        };

        let browser_window = self.browser_window;
        let title: SharedString = if mode == AgentIslandMode::Confirming {
            self.pending_summary(cx)
                .filter(|summary| !summary.trim().is_empty())
                .unwrap_or_else(|| mode.title().into())
        } else {
            self.active_task_title(cx)
                .unwrap_or_else(|| mode.title().into())
        };

        let trailing: AnyElement = if mode == AgentIslandMode::Confirming {
            let allow_label = t("允许本次", "Allow Once");
            let deny_label = t("拒绝", "Deny");
            let allow_bg = if dark { 0xF59E0B38 } else { 0xF59E0B2E };
            let allow_hover = if dark { 0xF59E0B52 } else { 0xF59E0B44 };
            let allow_border = if dark { 0xFBBF2466 } else { 0xD9770666 };

            let allow_btn = div()
                .id("agent-island-allow")
                .role(Role::Button)
                .aria_label(allow_label)
                .flex_none()
                .h(px(28.))
                .px(px(10.))
                .rounded_full()
                .bg(rgba(allow_bg))
                .border_1()
                .border_color(rgba(allow_border))
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(move |btn| btn.bg(rgba(allow_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        let _ = browser_window.update(cx, |browser, window, cx| {
                            browser.agent_resolve_approval(true, cx);
                            browser.sync_agent_island(window, cx);
                        });
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(text_color))
                        .child(allow_label),
                );

            let deny_btn = div()
                .id("agent-island-deny")
                .role(Role::Button)
                .aria_label(deny_label)
                .flex_none()
                .h(px(28.))
                .px(px(10.))
                .rounded_full()
                .bg(rgba(inner_btn_bg))
                .border_1()
                .border_color(rgba(inner_btn_border))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .hover(move |btn| btn.bg(rgba(inner_btn_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        let _ = browser_window.update(cx, |browser, window, cx| {
                            browser.agent_resolve_approval(false, cx);
                            browser.sync_agent_island(window, cx);
                        });
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(text_color))
                        .child(deny_label),
                )
                .child(div().text_xs().text_color(rgba(muted_color)).child("ESC"));

            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(allow_btn)
                .child(deny_btn)
                .into_any_element()
        } else {
            let button_label = mode.button_label();

            div()
                .id("agent-island-action")
                .role(Role::Button)
                .aria_label(button_label)
                .flex_none()
                .h(px(30.))
                .px(px(12.))
                .rounded_full()
                .bg(rgba(inner_btn_bg))
                .border_1()
                .border_color(rgba(inner_btn_border))
                .flex()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .hover(move |btn| btn.bg(rgba(inner_btn_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        let _ = browser_window.update(cx, |browser, window, cx| match mode {
                            AgentIslandMode::Working => browser.agent_stop(cx),
                            AgentIslandMode::TakenOver | AgentIslandMode::NeedsUser => {
                                browser.agent_resume_with_window(window, cx)
                            }
                            AgentIslandMode::Finished => browser.agent_page_to_person(cx),
                            AgentIslandMode::Confirming => browser.agent_resolve_approval(true, cx),
                        });
                    }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(text_color))
                        .child(button_label),
                )
                .when(mode == AgentIslandMode::Working, |btn| {
                    btn.child(div().text_xs().text_color(rgba(muted_color)).child("ESC"))
                })
                .into_any_element()
        };

        div()
            .id("agent-liquid-glass-island")
            .w_full()
            .h(px(ISLAND_HEIGHT as f32))
            .rounded_full()
            .bg(rgba(outer_tint))
            .border_1()
            .border_color(rgba(outer_border))
            .pl(px(9.))
            .pr(px(6.))
            .py(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(leading)
                    .child(
                        div()
                            .id("agent-island-text")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(if doing.is_some() { 12. } else { 13. }))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(text_color))
                                    .child(title),
                            )
                            .when_some(doing, |text, doing| {
                                text.labelled(doing.clone()).child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .line_height(px(13.))
                                        .text_color(rgba(muted_color))
                                        .child(doing),
                                )
                            }),
                    ),
            )
            .child(trailing)
    }
}

fn wave_bar(id: &'static str, max_height: f32, color: u32, phase_offset: f32) -> AnyElement {
    div()
        .id(id)
        .w(px(2.))
        .h(px(max_height))
        .rounded_full()
        .bg(rgba(color))
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1150))
                .repeat()
                .with_easing(gpui::ease_in_out)
                .with_max_fps(super::MOTION_FPS),
            move |bar, delta| {
                let shifted = (delta + phase_offset).fract();
                let pulse = 1. - (2. * shifted - 1.).abs();
                bar.h(px(4.0 + (max_height - 4.0) * pulse))
                    .opacity(0.68 + 0.32 * pulse)
            },
        )
        .into_any_element()
}

impl BrowserWindow {
    /// Synchronizes the top-center Liquid Glass Dynamic Island child window
    /// with the active Space's agent control state and `self.page_area()`.
    pub(super) fn sync_agent_island(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.parent_window_ref.is_none() {
            self.parent_window_ref = capture_parent_window(window);
        }
        let Some(parent_ref) = self.parent_window_ref.clone() else {
            return;
        };

        let mode =
            island_mode_for_browser(self).map(|(mode, doing)| (mode, mode.width_for(&doing)));
        let area = self.page_area();
        let synced = (
            mode.is_some(),
            mode.map(|(mode, _)| mode),
            mode.map_or(0.0, |(_, width)| width),
            [
                f32::from(area.origin.x),
                f32::from(area.origin.y),
                f32::from(area.size.width),
                f32::from(area.size.height),
            ],
        );

        let Some((_, island_width)) = mode else {
            if let Some(island) = self.agent_island {
                let _ = island.update(cx, |island, island_window, cx| {
                    if island.last_synced == Some(synced) {
                        return;
                    }
                    island.last_synced = Some(synced);
                    if island.set_visible(false, island_window, cx) {
                        sync_floating_island(
                            island_window,
                            &parent_ref,
                            area,
                            AgentIslandMode::Working.width(),
                            ISLAND_HEIGHT,
                            ISLAND_TOP_OFFSET,
                            false,
                            cx,
                        );
                    }
                });
            }
            return;
        };

        if let Some(island) = self.agent_island {
            let _ = island.update(cx, |island, island_window, cx| {
                if island.last_synced == Some(synced) {
                    return;
                }
                island.last_synced = Some(synced);
                island.set_visible(true, island_window, cx);
                island.ensure_glass_configured(island_window, is_dark());
                sync_floating_island(
                    island_window,
                    &parent_ref,
                    area,
                    island_width,
                    ISLAND_HEIGHT,
                    ISLAND_TOP_OFFSET,
                    true,
                    cx,
                );
                cx.notify();
            });
            return;
        }

        if self.agent_island_opening {
            return;
        }
        let Some(browser_window) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let browser = cx.entity();
        let display = window.display(cx);
        let initial_bounds = Bounds {
            origin: gpui::point(px(0.), px(0.)),
            size: size(px(island_width as f32), px(ISLAND_HEIGHT as f32)),
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(initial_bounds)),
            titlebar: None,
            focus: false,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: display.map(|d| d.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        self.agent_island_opening = true;

        cx.defer(move |cx| {
            let opened = cx.open_window(options, |island_window, cx| {
                cx.new(|cx| {
                    AgentIslandWindow::new(
                        browser.clone(),
                        browser_window,
                        parent_ref.clone(),
                        island_window,
                        cx,
                    )
                })
            });
            let _ = browser_window.update(cx, |this, window, cx| {
                this.agent_island_opening = false;
                match opened {
                    Ok(handle) => {
                        if let Some(old) = this.agent_island.replace(handle) {
                            let _ = old.update(cx, |_, w, _| w.remove_window());
                        }
                        this.sync_agent_island(window, cx);
                    }
                    Err(error) => {
                        log::error!("could not open agent liquid glass island: {error}");
                    }
                }
            });
        });
    }

    pub(super) fn is_agent_island_suppressed(&self) -> bool {
        island_suppressed_by_flags(
            self.opening,
            self.onboarding,
            self.spaces_overview,
            self.previews.overview_opening,
            self.space_motion.space_switch.is_some(),
            matches!(self.space_motion.swipe, Some(super::Swipe::Sideways(_))),
            self.space_motion.swipe_release.is_some(),
        )
    }

    pub(super) fn nudge_agent_island(&self, cx: &mut App) {
        if let Some(island) = self.agent_island {
            let _ = island.update(cx, |island, _, cx| island.trigger_nudge(cx));
        }
    }

    pub(super) fn close_agent_island(&mut self, cx: &mut App) {
        self.agent_island_opening = false;
        if let Some(island) = self.agent_island.take() {
            let parent_ref = self.parent_window_ref.clone();
            let _ = island.update(cx, |_, island_window, _| {
                if let Some(parent) = parent_ref.as_ref() {
                    detach_floating_island(island_window, parent);
                }
                island_window.remove_window();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{with_language, UiLanguage};

    #[test]
    fn island_mode_maps_states_and_compact_widths() {
        assert_eq!(
            AgentIslandMode::from_state(AgentState::Working, false),
            AgentIslandMode::Working
        );
        assert_eq!(
            AgentIslandMode::from_state(AgentState::TakenOver, true),
            AgentIslandMode::NeedsUser
        );
        assert_eq!(
            AgentIslandMode::from_state(AgentState::TakenOver, false),
            AgentIslandMode::TakenOver
        );
        assert_eq!(
            AgentIslandMode::from_state(AgentState::Finished, false),
            AgentIslandMode::Finished
        );
        assert_eq!(AgentIslandMode::Working.width(), 268.0);
        assert!(AgentIslandMode::TakenOver.width() < AgentIslandMode::Working.width());
    }

    #[test]
    fn island_labels_switch_between_zh_and_en() {
        with_language(UiLanguage::ZhCn, || {
            assert_eq!(AgentIslandMode::Working.title(), "Agent 正在控制");
            assert_eq!(AgentIslandMode::Working.button_label(), "接管");
            assert_eq!(AgentIslandMode::TakenOver.title(), "已接管");
            assert_eq!(AgentIslandMode::TakenOver.button_label(), "交回 Agent");
        });
        with_language(UiLanguage::En, || {
            assert_eq!(AgentIslandMode::Working.title(), "Agent Controlling");
            assert_eq!(AgentIslandMode::Working.button_label(), "Take Over");
            assert_eq!(AgentIslandMode::TakenOver.title(), "Taken Over");
            assert_eq!(AgentIslandMode::TakenOver.button_label(), "Resume Agent");
        });
    }

    #[test]
    fn glass_configuration_only_runs_on_initial_or_theme_change() {
        assert!(should_configure_glass(None, true));
        assert!(should_configure_glass(None, false));
        assert!(!should_configure_glass(Some(true), true));
        assert!(!should_configure_glass(Some(false), false));
        assert!(should_configure_glass(Some(true), false));
        assert!(should_configure_glass(Some(false), true));
    }

    #[test]
    fn confirming_is_the_widest_island() {
        assert_eq!(AgentIslandMode::Confirming.width(), 340.0);
        assert!(!AgentIslandMode::Confirming.shows_doing());
    }

    #[test]
    fn pending_approval_drop_is_fail_closed() {
        let (tx, mut rx) = futures::channel::oneshot::channel::<bool>();
        let pending = super::super::agent::PendingApproval::new(
            "Navigate to bank.example.com",
            "Blocked domain check",
            tx,
        );
        drop(pending);
        assert_eq!(rx.try_recv(), Ok(Some(false)));
    }

    #[test]
    fn pending_approval_resolve_sends_decision_once() {
        let (tx, mut rx) = futures::channel::oneshot::channel::<bool>();
        let mut pending =
            super::super::agent::PendingApproval::new("Click Submit", "Requires confirmation", tx);
        pending.resolve(true);
        drop(pending);
        assert_eq!(rx.try_recv(), Ok(Some(true)));
    }

    #[test]
    fn island_suppressed_by_flags_hides_during_transitions_and_allows_when_clear() {
        assert!(!island_suppressed_by_flags(
            false, false, false, false, false, false, false
        ));
        for i in 0..7 {
            let mut flags = [false; 7];
            flags[i] = true;
            let [a, b, c, d, e, f, g] = flags;
            assert!(island_suppressed_by_flags(a, b, c, d, e, f, g), "flag {i}");
        }
    }
}
