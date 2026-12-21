//! The top-right Browser Hub popover: a unified control center for profile
//! & Space switching, live/recent downloads, page quick controls, common
//! destinations, and local BYO-Agent bridge status.
//!
//! Rendered as a transparent `WindowKind::PopUp` laid over the browser window
//! (like `site_info`), because GPUI cannot draw over CEF's windowed NSView.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    canvas, div, prelude::*, px, rgb, rgba, AnyElement, App, Bounds, Context, Div, ElementId,
    EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Pixels, Role, ScrollHandle,
    SharedString, Stateful, Subscription, Task, WeakEntity, Window,
};
use gpui_cef::{DownloadAction, DownloadState, Zoom};
use orbit_core::task_history::{
    format_duration, format_relative_age, TaskRunRecord, TaskRunStatus,
};

use super::{
    agent::{self, AGENT_AURORA_A, AGENT_WAIT},
    close_overlay, toolbar_popup_top, BrowserWindow, TOOLBAR_RIGHT_INSET,
};
use crate::{
    agent::audit::{self, ActivityEntry},
    downloads::{Downloads, Item as DownloadItem},
    i18n::{t, tf},
    settings,
    style::*,
};

const HUB_WIDTH: f32 = 344.;
const ROW_HEIGHT: f32 = 36.;
const HUB_RECENT_DOWNLOAD_LIMIT: usize = 10;
const HUB_TASK_HISTORY_LIMIT: usize = 10;
const HUB_ACTIVITY_LIMIT: usize = 200;
const HUB_ACTIVITY_POLL_INTERVAL: Duration = Duration::from_millis(500);
const TOGGLE_DEBOUNCE: Duration = Duration::from_millis(220);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum HubTab {
    #[default]
    Overview,
    Spaces,
    Agents,
    Downloads,
    Tools,
}

impl HubTab {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => t("设置及更多", "Settings and More"),
            Self::Spaces => t("空间", "Spaces"),
            Self::Agents => t("Agent 活动", "Agent Activity"),
            Self::Downloads => t("下载", "Downloads"),
            Self::Tools => t("更多工具", "More Tools"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum ActivityFilter {
    #[default]
    All,
    Errors,
    CurrentSpace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HubAction {
    SwitchSpace(usize),
    EditCurrentSpace,
    NewSpace,
    OpenSpacesOverview,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleSpaceAdblock,
    ToggleSplitView,
    StartReaderMode,
    OpenSiteInfo,
    FindInPage,
    PinContextForAgent,
    OpenHistory,
    OpenDownloadsPage,
    OpenPasswords,
    ManageExtensions,
    OpenImport,
    NewTab,
    NewWindow,
    NewPrivateWindow,
    ToggleAgentsQuiet,
    OpenAgentsSettings,
    ToggleAgentPause(u64),
    ToggleAgentPip(u64),
    StopAgentSpace(u64),
    JumpToAgentSpace(u64),
    OpenTaskUrl(String),
    ClearTaskHistory,
    ClearAgentActivity,
    ToggleSidebar,
    OpenDevTools,
    OpenSettings,
    ControlDownload(u64, DownloadAction),
    RevealDownload(u64),
    ClearFinishedDownloads,
}

pub(super) enum HubEvent {
    Dismissed { deactivated: bool },
    Action { action: HubAction, close: bool },
}

/// Computes the maximum height of the floating hub panel so it stays inside
/// the browser window even at Orbit's minimum `720×480` size.
fn hub_panel_max_height(window_height: f32, top_tabs: bool) -> f32 {
    (window_height - toolbar_popup_top(top_tabs) - 16.).clamp(0., 640.)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HubPanelLayout {
    x: f32,
    y: f32,
    width: f32,
    max_height: f32,
}

/// Anchors the Browser Hub popover directly beneath `#browser-hub-button`,
/// right-aligned to the trigger and clamped within viewport margins. Falls back
/// to the top-right default when no valid anchor bounds are available.
fn compute_hub_panel_layout(
    anchor: Option<Bounds<Pixels>>,
    viewport_width: f32,
    viewport_height: f32,
    top_tabs: bool,
) -> HubPanelLayout {
    let margin = 8.;
    let width = HUB_WIDTH.min((viewport_width - margin * 2.).max(160.));
    let (x, y, max_height) = match anchor {
        Some(bounds) if f32::from(bounds.size.width) > 0. && f32::from(bounds.size.height) > 0. => {
            let right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
            let bottom = f32::from(bounds.origin.y) + f32::from(bounds.size.height);
            let x = (right - width).clamp(margin, (viewport_width - width - margin).max(margin));
            let y = (bottom + 4.).max(toolbar_popup_top(top_tabs));
            let max_height = (viewport_height - y - 16.).clamp(0., 640.);
            (x, y, max_height)
        }
        _ => (
            (viewport_width - width - TOOLBAR_RIGHT_INSET).max(margin),
            toolbar_popup_top(top_tabs),
            hub_panel_max_height(viewport_height, top_tabs),
        ),
    };
    HubPanelLayout {
        x,
        y,
        width,
        max_height,
    }
}

/// Formats a CEF zoom factor (e.g. `1.0`, `1.25`) as a percentage label.
pub(super) fn format_zoom_percent(factor: f64) -> String {
    let pct = (factor * 100.).round().clamp(25., 500.) as i32;
    format!("{pct}%")
}

/// Routes `Config` in Agent Bridge to the dedicated `agents` settings tab
/// when agents are enabled, falling back to `experimental` when disabled.
pub(super) fn agents_settings_tab(agents_enabled: bool) -> &'static str {
    if agents_enabled {
        "agents"
    } else {
        "experimental"
    }
}

/// The adjacent Spaces button owns handoff alerts. Reserve this dot for
/// downloads and unread deliveries.
pub(super) fn hub_button_badge_color(
    active_downloads: usize,
    has_delivered_unread: bool,
    accent: u32,
) -> Option<u32> {
    if active_downloads > 0 {
        Some(accent)
    } else if has_delivered_unread {
        Some(AGENT_AURORA_A)
    } else {
        None
    }
}

/// Formats tool call latency in milliseconds into a compact label.
pub(super) fn format_latency_ms(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.)
    } else {
        format!("{ms}ms")
    }
}

/// Formats `ts_ms` relative to `now_ms` (e.g. `now`, `12s`, `3m`, `1h`).
pub(super) fn format_relative_time_ms(ts_ms: u64, now_ms: u64) -> String {
    if ts_ms == 0 || now_ms <= ts_ms {
        return t("刚刚", "now").to_string();
    }
    let secs = (now_ms - ts_ms) / 1000;
    if secs < 2 {
        t("刚刚", "now").to_string()
    } else if secs < 60 {
        tf(|| format!("{secs}秒"), || format!("{secs}s"))
    } else if secs < 3600 {
        tf(
            || format!("{}分钟", secs / 60),
            || format!("{}m", secs / 60),
        )
    } else {
        tf(
            || format!("{}小时", secs / 3600),
            || format!("{}h", secs / 3600),
        )
    }
}

/// Filters recent activity entries according to `filter` and the current space label.
pub(super) fn filter_activity_entries(
    entries: Vec<ActivityEntry>,
    filter: ActivityFilter,
    current_space_labels: &[&str],
) -> Vec<ActivityEntry> {
    match filter {
        ActivityFilter::All => entries,
        ActivityFilter::Errors => entries.into_iter().filter(|e| !e.ok).collect(),
        ActivityFilter::CurrentSpace => entries
            .into_iter()
            .filter(|e| {
                e.space
                    .as_deref()
                    .is_some_and(|space| current_space_labels.contains(&space))
            })
            .collect(),
    }
}

/// Allows opening only `http://` or `https://` links from persisted task history.
fn is_safe_task_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|head| head.eq_ignore_ascii_case("https://"))
}

fn task_status_meta(status: &TaskRunStatus) -> (&'static str, u32) {
    match status {
        TaskRunStatus::Completed => (t("已完成", "Completed"), AGENT_AURORA_A),
        TaskRunStatus::Delivered => (t("已交付", "Delivered"), AGENT_AURORA_A),
        TaskRunStatus::Stopped => (t("已停止", "Stopped"), AGENT_WAIT),
        TaskRunStatus::Failed => (t("失败", "Failed"), AGENT_WAIT),
    }
}

