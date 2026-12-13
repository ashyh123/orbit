//! Top-center Apple Liquid Glass Dynamic Island floating control pill for
//! active Agent-controlled Spaces.

use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgba, size, Animation, AnimationExt, AnyElement, App, Bounds, Context,
    Div, FontWeight, MouseButton, Role, SharedString, Stateful, Subscription, Task, WeakEntity,
    Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions,
};

use super::{
    agent::{with_alpha, AgentState, AGENT_AURORA_A, AGENT_WAIT},
    BrowserWindow,
};
use crate::{
    i18n::{is_zh, t},
    style::{colors, is_dark},
    ui::{flex_center, status_dot, tooltip, Labelled},
    window_chrome::{
        capture_parent_window, configure_liquid_glass_island, detach_floating_island,
        sync_floating_island, ParentWindowRef,
    },
};

pub(super) const ISLAND_HEIGHT: f64 = 36.0;
pub(super) const ISLAND_CORNER_RADIUS: f64 = ISLAND_HEIGHT / 2.;
pub(super) const ISLAND_TOP_OFFSET: f64 = 12.0;
const ISLAND_POLL_INTERVAL: Duration = Duration::from_millis(120);
const NUDGE_DURATION: Duration = Duration::from_millis(380);
/// Suppress transient labels for calls that finish between glances.
const ACTIVITY_DELAY: Duration = Duration::from_millis(180);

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

    /// Keep Take Over in one place across tool calls. Only an explicit
    /// handoff needs extra room for a free-form message.
    fn width_for(self, doing: &str) -> f64 {
        let (zh, en) = match self {
            Self::Working => (198., 276.),
            Self::TakenOver => (162., 216.),
            Self::NeedsUser if !doing.trim().is_empty() => (268., 322.),
            Self::NeedsUser => (182., 210.),
            Self::Finished => (184., 174.),
            Self::Confirming => (368., 404.),
        };
        if is_zh() {
            zh
        } else {
            en
        }
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Working => t("Agent 正在控制", "Agent in control"),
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

#[derive(Default)]
enum ActivityLine {
    #[default]
    Hidden,
    Pending(Instant),
    Visible,
}

impl ActivityLine {
    fn show(&mut self, mode: AgentIslandMode, doing: &str, now: Instant) -> bool {
        let has_detail = !doing.trim().is_empty();
        if mode != AgentIslandMode::Working || !has_detail {
            *self = Self::Hidden;
            return mode == AgentIslandMode::NeedsUser && has_detail;
        }
        match self {
            Self::Hidden => *self = Self::Pending(now + ACTIVITY_DELAY),
            Self::Pending(deadline) if now >= *deadline => *self = Self::Visible,
            _ => {}
        }
        matches!(self, Self::Visible)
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
    if let Some(pending) = &agent.pending_approval {
        return Some((AgentIslandMode::Confirming, pending.summary.clone()));
    }
    Some((
        AgentIslandMode::from_state(agent.state, agent.needs_user),
        agent.doing().clone(),
    ))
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
    activity: ActivityLine,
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
            activity: ActivityLine::default(),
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
            self.activity = ActivityLine::Hidden;
            if changed {
                // Render one inert frame so any repeating animation stops.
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

        if matches!(self.activity, ActivityLine::Pending(deadline) if Instant::now() >= deadline) {
            cx.notify();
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
}

fn status_mark(mode: AgentIslandMode, active: bool) -> AnyElement {
    let color = match mode {
        AgentIslandMode::Working => colors().accent,
        AgentIslandMode::TakenOver => colors().text_dim,
        AgentIslandMode::NeedsUser | AgentIslandMode::Confirming => AGENT_WAIT,
        AgentIslandMode::Finished => 0x20b27aff,
    };
    let dot = status_dot(6., color);
    if active || mode == AgentIslandMode::Confirming {
        dot.with_animation(
            "island-activity",
            Animation::new(Duration::from_millis(1800))
                .repeat()
                .with_easing(gpui::bounce(gpui::ease_in_out))
                .with_max_fps(super::PULSE_FPS),
            |dot, delta| dot.opacity(1. - 0.45 * delta),
        )
        .into_any_element()
    } else {
        dot.into_any_element()
    }
}

fn island_button(id: &'static str, label: &'static str, escape: bool) -> Stateful<Div> {
    let accent = colors().accent;
    flex_center()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .when(escape, |button| {
            button.tooltip(tooltip(format!("{label} (Esc)")))
        })
        .flex_none()
        .h(px(28.))
        .px(px(10.))
        .rounded_full()
        .cursor_pointer()
        .hover(move |s| s.bg(rgba(with_alpha(accent, 0x16))))
        .active(move |s| s.bg(rgba(with_alpha(accent, 0x28))))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(accent))
        .whitespace_nowrap()
        .child(label)
}

impl AgentIslandWindow {
    fn controls(&self, mode: AgentIslandMode, cx: &mut Context<Self>) -> AnyElement {
        let browser_window = self.browser_window;
        if mode == AgentIslandMode::Confirming {
            let resolve = |allow| {
                cx.listener(move |_: &mut Self, _: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let _ = browser_window.update(cx, |browser, window, cx| {
                        browser.agent_resolve_approval(allow, cx);
                        browser.sync_agent_island(window, cx);
                    });
                })
            };
            return flex_center()
                .flex_none()
                .gap(px(2.))
                .child(
                    island_button("agent-island-allow", mode.button_label(), false)
                        .on_mouse_down(MouseButton::Left, resolve(true)),
                )
                .child(
                    island_button("agent-island-deny", t("拒绝", "Deny"), true)
                        .text_color(rgba(colors().text))
                        .on_mouse_down(MouseButton::Left, resolve(false)),
                )
                .into_any_element();
        }

        island_button(
            "agent-island-action",
            mode.button_label(),
            mode == AgentIslandMode::Working,
        )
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
                    AgentIslandMode::Confirming => unreachable!(),
                });
            }),
        )
        .into_any_element()
    }
}

