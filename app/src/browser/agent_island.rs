//! Top-center Apple Liquid Glass Dynamic Island floating control pill for
//! active Agent-controlled Spaces.

use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgba, size, Animation, AnimationExt, AnyElement, App, Bounds, Context,
    FontWeight, MouseButton, Role, Subscription, Task, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use super::{
    agent::{with_alpha, AgentState, AGENT_AURORA_A, AGENT_WAIT},
    BrowserWindow,
};
use crate::{
    i18n::t,
    style::is_dark,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AgentIslandMode {
    Working,
    TakenOver,
    NeedsUser,
    Finished,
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

    pub(super) fn button_label(self) -> &'static str {
        match self {
            Self::Working => t("接管", "Take Over"),
            Self::TakenOver | Self::NeedsUser => t("交回 Agent", "Resume Agent"),
            Self::Finished => t("在我的窗口打开", "Open Here"),
            Self::Confirming => t("允许本次", "Allow Once"),
        }
    }
}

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

pub(super) fn should_show_agent_island(browser: &BrowserWindow) -> bool {
    island_mode_for_browser(browser).is_some()
}

fn island_mode_for_browser(browser: &BrowserWindow) -> Option<AgentIslandMode> {
    if browser.is_agent_island_suppressed() {
        return None;
    }
    let agent = browser.active_space_agent()?;
    if agent.pending_approval.is_some() {
        Some(AgentIslandMode::Confirming)
    } else {
        Some(AgentIslandMode::from_state(agent.state, agent.needs_user))
    }
}

pub(super) struct AgentIslandWindow {
    browser: WeakEntity<BrowserWindow>,
    browser_window: WindowHandle<BrowserWindow>,
    parent_ref: ParentWindowRef,
    last_mode: Option<AgentIslandMode>,
    last_synced_state: Option<(bool, Option<AgentIslandMode>, f64, f64, f64, f64)>,
    nudge_until: Option<Instant>,
    nudge_seq: u64,
    _observe: Subscription,
    _poll: Task<()>,
}

impl AgentIslandWindow {
    fn new(
        browser: gpui::Entity<BrowserWindow>,
        browser_window: WindowHandle<BrowserWindow>,
        parent_ref: ParentWindowRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        configure_liquid_glass_island(window, ISLAND_CORNER_RADIUS, is_dark());
        let observe = cx.observe(&browser, |_, _, cx| cx.notify());
        let poll = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(ISLAND_POLL_INTERVAL).await;
            let keep_going = this
                .update_in(cx, |island, window, cx| island.tick(window, cx))
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        });
        Self {
            browser: browser.downgrade(),
            browser_window,
            parent_ref,
            last_mode: None,
            last_synced_state: None,
            nudge_until: None,
            nudge_seq: 0,
            _observe: observe,
            _poll: poll,
        }
    }

    pub(super) fn trigger_nudge(&mut self, cx: &mut Context<Self>) {
        self.nudge_until = Some(Instant::now() + NUDGE_DURATION);
        self.nudge_seq = self.nudge_seq.wrapping_add(1);
        cx.notify();
    }

    pub(super) fn is_nudging(&self) -> bool {
        self.nudge_until.is_some_and(|until| Instant::now() < until)
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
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

        let mode = self.current_mode(cx);
        if mode != self.last_mode {
            self.last_mode = mode;
            let _ = self
                .browser_window
                .update(cx, |this, window, cx| this.sync_agent_island(window, cx));
        }

        if let Some(until) = self.nudge_until {
            if Instant::now() >= until {
                self.nudge_until = None;
                cx.notify();
            }
        }
        true
    }

    fn current_mode(&self, cx: &gpui::App) -> Option<AgentIslandMode> {
        let browser = self.browser.upgrade()?;
        let guard = browser.read(cx);
        if !should_show_agent_island(guard) {
            return None;
        }
        island_mode_for_browser(guard)
    }

    fn pending_summary(&self, cx: &gpui::App) -> Option<gpui::SharedString> {
        let browser = self.browser.upgrade()?;
        let guard = browser.read(cx);
        guard
            .active_space_agent()
            .and_then(|a| a.pending_approval.as_ref())
            .map(|p| p.summary.clone())
    }
}