fn task_history_step_label(step_count: u32, step_total: Option<u32>) -> Option<String> {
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

#[derive(Clone)]
struct HubAgentSpaceSummary {
    space_index: usize,
    space_id: u64,
    space_name: String,
    task_title: String,
    agent_name: String,
    live_step: String,
    state_label: &'static str,
    state_color: u32,
    paused: bool,
    needs_attention: bool,
    finished: bool,
    step_count: u32,
    step_total: Option<u32>,
    tab_count: usize,
}

#[derive(Clone)]
struct HubSpaceSummary {
    index: usize,
    id: u64,
    name: String,
    profile_label: String,
    tab_count: usize,
    sleeping_count: usize,
    is_active: bool,
    delivered_unread: bool,
    has_agent: bool,
    needs_attention: bool,
    accent: u32,
}

struct HubSnapshot {
    is_private: bool,
    current_space_name: String,
    current_space_accent: u32,
    zoom_percent: String,
    has_page: bool,
    can_reader: bool,
    page_insecure: bool,
    adblock_enabled: bool,
    adblock_blocked: u64,
    split_active: bool,
    sidebar_open: bool,
    pinned_for_agents: bool,
    spaces: Vec<HubSpaceSummary>,
    active_agents: Vec<HubAgentSpaceSummary>,
    current_space_audit_label: String,
    agents_enabled: bool,
    agents_quiet: bool,
}

impl HubSnapshot {
    fn from_window(browser: &BrowserWindow, cx: &App) -> Self {
        let is_private = browser.is_private();
        let active_space = browser.space();
        let current_space_name = if active_space.name.trim().is_empty() {
            t("未命名", "Untitled").to_string()
        } else {
            active_space.name.clone()
        };
        let current_space_accent = active_space.theme.accent();

        let zoom_factor = browser
            .active_webview()
            .map(|w| w.read(cx).zoom_factor())
            .unwrap_or(1.0);
        let active_url = browser.active_tab().map(|t| t.url(cx)).unwrap_or_default();
        let has_page = !active_url.is_empty() && !super::is_new_tab_url(&active_url);
        let can_reader = !is_private
            && (active_url.starts_with("https://") || active_url.starts_with("http://"));
        let page_insecure = browser
            .active_webview()
            .and_then(|w| w.read(cx).page_security())
            .is_some_and(|s| s.certificate_errors || s.insecure_content)
            || active_url.starts_with("http://");

        let (adblock_enabled, adblock_blocked) = browser.space_adblock_state(active_space.id, cx);
        let split_active = browser.active_pane_count() > 1;
        let pinned_for_agents = browser
            .active_tab()
            .is_some_and(|tab| crate::agent::pinned_context::is_pinned(tab.id, cx));

        let mut active_agents = Vec::new();
        let all_space_names = crate::browser::space_names(cx);
        let current_space_audit_label = all_space_names
            .iter()
            .find(|(sid, _)| *sid == active_space.id)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| format!("space:{}", active_space.id));

        let spaces: Vec<HubSpaceSummary> = browser
            .spaces
            .iter()
            .enumerate()
            .map(|(index, space)| {
                let has_agent = space.control.is_some();
                let space_name = if space.name.trim().is_empty() {
                    t("未命名", "Untitled").to_string()
                } else {
                    space.name.clone()
                };
                let tab_count = space.tabs.len() + space.favorites.len();
                if let Some(control) = space.control.as_ref() {
                    let (agent_name, state_label, state_color, paused, _) =
                        control.mark.hub_summary();
                    let needs_attention = control.needs_attention();
                    let finished = state_label == "Finished" || state_label == "已完成";
                    let task_title = control
                        .task_title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| space_name.clone());
                    let doing = control.mark.doing().trim();
                    let live_step = if !doing.is_empty() {
                        doing.to_string()
                    } else {
                        control.last_step.trim().to_string()
                    };
                    active_agents.push(HubAgentSpaceSummary {
                        space_index: index,
                        space_id: space.id,
                        space_name: space_name.clone(),
                        task_title,
                        agent_name,
                        live_step,
                        state_label,
                        state_color,
                        paused,
                        needs_attention,
                        finished,
                        step_count: control.step_count,
                        step_total: control.step_total,
                        tab_count,
                    });
                }
                let needs_attention = space.control.as_ref().is_some_and(|c| c.needs_attention());
                let sleeping_count = space.tabs.iter().filter(|t| t.webview.is_none()).count();
                HubSpaceSummary {
                    index,
                    id: space.id,
                    name: space_name,
                    profile_label: space.profile.clone().unwrap_or_else(|| "Main".to_string()),
                    tab_count,
                    sleeping_count,
                    is_active: index == browser.current,
                    delivered_unread: space.delivered_unread,
                    has_agent,
                    needs_attention,
                    accent: space.theme.accent(),
                }
            })
            .collect();

        active_agents.sort_by_key(|agent| {
            let priority = if agent.needs_attention {
                0
            } else if !agent.finished && !agent.paused {
                1
            } else if !agent.finished {
                2
            } else {
                3
            };
            (priority, agent.space_index)
        });

        let cfg = settings::current();
        Self {
            is_private,
            current_space_name,
            current_space_accent,
            zoom_percent: format_zoom_percent(zoom_factor),
            has_page,
            can_reader,
            page_insecure,
            adblock_enabled,
            adblock_blocked,
            split_active,
            sidebar_open: browser.sidebar.show_sidebar,
            pinned_for_agents,
            spaces,
            active_agents,
            current_space_audit_label,
            agents_enabled: cfg.agents,
            agents_quiet: cfg.agents_quiet,
        }
    }
}

pub(super) struct BrowserHub {
    browser: WeakEntity<BrowserWindow>,
    initial_snap: Option<HubSnapshot>,
    anchor_bounds: Option<Bounds<Pixels>>,
    active_tab: HubTab,
    back_stack: Vec<HubTab>,
    scroll: ScrollHandle,
    row_focus: Vec<FocusHandle>,
    activity_filter: ActivityFilter,
    last_activity_seq: u64,
    _poll_task: Option<Task<()>>,
    focus: FocusHandle,
    done: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HubEvent> for BrowserHub {}

/// Direct scroll children, including separators and rows with several controls.
#[derive(Default)]
struct MenuRows(Vec<AnyElement>);

impl FluentBuilder for MenuRows {}

impl ParentElement for MenuRows {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.0.extend(elements);
    }
}

struct ActionRowSpec {
    id: &'static str,
    icon: AnyElement,
    label: SharedString,
    right: Option<AnyElement>,
    enabled: bool,
    action: HubAction,
    close: bool,
}

impl ActionRowSpec {
    fn command(
        id: &'static str,
        icon: &'static str,
        label: &'static str,
        action: HubAction,
    ) -> Self {
        Self {
            id,
            icon: menu_icon(icon),
            label: label.into(),
            right: None,
            enabled: true,
            action,
            close: true,
        }
    }

    fn shortcut(mut self, keys: &'static str) -> Self {
        self.right = Some(shortcut_label(keys));
        self
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

impl BrowserHub {
    fn new(
        browser: gpui::Entity<BrowserWindow>,
        initial_tab: HubTab,
        initial_snap: HubSnapshot,
        anchor_bounds: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let downloads = Downloads::global(cx);
        let sub_downloads = cx.observe(&downloads, |_, _, cx| cx.notify());
        let sub_browser = cx.observe(&browser, |_, _, cx| cx.notify());
        let mut hub = Self {
            browser: browser.downgrade(),
            initial_snap: Some(initial_snap),
            anchor_bounds,
            active_tab: initial_tab,
            back_stack: Vec::new(),
            scroll: ScrollHandle::new(),
            row_focus: Vec::new(),
            activity_filter: ActivityFilter::All,
            last_activity_seq: audit::activity_seq(),
            _poll_task: None,
            focus: cx.focus_handle(),
            done: false,
            _subscriptions: vec![sub_downloads, sub_browser],
        };
        hub.sync_activity_polling(cx);
        hub
    }

    fn sync_activity_polling(&mut self, cx: &mut Context<Self>) {
        if self.active_tab != HubTab::Agents {
            self._poll_task = None;
            return;
        }
        if self._poll_task.is_some() {
            return;
        }
        self.last_activity_seq = audit::activity_seq();
        let task = cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(HUB_ACTIVITY_POLL_INTERVAL)
                .await;
            let seq = audit::activity_seq();
            let keep_going = this
                .update(cx, |this, cx| {
                    if this.active_tab != HubTab::Agents {
                        this._poll_task = None;
                        return false;
                    }
                    if seq != this.last_activity_seq {
                        this.last_activity_seq = seq;
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        });
        self._poll_task = Some(task);
    }

    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let sub = crate::ui::dismiss_on_deactivate(
            window,
            cx,
            |_| true,
            |this, cx| {
                if !std::mem::replace(&mut this.done, true) {
                    cx.emit(HubEvent::Dismissed { deactivated: true });
                }
            },
        );
        self._subscriptions.push(sub);
    }

    fn finish(&mut self, deactivated: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.done, true) {
            cx.emit(HubEvent::Dismissed { deactivated });
        }
    }

    fn trigger(
        &mut self,
        action: HubAction,
        close: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if close {
            if !std::mem::replace(&mut self.done, true) {
                cx.emit(HubEvent::Action {
                    action,
                    close: true,
                });
            }
        } else {
            cx.emit(HubEvent::Action {
                action,
                close: false,
            });
        }
    }

    fn navigate_to(&mut self, tab: HubTab, window: &mut Window, cx: &mut Context<Self>) {
        self.back_stack.push(self.active_tab);
        self.show_tab(tab, window, cx);
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.back_stack.pop().unwrap_or_default();
        self.show_tab(tab, window, cx);
    }

    fn show_tab(&mut self, tab: HubTab, window: &mut Window, cx: &mut Context<Self>) {
        self.active_tab = tab;
        self.scroll = ScrollHandle::new();
        self.sync_activity_polling(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn subview_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("hub-subview-back")
            .role(Role::Button)
            .aria_label(t("返回上一级", "Go Back"))
            .tab_index(0)
            .focus_visible(|s| s.bg(rgba(colors().glass_active)))
            .h(px(ROW_HEIGHT))
            .flex_shrink_0()
            .px(px(10.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
            .child(menu_icon("chevron-left"))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.active_tab.title()),
            )
    }

    fn action_row(&self, spec: ActionRowSpec, cx: &mut Context<Self>) -> AnyElement {
        let row = menu_row(spec.id, spec.icon, spec.label, spec.right, spec.enabled);
        if spec.enabled {
            let action = spec.action;
            let close = spec.close;
            row.on_click(cx.listener(move |this, _, window, cx| {
                this.trigger(action.clone(), close, window, cx);
            }))
            .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    fn submenu(
        &self,
        id: &'static str,
        icon_name: &'static str,
        tab: HubTab,
        detail: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let right = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(rgba(colors().text_dim))
            .children(detail)
            .child(chevron_right());
        menu_row(
            id,
            menu_icon(icon_name),
            tab.title(),
            Some(right.into_any_element()),
            true,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.navigate_to(tab, window, cx)))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "right" && !event.keystroke.modifiers.modified() {
                this.navigate_to(tab, window, cx);
                cx.stop_propagation();
            }
        }))
    }