impl gpui::Render for AgentIslandWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().id("agent-liquid-glass-island");
        if !self.visible {
            return root;
        }
        let Some((mode, line)) = self.current_mode(cx) else {
            return root;
        };
        let dark = is_dark();
        self.ensure_glass_configured(window, dark);

        let detail = self.activity.show(mode, &line, Instant::now());
        let working = mode == AgentIslandMode::Working && detail;
        let summary = mode == AgentIslandMode::Confirming && !line.trim().is_empty();
        let title: SharedString = if working {
            if is_zh() {
                format!("Agent {line}").into()
            } else {
                format!("Agent · {line}").into()
            }
        } else if detail {
            format!("{} · {line}", mode.title()).into()
        } else if summary {
            line.clone()
        } else {
            mode.title().into()
        };
        let text = div()
            .id("agent-island-text")
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(12.))
            .line_height(px(16.))
            .text_color(rgba(colors().text))
            .when(detail || summary, |text| text.labelled(title.clone()))
            .child(title);

        // AppKit supplies the blur, edge highlights and the window shadow.
        let (wash, divider) = if dark {
            (0x12131678, 0xffffff35)
        } else {
            (0xffffff52, 0x15182126)
        };
        root.size_full()
            .rounded_full()
            .bg(rgba(wash))
            .border_1()
            .border_color(rgba(if self.is_nudging() { AGENT_AURORA_A } else { 0 }))
            .pl(px(13.))
            .pr(px(3.))
            .flex()
            .items_center()
            .child(status_mark(mode, working))
            .child(text.ml(px(8.)))
            .child(
                div()
                    .flex_none()
                    .w(px(1.))
                    .h(px(12.))
                    .mr(px(3.))
                    .bg(rgba(divider)),
            )
            .child(self.controls(mode, cx))
    }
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
                            AgentIslandMode::Working.width_for(""),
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
            self.overview_opening,
            self.space_switch.is_some(),
            matches!(self.swipe, Some(super::Swipe::Sideways(_))),
            self.swipe_release.is_some(),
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
    fn island_mode_maps_states() {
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
            assert_eq!(AgentIslandMode::Working.title(), "Agent in control");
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
    fn take_over_stays_put_across_calls_and_handoffs_have_room_for_a_reason() {
        use AgentIslandMode::*;
        for lang in [UiLanguage::ZhCn, UiLanguage::En] {
            with_language(lang, || {
                let width = Working.width_for("");
                assert_eq!(width, Working.width_for("Reading the page"));
                assert!(TakenOver.width_for("") < width);
                let handoff = NeedsUser.width_for("Please sign in");
                assert!(handoff > NeedsUser.width_for("  "));
                assert!(Confirming.width_for("") > handoff);
            });
        }
    }

    #[test]
    fn activity_waits_out_fast_calls_but_handoff_reasons_show_immediately() {
        use AgentIslandMode::*;
        let mut line = ActivityLine::default();
        let start = Instant::now();
        let later = start + ACTIVITY_DELAY;
        assert!(!line.show(Working, "Reading", start));
        assert!(!line.show(Working, "", start));
        assert!(!line.show(Working, "Opening", later));
        assert!(line.show(Working, "Opening", later + ACTIVITY_DELAY));
        assert!(!line.show(TakenOver, "Opening", later + ACTIVITY_DELAY));
        assert!(line.show(NeedsUser, "Please sign in", later + ACTIVITY_DELAY));
        assert!(!line.show(NeedsUser, "  ", later + ACTIVITY_DELAY));
        assert!(!line.show(Confirming, "Click Submit", later + ACTIVITY_DELAY));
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