impl gpui::Render for AgentIslandWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = is_dark();
        configure_liquid_glass_island(window, ISLAND_CORNER_RADIUS, dark);

        let mode = self.current_mode(cx).unwrap_or(AgentIslandMode::Working);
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
                                .with_easing(gpui::ease_in_out),
                            |dot, delta| {
                                let pulse = 1. - (2. * delta - 1.).abs();
                                dot.opacity(0.45 + 0.55 * pulse)
                            },
                        ),
                )
                .into_any_element(),
        };

        let browser_window = self.browser_window;
        let title_text: gpui::SharedString = if mode == AgentIslandMode::Confirming {
            self.pending_summary(cx)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| mode.title().into())
        } else {
            mode.title().into()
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
                        let _ = browser_window.update(cx, |browser, _, cx| match mode {
                            AgentIslandMode::Working => browser.agent_stop(cx),
                            AgentIslandMode::TakenOver | AgentIslandMode::NeedsUser => {
                                browser.agent_resume(cx)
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
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(text_color))
                            .child(title_text),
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
    pub(super) fn is_agent_island_suppressed(&self) -> bool {
        island_suppressed_by_flags(
            self.opening,
            self.onboarding,
            self.spaces_overview,
            self.overview_opening,
            self.space_switch.is_some(),
            matches!(self.swipe, Some(super::Swipe::Sideways(_))),
            self.swipe_release.is_some(),
        )
    }

    /// Synchronizes the top-center Liquid Glass Dynamic Island child window
    /// with the active Space's agent control state and `self.page_area()`.
    pub(super) fn sync_agent_island(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.parent_window_ref.is_none() {
            self.parent_window_ref = capture_parent_window(window);
        }
        let Some(parent_ref) = self.parent_window_ref.clone() else {
            return;
        };

        let mode = island_mode_for_browser(self);
        let visible = mode.is_some();
        let area = self.page_area();
        let synced_state = (
            visible,
            mode,
            f64::from(f32::from(area.origin.x)),
            f64::from(f32::from(area.origin.y)),
            f64::from(f32::from(area.size.width)),
            f64::from(f32::from(area.size.height)),
        );

        if let Some(island) = self.agent_island {
            let _ = island.update(cx, |island_state, island_window, cx| {
                if island_state.last_synced_state == Some(synced_state) {
                    return;
                }
                island_state.last_synced_state = Some(synced_state);
                if let Some(mode) = mode {
                    configure_liquid_glass_island(island_window, ISLAND_CORNER_RADIUS, is_dark());
                    sync_floating_island(
                        island_window,
                        &parent_ref,
                        area,
                        mode.width(),
                        ISLAND_HEIGHT,
                        ISLAND_TOP_OFFSET,
                        true,
                        cx,
                    );
                    cx.notify();
                } else {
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
            return;
        }

        let Some(mode) = mode else {
            return;
        };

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
            size: size(px(mode.width() as f32), px(ISLAND_HEIGHT as f32)),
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
        assert_eq!(AgentIslandMode::Confirming.width(), 340.0);
        assert!(AgentIslandMode::TakenOver.width() < AgentIslandMode::Working.width());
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
    fn island_suppressed_by_flags_hides_during_transitions_and_allows_when_clear() {
        assert!(!island_suppressed_by_flags(
            false, false, false, false, false, false, false
        ));
        assert!(island_suppressed_by_flags(
            true, false, false, false, false, false, false
        ));
        assert!(island_suppressed_by_flags(
            false, true, false, false, false, false, false
        ));
        assert!(island_suppressed_by_flags(
            false, false, true, false, false, false, false
        ));
        assert!(island_suppressed_by_flags(
            false, false, false, true, false, false, false
        ));
        assert!(island_suppressed_by_flags(
            false, false, false, false, true, false, false
        ));
        assert!(island_suppressed_by_flags(
            false, false, false, false, false, true, false
        ));
        assert!(island_suppressed_by_flags(
            false, false, false, false, false, false, true
        ));
        assert!(island_suppressed_by_flags(
            true, true, true, true, true, true, true
        ));
    }
}