    fn zoom_row(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let control = |id, label, action: HubAction, cx: &mut Context<Self>| {
            icon_btn(id, 28., 7., label, snap.has_page).when(snap.has_page, |btn| {
                btn.tab_index(0)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.trigger(action.clone(), false, window, cx);
                    }))
            })
        };
        let controls = div()
            .flex()
            .items_center()
            .p(px(2.))
            .rounded(px(9.))
            .bg(rgba(rail_bg()))
            .child(
                control(
                    "hub-zoom-out",
                    t("缩小", "Zoom Out"),
                    HubAction::ZoomOut,
                    cx,
                )
                .child(icon("minus", rgba(colors().text))),
            )
            .child(
                control(
                    "hub-zoom-reset",
                    t("重置缩放", "Reset Zoom"),
                    HubAction::ZoomReset,
                    cx,
                )
                .aria_value(snap.zoom_percent.clone())
                .w(px(58.))
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .child(snap.zoom_percent.clone()),
            )
            .child(
                control("hub-zoom-in", t("放大", "Zoom In"), HubAction::ZoomIn, cx)
                    .child(icon("plus", rgba(colors().text))),
            );

        row_layout(
            "hub-zoom",
            menu_icon("zoom-in"),
            t("缩放", "Zoom"),
            Some(controls.into_any_element()),
            true,
        )
        .role(Role::Group)
        .h(px(44.))
    }

    fn adblock_row(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = snap.adblock_enabled;
        let count = snap.adblock_blocked;
        let status = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .when(enabled && count > 0, |row| {
                row.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(colors().text_dim))
                        .child(tf(
                            || format!("已拦截 {count} 项"),
                            || format!("{count} blocked"),
                        )),
                )
            })
            .child(
                div()
                    .w(px(32.))
                    .h(px(18.))
                    .rounded_full()
                    .p(px(2.))
                    .flex()
                    .when(enabled, |el| el.justify_end())
                    .bg(rgba(if enabled {
                        colors().accent
                    } else {
                        colors().text_faint
                    }))
                    .child(crate::ui::status_dot(
                        14.,
                        if enabled {
                            colors().on_accent
                        } else {
                            0xffffffff
                        },
                    )),
            );
        menu_row(
            "hub-adblock-toggle",
            menu_icon("shield"),
            t("在此空间拦截广告", "Block Ads in This Space"),
            Some(status.into_any_element()),
            true,
        )
        .role(Role::Switch)
        .aria_toggled(enabled.into())
        .on_click(cx.listener(|this, _, window, cx| {
            this.trigger(HubAction::ToggleSpaceAdblock, false, window, cx);
        }))
    }

    fn agents_row(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let count = snap.active_agents.len();
        let detail = if snap.spaces.iter().any(|space| space.needs_attention) {
            Some(div().child(t("需要确认", "Needs you")).into_any_element())
        } else if count > 0 {
            Some(
                div()
                    .child(tf(
                        || format!("{count} 个活跃"),
                        || format!("{count} active"),
                    ))
                    .into_any_element(),
            )
        } else {
            None
        };
        self.submenu(
            "hub-nav-agents",
            "code-circle-2",
            HubTab::Agents,
            detail,
            cx,
        )
    }

    fn render_root_menu(
        &self,
        snap: &HubSnapshot,
        active_downloads: usize,
        cx: &mut Context<Self>,
    ) -> MenuRows {
        let space = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .when(!snap.is_private, |el| {
                el.child(crate::ui::status_dot(
                    8.,
                    crate::ui::rgb_to_rgba(snap.current_space_accent),
                ))
            })
            .child(
                div()
                    .max_w(px(148.))
                    .truncate()
                    .child(snap.current_space_name.clone()),
            )
            .when(snap.spaces.iter().any(|s| s.delivered_unread), |el| {
                el.child(crate::ui::status_dot(6., AGENT_AURORA_A))
            });
        let downloads = (active_downloads > 0).then(|| {
            div()
                .child(tf(
                    || format!("{active_downloads} 个进行中"),
                    || format!("{active_downloads} active"),
                ))
                .into_any_element()
        });

        MenuRows::default()
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-new-tab",
                        "plus",
                        t("新建标签页", "New Tab"),
                        HubAction::NewTab,
                    )
                    .shortcut("⌘T"),
                    cx,
                ),
            )
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-new-window",
                        "window",
                        t("新建窗口", "New Window"),
                        HubAction::NewWindow,
                    )
                    .shortcut("⌘N"),
                    cx,
                ),
            )
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-quick-private",
                        "eye-off",
                        t("新建无痕窗口", "New Private Window"),
                        HubAction::NewPrivateWindow,
                    )
                    .shortcut("⇧⌘N"),
                    cx,
                ),
            )
            .child(hub_separator())
            .child(self.submenu(
                "hub-nav-spaces",
                "layout-grid",
                HubTab::Spaces,
                Some(space.into_any_element()),
                cx,
            ))
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-quick-history",
                        "history",
                        t("历史记录", "History"),
                        HubAction::OpenHistory,
                    )
                    .shortcut("⌘Y"),
                    cx,
                ),
            )
            .child(self.submenu(
                "hub-nav-downloads",
                "download",
                HubTab::Downloads,
                downloads,
                cx,
            ))
            .when(!snap.is_private, |col| {
                col.child(self.action_row(
                    ActionRowSpec::command(
                        "hub-quick-extensions",
                        "puzzle",
                        t("管理扩展程序", "Manage Extensions"),
                        HubAction::ManageExtensions,
                    ),
                    cx,
                ))
            })
            .child(hub_separator())
            .child(self.zoom_row(snap, cx))
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-find-in-page",
                        "search",
                        t("在页面中查找", "Find in Page"),
                        HubAction::FindInPage,
                    )
                    .shortcut("⌘F")
                    .enabled(snap.has_page),
                    cx,
                ),
            )
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-reader-mode",
                        "book",
                        t("阅读模式", "Reader Mode"),
                        HubAction::StartReaderMode,
                    )
                    .enabled(snap.can_reader),
                    cx,
                ),
            )
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-split-view",
                        "layout-columns",
                        if snap.split_active {
                            t("退出分屏", "Exit Split View")
                        } else {
                            t("分屏视图", "Split View")
                        },
                        HubAction::ToggleSplitView,
                    )
                    .shortcut("⌃⇧S")
                    .enabled(snap.has_page || snap.split_active),
                    cx,
                ),
            )
            .child(self.adblock_row(snap, cx))
            .when(!snap.active_agents.is_empty(), |col| {
                col.child(self.agents_row(snap, cx))
            })
    }

    fn root_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .child(
                hub_separator().when(self.scroll.max_offset().y > px(0.), |line| line.opacity(0.)),
            )
            .child(self.submenu(
                "hub-nav-tools",
                "adjustments-horizontal",
                HubTab::Tools,
                None,
                cx,
            ))
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-footer-settings",
                        "settings",
                        t("设置", "Settings"),
                        HubAction::OpenSettings,
                    )
                    .shortcut("⌘,"),
                    cx,
                ),
            )
    }

    fn render_spaces_view(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> MenuRows {
        MenuRows::default()
            .children(
                snap.spaces
                    .iter()
                    .map(|space| self.render_space_row(space, cx)),
            )
            .child(hub_separator())
            .when(!snap.is_private, |col| {
                col.child(self.action_row(
                    ActionRowSpec::command(
                        "hub-new-space",
                        "plus",
                        t("新建空间", "New Space"),
                        HubAction::NewSpace,
                    ),
                    cx,
                ))
                .child(self.action_row(
                    ActionRowSpec::command(
                        "hub-edit-space",
                        "pencil",
                        t("编辑当前空间", "Edit Current Space"),
                        HubAction::EditCurrentSpace,
                    ),
                    cx,
                ))
            })
            .child(self.action_row(
                ActionRowSpec::command(
                    "hub-all-overview",
                    "layout-grid",
                    t("空间概览", "Spaces Overview"),
                    HubAction::OpenSpacesOverview,
                ),
                cx,
            ))
    }

    fn render_tools_view(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> MenuRows {
        let site_icon = if snap.page_insecure {
            icon("alert-triangle", rgba(AGENT_WAIT))
        } else {
            icon("lock", rgba(colors().text_dim))
        };
        let sidebar_icon = if snap.sidebar_open {
            "layout-sidebar-left-collapse"
        } else {
            "layout-sidebar-left-expand"
        };
        let sidebar_label = if snap.sidebar_open {
            t("隐藏边栏", "Hide Sidebar")
        } else {
            t("显示边栏", "Show Sidebar")
        };

        MenuRows::default()
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-quick-passwords",
                        "key",
                        t("密码", "Passwords"),
                        HubAction::OpenPasswords,
                    )
                    .enabled(!snap.is_private),
                    cx,
                ),
            )
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-site-info",
                    icon: site_icon.into_any_element(),
                    label: t("网站信息", "Site Info").into(),
                    right: None,
                    enabled: snap.has_page,
                    action: HubAction::OpenSiteInfo,
                    close: true,
                },
                cx,
            ))
            .child(self.action_row(
                ActionRowSpec::command(
                    "hub-quick-import",
                    "external-link",
                    t("导入数据", "Import Data"),
                    HubAction::OpenImport,
                ),
                cx,
            ))
            .child(hub_separator())
            .when(
                settings::current().tab_bar_layout == settings::TabBarLayout::Sidebar,
                |col| {
                    col.child(
                        self.action_row(
                            ActionRowSpec::command(
                                "hub-footer-sidebar",
                                sidebar_icon,
                                sidebar_label,
                                HubAction::ToggleSidebar,
                            )
                            .shortcut("⌘S"),
                            cx,
                        ),
                    )
                },
            )
            .child(self.agents_row(snap, cx))
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-footer-devtools",
                        "code",
                        t("开发者工具", "Developer Tools"),
                        HubAction::OpenDevTools,
                    )
                    .shortcut("⌥⌘I")
                    .enabled(snap.has_page),
                    cx,
                ),
            )
    }

    fn render_agents_view(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> MenuRows {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let current_labels = [
            snap.current_space_audit_label.as_str(),
            snap.current_space_name.as_str(),
        ];
        let entries = filter_activity_entries(
            audit::recent_activity(HUB_ACTIVITY_LIMIT, None),
            self.activity_filter,
            &current_labels,
        );

        let zh = crate::i18n::is_zh();
        let history_records: Vec<TaskRunRecord> = if snap.is_private {
            Vec::new()
        } else {
            crate::task_history::current()
                .recent(HUB_TASK_HISTORY_LIMIT)
                .to_vec()
        };

        let spaces_section = div()
            .px(px(6.))
            .py(px(4.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgba(colors().text_dim))
                            .child(t("进行中", "Active Tasks")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(colors().text_faint))
                            .child(SharedString::from(format!("{}", snap.active_agents.len()))),
                    ),
            )
            .child(if snap.active_agents.is_empty() {
                div()
                    .py_1()
                    .text_xs()
                    .text_color(rgba(colors().text_faint))
                    .child(if snap.agents_enabled {
                        t("暂无进行中的任务", "No active tasks")
                    } else {
                        t(
                            "已在设置中禁用 Agent 桥接",
                            "Agent bridge is disabled in Settings",
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(snap.active_agents.iter().map(|agent| {
                        let space_id = agent.space_id;
                        let is_blocked = agent.needs_attention;
                        let pause_label = if agent.paused {
                            t("继续", "Resume")
                        } else {
                            t("暂停", "Pause")
                        };
                        let step_badge =
                            task_history_step_label(agent.step_count, agent.step_total);
                        let meta_line = if agent.task_title != agent.space_name {
                            format!("{} · {}", agent.agent_name, agent.space_name)
                        } else {
                            agent.agent_name.clone()
                        };
                        let border_color = if is_blocked {
                            agent::with_alpha(AGENT_WAIT, 0xaa)
                        } else {
                            colors().stroke
                        };
                        let card_bg = if is_blocked {
                            agent::with_alpha(AGENT_WAIT, 0x12)
                        } else {
                            colors().glass
                        };
                        div()
                            .id(("hub-agent-space", space_id))
                            .role(Role::Button)
                            .tab_index(0)
                            .cursor_pointer()
                            .p(px(7.))
                            .rounded(px(8.))
                            .bg(rgba(card_bg))
                            .border_1()
                            .border_color(rgba(border_color))
                            .hover(|s| s.bg(rgba(colors().glass_hover)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.trigger(
                                    HubAction::JumpToAgentSpace(space_id),
                                    true,
                                    window,
                                    cx,
                                );
                            }))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div().size(px(7.)).flex_none().rounded_full().bg(
                                                    rgba(if is_blocked {
                                                        AGENT_WAIT
                                                    } else {
                                                        agent.state_color
                                                    }),
                                                ),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgba(colors().text))
                                                    .child(SharedString::from(
                                                        agent.task_title.clone(),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .when_some(step_badge, |row, badge| {
                                                row.child(
                                                    div()
                                                        .px(px(5.))
                                                        .py(px(1.))
                                                        .rounded(px(4.))
                                                        .bg(rgba(agent::with_alpha(
                                                            if is_blocked {
                                                                AGENT_WAIT
                                                            } else {
                                                                AGENT_AURORA_A
                                                            },
                                                            0x1a,
                                                        )))
                                                        .text_size(px(10.))
                                                        .text_color(rgba(if is_blocked {
                                                            AGENT_WAIT
                                                        } else {
                                                            colors().text_dim
                                                        }))
                                                        .child(badge),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded_full()
                                                    .bg(rgba(rail_bg()))
                                                    .text_size(px(10.))
                                                    .text_color(rgba(if is_blocked {
                                                        AGENT_WAIT
                                                    } else {
                                                        colors().text_dim
                                                    }))
                                                    .child(if is_blocked {
                                                        t("待你处理", "Needs you")
                                                    } else {
                                                        agent.state_label
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.))
                                                    .text_color(rgba(colors().text_faint))
                                                    .child(SharedString::from(format!(
                                                        "{}t",
                                                        agent.tab_count
                                                    ))),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(rgba(colors().text_faint))
                                    .child(SharedString::from(meta_line)),
                            )
                            .when(!agent.live_step.is_empty(), |card| {
                                card.child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(rgba(if is_blocked {
                                            AGENT_WAIT
                                        } else {
                                            colors().text_dim
                                        }))
                                        .child(SharedString::from(agent.live_step.clone())),
                                )
                            })
                            .child(
                                div()
                                    .mt(px(2.))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        chip_button(
                                            "hub-agent-pip",
                                            t("切换 Agent 画中画", "Toggle Agent PiP"),
                                            false,
                                            true,
                                        )
                                        .id(("hub-agent-pip", space_id))
                                        .h(px(22.))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.trigger(
                                                HubAction::ToggleAgentPip(space_id),
                                                true,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(t("画中画", "PiP")),
                                    )
                                    .when(!agent.finished, |row| {
                                        row.child(
                                            chip_button(
                                                "hub-agent-pause",
                                                pause_label,
                                                agent.paused,
                                                true,
                                            )
                                            .id(("hub-agent-pause", space_id))
                                            .h(px(22.))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.trigger(
                                                    HubAction::ToggleAgentPause(space_id),
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(pause_label),
                                        )
                                    })
                                    .child(
                                        chip_button(
                                            "hub-agent-stop",
                                            t("停止 Agent", "Stop Agent"),
                                            false,
                                            true,
                                        )
                                        .id(("hub-agent-stop", space_id))
                                        .h(px(22.))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.trigger(
                                                HubAction::StopAgentSpace(space_id),
                                                false,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(t("停止", "Stop")),
                                    ),
                            )
                    }))
                    .into_any_element()
            });

        let task_history_section = (!snap.is_private).then(|| {
            let has_history = !history_records.is_empty();
            div()
                .px(px(6.))
                .py(px(4.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgba(colors().text_dim))
                                        .child(t("任务历史", "Task History")),
                                )
                                .child(
                                    div().text_xs().text_color(rgba(colors().text_faint)).child(
                                        SharedString::from(format!("{}", history_records.len())),
                                    ),
                                ),
                        )
                        .child(
                            chip_button(
                                "hub-task-history-clear",
                                t("清除", "Clear"),
                                false,
                                has_history,
                            )
                            .h(px(22.))
                            .when(has_history, |btn| {
                                btn.on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::ClearTaskHistory, false, window, cx);
                                }))
                            })
                            .child(t("清除", "Clear")),
                        ),
                )
                .child(if history_records.is_empty() {
                    div()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child(t("暂无任务历史记录", "No task history yet"))
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(history_records.iter().enumerate().map(|(rec_idx, record)| {
                            let (status_label, status_color) = task_status_meta(&record.status);
                            let duration = format_duration(record.duration_secs, zh);
                            let age = format_relative_age(record.finished_at_ms, now_ms, zh);
                            let meta = if record.agent_name.trim().is_empty() {
                                format!("{status_label} · {duration}")
                            } else {
                                format!("{} · {status_label} · {duration}", record.agent_name)
                            };
                            let title = if record.title.trim().is_empty() {
                                t("未命名任务", "Untitled Task").to_string()
                            } else {
                                record.title.clone()
                            };
                            div()
                                .id(("hub-task-history-card", rec_idx))
                                .p(px(7.))
                                .rounded(px(8.))
                                .bg(rgba(colors().glass))
                                .border_1()
                                .border_color(rgba(colors().stroke))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(
                                                    div()
                                                        .size(px(6.))
                                                        .flex_none()
                                                        .rounded_full()
                                                        .bg(rgba(status_color)),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgba(colors().text))
                                                        .child(SharedString::from(title)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_size(px(10.))
                                                .text_color(rgba(colors().text_faint))
                                                .child(SharedString::from(age)),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(rgba(colors().text_faint))
                                        .child(SharedString::from(meta)),
                                )
                                .when(!record.summary.trim().is_empty(), |card| {
                                    card.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgba(colors().text_dim))
                                            .child(SharedString::from(record.summary.clone())),
                                    )
                                })
                                .when(!record.urls.is_empty(), |card| {
                                    card.child(
                                        div().mt(px(2.)).flex().flex_wrap().gap(px(4.)).children(
                                            record.urls.iter().enumerate().map(
                                                |(url_idx, entry)| {
                                                    let url = entry.url.clone();
                                                    let pill_id = (rec_idx * 16 + url_idx) as u64;
                                                    div()
                                                        .id(("hub-task-url", pill_id))
                                                        .role(Role::Link)
                                                        .tab_index(0)
                                                        .cursor_pointer()
                                                        .max_w(px(150.))
                                                        .truncate()
                                                        .px(px(6.))
                                                        .py(px(2.))
                                                        .rounded(px(5.))
                                                        .bg(rgba(agent::with_alpha(
                                                            AGENT_AURORA_A,
                                                            0x18,
                                                        )))
                                                        .border_1()
                                                        .border_color(rgba(agent::with_alpha(
                                                            AGENT_AURORA_A,
                                                            0x44,
                                                        )))
                                                        .hover(|s| {
                                                            s.bg(rgba(agent::with_alpha(
                                                                AGENT_AURORA_A,
                                                                0x28,
                                                            )))
                                                        })
                                                        .text_size(px(10.))
                                                        .text_color(rgba(colors().text))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.trigger(
                                                                    HubAction::OpenTaskUrl(
                                                                        url.clone(),
                                                                    ),
                                                                    true,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(SharedString::from(
                                                            entry.label.clone(),
                                                        ))
                                                },
                                            ),
                                        ),
                                    )
                                })
                        }))
                        .into_any_element()
                })
        });

        let filter_pill = |id: &'static str,
                           label: &'static str,
                           filter: ActivityFilter,
                           cx: &mut Context<Self>| {
            let active = self.activity_filter == filter;
            chip_button(id, label, active, true)
                .h(px(22.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.activity_filter = filter;
                    cx.notify();
                }))
                .child(label)
        };

        let filter_bar = div()
            .px(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(filter_pill(
                        "hub-act-all",
                        t("全部", "All"),
                        ActivityFilter::All,
                        cx,
                    ))
                    .child(filter_pill(
                        "hub-act-errors",
                        t("错误", "Errors"),
                        ActivityFilter::Errors,
                        cx,
                    ))
                    .child(filter_pill(
                        "hub-act-space",
                        t("当前", "Current"),
                        ActivityFilter::CurrentSpace,
                        cx,
                    )),
            )
            .child(
                chip_button(
                    "hub-act-clear",
                    t("清除", "Clear"),
                    false,
                    !entries.is_empty(),
                )
                .h(px(22.))
                .when(!entries.is_empty(), |btn| {
                    btn.on_click(cx.listener(|this, _, window, cx| {
                        this.trigger(HubAction::ClearAgentActivity, false, window, cx);
                    }))
                })
                .child(t("清除", "Clear")),
            );

        let timeline_section =
            div()
                .px(px(2.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(if entries.is_empty() {
                    div()
                        .py_3()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgba(colors().text_faint))
                                .child(t("暂无 Agent 活动记录", "No agent activity yet")),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(entries.iter().map(|entry| {
                            let dot_color = if entry.ok { 0x34d399ff } else { 0xef4444ff };
                            let target = entry
                                .target
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    (!entry.ok).then_some(entry.error_code.as_deref()).flatten()
                                })
                                .unwrap_or("—");
                            let latency = format_latency_ms(entry.ms);
                            let rel_time = format_relative_time_ms(entry.ts_ms, now_ms);

                            div()
                                .id(("hub-activity-row", entry.seq))
                                .px(px(6.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .hover(|row| row.bg(rgba(colors().glass_hover)))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .size(px(6.))
                                                .flex_none()
                                                .rounded_full()
                                                .bg(rgba(dot_color)),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgba(colors().text))
                                                .child(SharedString::from(entry.tool.clone())),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(rgba(if entry.ok {
                                                    colors().text_faint
                                                } else {
                                                    0xef4444ff
                                                }))
                                                .child(SharedString::from(target.to_string())),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .text_xs()
                                        .text_color(rgba(colors().text_faint))
                                        .child(SharedString::from(latency))
                                        .child(SharedString::from(rel_time)),
                                )
                        }))
                        .into_any_element()
                });

        MenuRows::default()
            .when(snap.agents_enabled, |col| {
                col.child(
                    self.action_row(
                        ActionRowSpec {
                            id: "hub-agent-quiet",
                            icon: crate::ui::status_dot(
                                7.,
                                if snap.agents_quiet {
                                    AGENT_AURORA_A
                                } else {
                                    colors().text_faint
                                },
                            )
                            .into_any_element(),
                            label: t("静默模式", "Quiet Mode").into(),
                            right: Some(
                                div()
                                    .text_xs()
                                    .text_color(rgba(colors().text_faint))
                                    .child(if snap.agents_quiet {
                                        t("开启", "On")
                                    } else {
                                        t("关闭", "Off")
                                    })
                                    .into_any_element(),
                            ),
                            enabled: true,
                            action: HubAction::ToggleAgentsQuiet,
                            close: false,
                        },
                        cx,
                    ),
                )
            })
            .when(snap.has_page && !snap.is_private, |col| {
                col.child(
                    self.action_row(
                        ActionRowSpec {
                            id: "hub-pin-context",
                            icon: icon(
                                "map-pin",
                                rgba(if snap.pinned_for_agents {
                                    colors().accent
                                } else {
                                    colors().text_dim
                                }),
                            )
                            .into_any_element(),
                            label: t("为 Agent 固定此页面", "Pin Page for Agents").into(),
                            right: Some(
                                div()
                                    .text_xs()
                                    .text_color(rgba(if snap.pinned_for_agents {
                                        colors().accent
                                    } else {
                                        colors().text_faint
                                    }))
                                    .child(if snap.pinned_for_agents {
                                        t("已固定", "Pinned")
                                    } else {
                                        t("关闭", "Off")
                                    })
                                    .into_any_element(),
                            ),
                            enabled: true,
                            action: HubAction::PinContextForAgent,
                            close: true,
                        },
                        cx,
                    ),
                )
            })
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-agent-configure",
                    icon: menu_icon("settings"),
                    label: t("Agent 设置", "Agent Settings").into(),
                    right: Some(chevron_right()),
                    enabled: true,
                    action: HubAction::OpenAgentsSettings,
                    close: true,
                },
                cx,
            ))
            .child(hub_separator())
            .child(spaces_section)
            .when_some(task_history_section, |col, section| {
                col.child(hub_separator()).child(section)
            })
            .child(hub_separator())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .py(px(2.))
                    .child(filter_bar)
                    .child(timeline_section),
            )
    }

    fn render_downloads_view(
        &self,
        downloads: &[DownloadItem],
        cx: &mut Context<Self>,
    ) -> MenuRows {
        let has_finished = downloads.iter().any(|item| !item.is_active());
        MenuRows::default()
            .when(downloads.is_empty(), |col| {
                col.child(
                    div()
                        .py_5()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .child(menu_icon("download"))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgba(colors().text_dim))
                                .child(t("暂无下载", "No downloads yet")),
                        ),
                )
            })
            .children(
                downloads
                    .iter()
                    .map(|item| self.render_download_row(item, cx)),
            )
            .child(hub_separator())
            .when(has_finished, |col| {
                col.child(self.action_row(
                    ActionRowSpec {
                        id: "hub-clear-downloads",
                        icon: menu_icon("trash"),
                        label: t("清除已完成", "Clear Finished").into(),
                        right: None,
                        enabled: true,
                        action: HubAction::ClearFinishedDownloads,
                        close: false,
                    },
                    cx,
                ))
            })
            .child(
                self.action_row(
                    ActionRowSpec::command(
                        "hub-open-downloads",
                        "download",
                        t("全部下载", "All Downloads"),
                        HubAction::OpenDownloadsPage,
                    )
                    .shortcut("⇧⌘J"),
                    cx,
                ),
            )
    }

    fn render_space_row(&self, space: &HubSpaceSummary, cx: &mut Context<Self>) -> AnyElement {
        let index = space.index;
        let tabs = if space.tab_count == 1 { "tab" } else { "tabs" };
        let tabs_text = if space.sleeping_count > 0 {
            tf(
                || {
                    format!(
                        "{} 个标签页 · {} 个已休眠",
                        space.tab_count, space.sleeping_count
                    )
                },
                || {
                    format!(
                        "{} {tabs} · {} sleeping",
                        space.tab_count, space.sleeping_count
                    )
                },
            )
        } else {
            tf(
                || format!("{} 个标签页", space.tab_count),
                || format!("{} {tabs}", space.tab_count),
            )
        };
        div()
            .id(ElementId::NamedInteger("hub-space-row".into(), space.id))
            .tab_index(0)
            .focus_visible(|s| s.shadow(focus_ring()))
            .min_h(px(ROW_HEIGHT))
            .flex_shrink_0()
            .role(Role::Button)
            .aria_label(SharedString::from(tf(
                || format!("切换到 {}", space.name),
                || format!("Switch to {}", space.name),
            )))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .cursor_pointer()
            .when(space.is_active, |el| el.bg(rgba(pill_active_bg())))
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.trigger(HubAction::SwitchSpace(index), true, window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(
                        div()
                            .size(px(8.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(rgb(space.accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(if space.is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(rgba(colors().text))
                            .child(SharedString::from(space.name.clone())),
                    )
                    .when(space.delivered_unread, |row| {
                        row.child(
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(rgb(space.accent)),
                        )
                    })
                    .when(space.has_agent, |row| {
                        row.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .flex_shrink_0()
                                .rounded(px(4.))
                                .bg(rgba(agent::with_alpha(
                                    if space.needs_attention {
                                        AGENT_WAIT
                                    } else {
                                        AGENT_AURORA_A
                                    },
                                    0x28,
                                )))
                                .text_size(px(12.))
                                .text_color(rgba(if space.needs_attention {
                                    AGENT_WAIT
                                } else {
                                    AGENT_AURORA_A
                                }))
                                .child(if space.needs_attention {
                                    t("需要确认", "Needs you")
                                } else {
                                    "Agent"
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(space.profile_label != "Main", |row| {
                        row.child(
                            div()
                                .max_w(px(72.))
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgba(colors().text_dim))
                                .child(SharedString::from(space.profile_label.clone())),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(colors().text_dim))
                            .child(SharedString::from(tabs_text)),
                    ),
            )
            .into_any_element()
    }

    fn render_download_row(&self, item: &DownloadItem, cx: &mut Context<Self>) -> AnyElement {
        let key = item.key;
        let active = item.is_active();
        let paused = item.state == DownloadState::Paused;
        let controls = if active {
            let (icon_name, action, label) = if paused {
                (
                    "player-play",
                    DownloadAction::Resume,
                    t("继续下载", "Resume Download"),
                )
            } else {
                (
                    "player-pause",
                    DownloadAction::Pause,
                    t("暂停下载", "Pause Download"),
                )
            };
            vec![
                small_action(
                    ElementId::NamedInteger("hub-dl-toggle".into(), key),
                    label,
                    true,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.trigger(HubAction::ControlDownload(key, action), false, window, cx);
                }))
                .child(icon(icon_name, rgba(colors().text_dim)))
                .into_any_element(),
                small_action(
                    ElementId::NamedInteger("hub-dl-cancel".into(), key),
                    t("取消下载", "Cancel Download"),
                    true,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.trigger(
                        HubAction::ControlDownload(key, DownloadAction::Cancel),
                        false,
                        window,
                        cx,
                    );
                }))
                .child(icon("x", rgba(colors().text_dim)))
                .into_any_element(),
            ]
        } else {
            vec![small_action(
                ElementId::NamedInteger("hub-dl-reveal".into(), key),
                t("在访达中显示", "Show in Finder"),
                true,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.trigger(HubAction::RevealDownload(key), false, window, cx);
            }))
            .child(icon("folder", rgba(colors().text_dim)))
            .into_any_element()]
        };

        crate::ui::render_download_row(
            ElementId::NamedInteger("hub-dl-row".into(), key),
            item,
            false,
            controls,
            cx.listener(|this, _, window, cx| {
                this.trigger(HubAction::OpenDownloadsPage, true, window, cx);
            }),
        )
    }
}

impl Render for BrowserHub {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = if let Some(initial) = self.initial_snap.take() {
            initial
        } else {
            let Some(browser) = self.browser.upgrade() else {
                return div().size_full().into_any_element();
            };
            HubSnapshot::from_window(browser.read(cx), cx)
        };
        let (active_downloads, recent_downloads): (usize, Vec<DownloadItem>) = {
            let downloads_entity = Downloads::global(cx);
            let downloads_guard = downloads_entity.read(cx);
            let list = downloads_guard.list();
            (
                list.active_for_window(snap.is_private),
                list.recent_for_window(snap.is_private, HUB_RECENT_DOWNLOAD_LIMIT)
                    .into_iter()
                    .cloned()
                    .collect(),
            )
        };
        let top_tabs = settings::current().tab_bar_layout == settings::TabBarLayout::Top;
        let viewport = window.viewport_size();
        let layout = compute_hub_panel_layout(
            self.anchor_bounds,
            f32::from(viewport.width),
            f32::from(viewport.height),
            top_tabs,
        );
        let root = self.active_tab == HubTab::Overview;
        let rows = match self.active_tab {
            HubTab::Overview => self.render_root_menu(&snap, active_downloads, cx),
            HubTab::Spaces => self.render_spaces_view(&snap, cx),
            HubTab::Agents => self.render_agents_view(&snap, cx),
            HubTab::Downloads => self.render_downloads_view(&recent_downloads, cx),
            HubTab::Tools => self.render_tools_view(&snap, cx),
        };
        // A row can contain several tab stops (e.g. zoom). Scroll to the enclosing
        // row regardless of which control the keyboard reached.
        self.row_focus
            .resize_with(rows.0.len(), || cx.focus_handle());
        let body = div()
            .id(("hub-scroll-body", self.active_tab as usize))
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(
                self.row_focus
                    .iter()
                    .zip(rows.0)
                    .map(|(focus, row)| div().track_focus(focus).flex_shrink_0().child(row)),
            );

        // Keep Back and Settings reachable even when the list is taller than the window.
        let panel = menu_surface()
            .absolute()
            .top(px(layout.y))
            .left(px(layout.x))
            .w(px(layout.width))
            .max_h(px(layout.max_height))
            .p(px(8.))
            .rounded(px(16.))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!root, |panel| {
                panel.child(self.subview_header(cx)).child(hub_separator())
            })
            .child(body)
            .when(root, |panel| panel.child(self.root_footer(cx)))
            .child(scroll_indicator(self.scroll.clone()));

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                let modifiers = stroke.modifiers;
                if modifiers.platform || modifiers.control || modifiers.alt {
                    return;
                }
                match stroke.key.as_str() {
                    "escape" if this.active_tab == HubTab::Overview => {
                        this.finish(false, window, cx)
                    }
                    "escape" | "left" if this.active_tab != HubTab::Overview => {
                        this.back(window, cx)
                    }
                    "up" | "down" | "tab" => {
                        if stroke.key == "up" || (stroke.key == "tab" && modifiers.shift) {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        if let Some(index) = this
                            .row_focus
                            .iter()
                            .position(|row| row.contains_focused(window, cx))
                        {
                            this.scroll.scroll_to_item(index);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish(false, window, cx)),
            )
            .child(panel)
            .into_any_element()
    }
}

use crate::ui::icon_btn;

/// The scroll viewport is only known after layout. Paint its position in the
/// panel padding, outside the rows' hit targets.
fn scroll_indicator(scroll: ScrollHandle) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            let extent = scroll.max_offset().y;
            if extent <= px(0.) {
                return;
            }
            let viewport = scroll.bounds();
            let height = viewport.size.height;
            let thumb = (height * (height / (height + extent)))
                .max(px(20.))
                .min(height);
            let offset = (-scroll.offset().y / extent).clamp(0., 1.);
            let bounds = gpui::Bounds::new(
                gpui::point(
                    viewport.right() + px(2.),
                    viewport.top() + (height - thumb) * offset,
                ),
                gpui::size(px(3.), thumb),
            );
            window.paint_quad(gpui::fill(bounds, rgba(colors().text_faint)).corner_radii(px(1.5)));
        },
    )
    .absolute()
    .size_full()
}

fn chip_button(
    id: &'static str,
    label: &'static str,
    active: bool,
    enabled: bool,
) -> Stateful<Div> {
    crate::ui::chip_btn(id, label, active, enabled).when(enabled, |btn| btn.tab_index(0))
}

fn menu_icon(name: &str) -> AnyElement {
    sized_icon(name, 18., rgba(colors().text_dim)).into_any_element()
}

fn hub_separator() -> Div {
    menu_separator().mx(px(10.)).my(px(6.))
}

fn small_action(id: impl Into<ElementId>, label: &'static str, enabled: bool) -> Stateful<Div> {
    icon_btn(id, 26., 6., label, enabled).when(enabled, |btn| btn.tab_index(0))
}

fn shortcut_label(keys: &'static str) -> AnyElement {
    div()
        .text_size(px(13.))
        .text_color(rgba(colors().text_dim))
        .child(keys)
        .into_any_element()
}

fn chevron_right() -> AnyElement {
    icon("chevron-right", rgba(colors().text_faint)).into_any_element()
}

fn menu_row(
    id: &'static str,
    icon_el: AnyElement,
    label: impl Into<SharedString>,
    right: Option<AnyElement>,
    enabled: bool,
) -> Stateful<Div> {
    let base = row_layout(id, icon_el, label, right, enabled).role(Role::Button);
    if enabled {
        base.tab_index(0)
            .focus_visible(|s| s.bg(rgba(colors().glass_active)))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
    } else {
        base.opacity(0.65)
    }
}

fn row_layout(
    id: &'static str,
    icon_el: AnyElement,
    label: impl Into<SharedString>,
    right: Option<AnyElement>,
    enabled: bool,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .aria_label(label.clone())
        .h(px(ROW_HEIGHT))
        .flex_shrink_0()
        .px(px(10.))
        .rounded(px(8.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(11.))
        .text_size(px(14.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(11.))
                .child(
                    div()
                        .size(px(18.))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .child(icon_el),
                )
                .child(
                    div()
                        .truncate()
                        .text_color(rgba(if enabled {
                            colors().text
                        } else {
                            colors().text_faint
                        }))
                        .child(label),
                ),
        )
        .when_some(right, |row, el| {
            row.child(div().flex_shrink_0().flex().items_center().child(el))
        })
}

impl BrowserWindow {
    pub(super) fn is_hub_open(&self) -> bool {
        self.page_ui.hub.is_some()
    }

    pub(super) fn render_hub_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_downloads = Downloads::global(cx)
            .read(cx)
            .list()
            .active_for_window(self.is_private());
        let has_delivered_unread = self.spaces.iter().any(|s| s.delivered_unread);
        let badge_color =
            hub_button_badge_color(active_downloads, has_delivered_unread, colors().accent);
        let open = self.is_hub_open();
        let hub_button_bounds = self.page_ui.hub_button_bounds.clone();
        let locate = canvas(
            move |bounds, _, _| hub_button_bounds.set(Some(bounds)),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        Self::toolbar_button("browser-hub-button", HubTab::Overview.title(), open)
            .aria_expanded(open)
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.toggle_hub(window, cx);
            }))
            .child(locate)
            .child(sized_icon("ellipsis", 20., rgba(colors().text)))
            .when_some(badge_color, |btn, dot| {
                btn.child(
                    div()
                        .absolute()
                        .top(px(3.))
                        .right(px(3.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(rgba(dot)),
                )
            })
    }

    pub(super) fn toggle_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("hub: toggle_hub (open={})", self.is_hub_open());
        if self.is_hub_open() {
            self.close_hub(cx);
            window.activate_window();
            self.focus_page(window, cx);
            return;
        }
        if self
            .page_ui
            .hub_closed_at
            .take()
            .is_some_and(|at| at.elapsed() < TOGGLE_DEBOUNCE)
        {
            return;
        }
        self.open_hub(HubTab::Overview, window, cx);
    }

    pub(super) fn open_hub_tab(
        &mut self,
        tab: HubTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_hub(tab, window, cx);
    }

    pub(super) fn open_hub(
        &mut self,
        initial_tab: HubTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_hub(cx);
        self.close_site_info(cx);
        self.close_extensions_popover(cx);
        if self.spaces_overview || self.previews.overview_opening {
            self.close_spaces_overview(window, cx);
        }
        let initial_snap = HubSnapshot::from_window(self, cx);
        let browser_entity = cx.entity();
        let anchor_bounds = self.page_ui.hub_button_bounds.get();
        let hub = cx.new(|cx| {
            BrowserHub::new(browser_entity, initial_tab, initial_snap, anchor_bounds, cx)
        });
        let opened = crate::ui::open_popup_overlay(window, cx, true, &hub, |hub, window, cx| {
            hub.attach(window, cx)
        });
        match opened {
            Ok(handle) => {
                let main_window = window.window_handle();
                let sub = cx.subscribe(&hub, move |this, _, event, cx| match event {
                    HubEvent::Dismissed { deactivated } => {
                        this.close_hub(cx);
                        if *deactivated {
                            this.page_ui.hub_closed_at = Some(Instant::now());
                        } else {
                            cx.spawn(async move |this, cx| {
                                let _ = main_window.update(cx, |_, window, cx| {
                                    window.activate_window();
                                    let _ = this.update(cx, |this, cx| {
                                        this.focus_page(window, cx);
                                        cx.notify();
                                    });
                                });
                            })
                            .detach();
                        }
                        cx.notify();
                    }
                    HubEvent::Action { action, close } => {
                        let action = action.clone();
                        let close = *close;
                        if close {
                            this.close_hub(cx);
                            cx.notify();
                        }
                        cx.spawn(async move |this, cx| {
                            let _ = main_window.update(cx, |_, window, cx| {
                                if close {
                                    window.activate_window();
                                }
                                let _ = this.update(cx, |this, cx| {
                                    this.handle_hub_action(action, close, window, cx);
                                });
                            });
                        })
                        .detach();
                    }
                });
                self.page_ui.hub = Some((handle, sub));
                cx.notify();
            }
            Err(error) => log::error!("could not open browser hub: {error}"),
        }
    }

    pub(super) fn close_hub(&mut self, cx: &mut App) {
        if let Some((handle, _)) = self.page_ui.hub.take() {
            close_overlay(handle.into(), cx);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn dev_verify_toggle_hub(
        &mut self,
        open: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match open {
            Some(true) if !self.is_hub_open() => self.open_hub(HubTab::Overview, window, cx),
            Some(false) => self.close_hub(cx),
            None => self.toggle_hub(window, cx),
            _ => {}
        }
        self.is_hub_open()
    }

    fn handle_hub_action(
        &mut self,
        action: HubAction,
        closed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            HubAction::SwitchSpace(index) => {
                if index < self.spaces.len() {
                    self.enter_space(index, None, window, cx);
                }
            }
            HubAction::EditCurrentSpace => self.open_space_editor(window, cx),
            HubAction::NewSpace => self.new_space(window, cx),
            HubAction::OpenSpacesOverview => self.toggle_spaces_overview(window, cx),
            HubAction::ZoomIn => self.with_page(cx, |page| page.zoom(Zoom::In)),
            HubAction::ZoomOut => self.with_page(cx, |page| page.zoom(Zoom::Out)),
            HubAction::ZoomReset => self.with_page(cx, |page| page.zoom(Zoom::Reset)),
            HubAction::ToggleSpaceAdblock => {
                let space_id = self.space().id;
                let (enabled, _) = self.space_adblock_state(space_id, cx);
                self.set_space_adblock(space_id, !enabled, cx);
            }
            HubAction::ToggleSplitView => self.toggle_split(window, cx),
            HubAction::StartReaderMode => self.start_reader(cx),
            HubAction::OpenSiteInfo => self.open_site_info(window, cx),
            HubAction::FindInPage => self.open_find(window, cx),
            HubAction::PinContextForAgent => self.toggle_pin_context_for_agent(window, cx),
            HubAction::OpenHistory => self.open_own_page("history", window, cx),
            HubAction::OpenDownloadsPage => self.open_own_page("downloads", window, cx),
            HubAction::OpenPasswords => self.open_passwords(window, cx),
            HubAction::ManageExtensions => self.manage_extensions(cx),
            HubAction::OpenImport => self.open_settings_tab(Some("import"), window, cx),
            HubAction::NewTab => self.open_new_tab_home(window, cx),
            HubAction::NewWindow => {
                crate::open_window(super::WindowStart::home(), cx);
            }
            HubAction::NewPrivateWindow => match super::WindowStart::private() {
                Some(start) => {
                    crate::open_window(start, cx);
                }
                None => self.show_toast(
                    t("无法启动无痕窗口", "A private window could not start"),
                    cx,
                ),
            },
            HubAction::ToggleAgentsQuiet => self.toggle_agents_quiet(cx),
            HubAction::OpenAgentsSettings => {
                let tab = agents_settings_tab(settings::current().agents);
                self.open_settings_tab(Some(tab), window, cx);
            }
            HubAction::ToggleAgentPause(space_id) => {
                self.toggle_agent_pause_for_space(space_id, cx);
            }
            HubAction::ToggleAgentPip(space_id) => {
                self.toggle_agent_pip_for_space(space_id, window, cx);
            }
            HubAction::StopAgentSpace(space_id) => {
                self.stop_agent_space_from_hub(space_id, window, cx);
            }
            HubAction::JumpToAgentSpace(space_id) => {
                self.jump_to_agent_space(space_id, window, cx);
            }
            HubAction::OpenTaskUrl(ref url) => {
                if is_safe_task_url(url) {
                    self.open_tab(url.clone(), window, cx);
                }
            }
            HubAction::ClearTaskHistory => {
                if !self.is_private() {
                    crate::task_history::clear();
                }
            }
            HubAction::ClearAgentActivity => {
                audit::clear_recent_activity();
            }
            HubAction::ToggleSidebar => self.toggle_sidebar(cx),
            HubAction::OpenDevTools => self.with_page(cx, |page| page.show_dev_tools()),
            HubAction::OpenSettings => self.open_settings(window, cx),
            HubAction::ControlDownload(key, dl_action) => {
                Downloads::global(cx).update(cx, |d, cx| d.control(key, dl_action, cx));
            }
            HubAction::RevealDownload(key) => {
                Downloads::global(cx).read(cx).reveal(key, cx);
            }
            HubAction::ClearFinishedDownloads => {
                Downloads::global(cx).update(cx, |d, cx| d.forget_finished(cx));
            }
        }
        if closed
            && !matches!(
                action,
                HubAction::OpenSiteInfo
                    | HubAction::EditCurrentSpace
                    | HubAction::NewSpace
                    | HubAction::FindInPage
                    | HubAction::NewTab
                    | HubAction::NewWindow
                    | HubAction::NewPrivateWindow
                    | HubAction::OpenSpacesOverview
            )
        {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    fn toggle_agents_quiet(&mut self, cx: &mut Context<Self>) {
        let mut cfg = (*settings::current()).clone();
        cfg.agents_quiet = !cfg.agents_quiet;
        settings::set(cfg);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_reserves_space_for_the_toolbar_and_bottom_margin() {
        for top_tabs in [false, true] {
            let top = toolbar_popup_top(top_tabs);
            let panel = hub_panel_max_height(480., top_tabs);
            assert_eq!(top + panel, 464.);
            // The minimum window can still show a full group plus both footer commands.
            assert!(panel >= 5. * ROW_HEIGHT + 2. * 9. + 13.);
            assert_eq!(hub_panel_max_height(1200., top_tabs), 640.);
        }
        assert!(hub_panel_max_height(480., true) < hub_panel_max_height(480., false));
    }

    #[test]
    fn hub_panel_aligns_to_anchor_when_right_side_panel_is_open() {
        let anchor = Bounds::new(gpui::point(px(960.), px(6.)), gpui::size(px(28.), px(28.)));
        let layout = compute_hub_panel_layout(Some(anchor), 1400., 900., false);
        assert_eq!(layout.width, HUB_WIDTH);
        assert_eq!(layout.x + layout.width, 988.);
        assert_eq!(layout.y, toolbar_popup_top(false));
        assert_eq!(layout.max_height, 640.);
    }

    #[test]
    fn hub_panel_aligns_to_anchor_without_side_panel() {
        let anchor = Bounds::new(
            gpui::point(px(1360.), px(10.)),
            gpui::size(px(28.), px(28.)),
        );
        let layout = compute_hub_panel_layout(Some(anchor), 1400., 900., false);
        assert_eq!(layout.width, HUB_WIDTH);
        assert_eq!(layout.x + layout.width, 1388.);
        assert_eq!(layout.y, 42.0_f32.max(toolbar_popup_top(false)));
    }

    #[test]
    fn hub_panel_clamps_within_narrow_viewport() {
        let anchor = Bounds::new(gpui::point(px(40.), px(8.)), gpui::size(px(28.), px(28.)));
        let layout = compute_hub_panel_layout(Some(anchor), 240., 480., false);
        assert_eq!(layout.width, 224.);
        assert_eq!(layout.x, 8.);
        assert!(layout.x + layout.width <= 232.);
    }

    #[test]
    fn hub_panel_falls_back_to_top_right_when_anchor_missing_or_empty() {
        let expected_x = (1280. - HUB_WIDTH - TOOLBAR_RIGHT_INSET).max(8.);
        let expected_y = toolbar_popup_top(true);
        let expected_max_h = hub_panel_max_height(720., true);
        let expected = HubPanelLayout {
            x: expected_x,
            y: expected_y,
            width: HUB_WIDTH,
            max_height: expected_max_h,
        };
        assert_eq!(compute_hub_panel_layout(None, 1280., 720., true), expected);
        let empty = Bounds::new(gpui::point(px(960.), px(6.)), gpui::size(px(0.), px(28.)));
        assert_eq!(
            compute_hub_panel_layout(Some(empty), 1280., 720., true),
            expected
        );
    }

    #[test]
    fn zoom_percent_formats_and_clamps() {
        assert_eq!(format_zoom_percent(1.0), "100%");
        assert_eq!(format_zoom_percent(1.254), "125%");
        assert_eq!(format_zoom_percent(0.1), "25%");
        assert_eq!(format_zoom_percent(8.0), "500%");
    }

    #[test]
    fn agents_settings_tab_routes_based_on_flag() {
        assert_eq!(agents_settings_tab(true), "agents");
        assert_eq!(agents_settings_tab(false), "experimental");
    }

    #[test]
    fn hub_button_badge_prioritizes_downloads_over_unread_deliveries() {
        assert_eq!(
            hub_button_badge_color(2, true, 0x112233ff),
            Some(0x112233ff)
        );
        assert_eq!(
            hub_button_badge_color(0, true, 0x112233ff),
            Some(AGENT_AURORA_A)
        );
        assert_eq!(hub_button_badge_color(0, false, 0x112233ff), None);
    }

    #[test]
    fn activity_filters_and_formatters() {
        assert_eq!(HubTab::default(), HubTab::Overview);
        assert_ne!(HubTab::Tools, HubTab::Overview);

        let entries = vec![
            ActivityEntry {
                seq: 1,
                ts_ms: 10_000,
                conn: 1,
                agent: "a".into(),
                tool: "navigate".into(),
                space: Some("Work".into()),
                target: Some("example.com".into()),
                ok: true,
                error_code: None,
                ms: 12,
                peer_pid: None,
                peer_exe_path: None,
            },
            ActivityEntry {
                seq: 2,
                ts_ms: 20_000,
                conn: 1,
                agent: "a".into(),
                tool: "click".into(),
                space: Some("Personal".into()),
                target: Some("e4".into()),
                ok: false,
                error_code: Some("TIMEOUT".into()),
                ms: 1500,
                peer_pid: None,
                peer_exe_path: None,
            },
        ];

        assert_eq!(
            filter_activity_entries(entries.clone(), ActivityFilter::All, &["Work"]).len(),
            2
        );
        let errs = filter_activity_entries(entries.clone(), ActivityFilter::Errors, &["Work"]);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].seq, 2);

        let cur = filter_activity_entries(entries, ActivityFilter::CurrentSpace, &["Work"]);
        assert_eq!(cur.len(), 1);
        assert_eq!(cur[0].seq, 1);

        assert_eq!(format_latency_ms(42), "42ms");
        assert_eq!(format_latency_ms(1500), "1.5s");
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(format_relative_time_ms(10_000, 10_500), "now");
            assert_eq!(format_relative_time_ms(10_000, 25_000), "15s");
            assert_eq!(format_relative_time_ms(10_000, 190_000), "3m");
            assert_eq!(format_relative_time_ms(10_000, 7_210_000), "2h");
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(format_relative_time_ms(10_000, 10_500), "刚刚");
            assert_eq!(format_relative_time_ms(10_000, 25_000), "15秒");
            assert_eq!(format_relative_time_ms(10_000, 190_000), "3分钟");
            assert_eq!(format_relative_time_ms(10_000, 7_210_000), "2小时");
        });
    }

    #[test]
    fn current_space_accent_converts_to_opaque_rgba_for_status_dot() {
        let accent_rgb = theme_preset(1).accent();
        assert_eq!(
            accent_rgb >> 24,
            0,
            "SpaceTheme::accent() returns 24-bit RGB"
        );
        let dot_rgba = crate::ui::rgb_to_rgba(accent_rgb);
        assert_eq!(dot_rgba & 0xff, 0xff);
        assert_eq!(dot_rgba >> 8, accent_rgb);
    }

    #[test]
    fn task_url_guard_allows_only_http_and_https() {
        assert!(is_safe_task_url("https://example.com"));
        assert!(is_safe_task_url("  HTTP://example.com/path  "));
        assert!(!is_safe_task_url("javascript:alert(1)"));
        assert!(!is_safe_task_url("file:///etc/passwd"));
        assert!(!is_safe_task_url("sedna://settings"));
        assert!(!is_safe_task_url(""));
    }

    #[test]
    fn task_status_meta_uses_theme_aurora_and_wait_tokens() {
        assert_eq!(
            task_status_meta(&TaskRunStatus::Completed).1,
            AGENT_AURORA_A
        );
        assert_eq!(
            task_status_meta(&TaskRunStatus::Delivered).1,
            AGENT_AURORA_A
        );
        assert_eq!(task_status_meta(&TaskRunStatus::Stopped).1, AGENT_WAIT);
        assert_eq!(task_status_meta(&TaskRunStatus::Failed).1, AGENT_WAIT);
    }

    #[test]
    fn task_history_step_label_formats_en_and_zh() {
        assert_eq!(task_history_step_label(0, None), None);
        assert_eq!(task_history_step_label(2, Some(5)).as_deref(), Some("2/5"));
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(task_history_step_label(1, None).as_deref(), Some("1 step"));
            assert_eq!(task_history_step_label(3, None).as_deref(), Some("3 steps"));
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(task_history_step_label(3, None).as_deref(), Some("3 步"));
        });
    }
}
