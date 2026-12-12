//! The top-right Browser Hub popover: a unified control center for profile
//! & Space switching, live/recent downloads, page quick controls, common
//! destinations, and local BYO-Agent bridge status.
//!
//! Rendered as a transparent `WindowKind::PopUp` laid over the browser window
//! (like `site_info`), because GPUI cannot draw over CEF's windowed NSView.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    div, prelude::*, px, rgb, rgba, AnyElement, App, Context, Div, ElementId, EventEmitter,
    FocusHandle, FontWeight, MouseButton, Role, SharedString, Stateful, Subscription, Task,
    WeakEntity, Window,
};
use gpui_cef::{DownloadAction, DownloadState, Zoom};

use super::{
    agent::{self, AGENT_AURORA_A, AGENT_WAIT},
    close_overlay, BrowserWindow, SIDEBAR_PAD_X,
};
use crate::{
    agent::audit::{self, ActivityEntry},
    downloads::{Downloads, Item as DownloadItem},
    i18n::{t, tf},
    settings,
    style::*,
};

const HUB_WIDTH: f32 = 290.;
const HUB_RECENT_DOWNLOAD_LIMIT: usize = 10;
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
    NewPrivateWindow,
    ToggleAgentsQuiet,
    OpenAgentsSettings,
    ToggleAgentPause(u64),
    ToggleAgentPip(u64),
    StopAgentSpace(u64),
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
pub(super) fn hub_panel_max_height(window_height: f32) -> f32 {
    (window_height - TITLEBAR_HEIGHT - 24.).clamp(260., 600.)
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

/// Priority color for the subtle status dot on `#browser-hub-button`:
/// active downloads (accent) > agent needs attention (amber) > delivered unread (aurora).
pub(super) fn hub_button_badge_color(
    active_downloads: usize,
    agent_needs_attention: bool,
    has_delivered_unread: bool,
    accent: u32,
) -> Option<u32> {
    if active_downloads > 0 {
        Some(accent)
    } else if agent_needs_attention {
        Some(AGENT_WAIT)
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

#[derive(Clone)]
struct HubAgentSpaceSummary {
    space_index: usize,
    space_id: u64,
    space_name: String,
    agent_name: String,
    state_label: &'static str,
    state_color: u32,
    paused: bool,
    finished: bool,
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
    agent_spaces_count: usize,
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
        let has_page = !active_url.is_empty();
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

        let mut agent_spaces_count = 0usize;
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
                if has_agent {
                    agent_spaces_count += 1;
                }
                let space_name = if space.name.trim().is_empty() {
                    t("未命名", "Untitled").to_string()
                } else {
                    space.name.clone()
                };
                let tab_count = space.tabs.len() + space.favorites.len();
                if let Some(control) = space.control.as_ref() {
                    let (agent_name, state_label, state_color, paused, _) =
                        control.mark.hub_summary();
                    active_agents.push(HubAgentSpaceSummary {
                        space_index: index,
                        space_id: space.id,
                        space_name: space_name.clone(),
                        agent_name,
                        state_label,
                        state_color,
                        paused,
                        finished: state_label == "Finished" || state_label == "已完成",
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
            sidebar_open: browser.show_sidebar,
            pinned_for_agents,
            spaces,
            active_agents,
            current_space_audit_label,
            agents_enabled: cfg.agents,
            agents_quiet: cfg.agents_quiet,
            agent_spaces_count,
        }
    }
}

pub(super) struct BrowserHub {
    browser: WeakEntity<BrowserWindow>,
    initial_snap: Option<HubSnapshot>,
    active_tab: HubTab,
    activity_filter: ActivityFilter,
    last_activity_seq: u64,
    _poll_task: Option<Task<()>>,
    focus: FocusHandle,
    done: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HubEvent> for BrowserHub {}

struct ActionRowSpec {
    id: &'static str,
    icon: AnyElement,
    label: SharedString,
    right: Option<AnyElement>,
    enabled: bool,
    action: HubAction,
    close: bool,
}

impl BrowserHub {
    fn new(
        browser: gpui::Entity<BrowserWindow>,
        initial_tab: HubTab,
        initial_snap: HubSnapshot,
        cx: &mut Context<Self>,
    ) -> Self {
        let downloads = Downloads::global(cx);
        let sub_downloads = cx.observe(&downloads, |_, _, cx| cx.notify());
        let sub_browser = cx.observe(&browser, |_, _, cx| cx.notify());
        let mut hub = Self {
            browser: browser.downgrade(),
            initial_snap: Some(initial_snap),
            active_tab: initial_tab,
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

    fn navigate_to(&mut self, tab: HubTab, cx: &mut Context<Self>) {
        self.active_tab = tab;
        self.sync_activity_polling(cx);
        cx.notify();
    }

    fn subview_header(&self, title: &'static str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("hub-subview-back")
            .role(Role::Button)
            .aria_label(t("返回菜单", "Back to Menu"))
            .h(px(30.))
            .px(px(6.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.navigate_to(HubTab::Overview, cx);
            }))
            .child(icon("chevron-left", rgba(colors().text_dim)))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgba(colors().text))
                    .child(title),
            )
            .into_any_element()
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

    fn render_root_menu(
        &self,
        snap: &HubSnapshot,
        active_downloads: usize,
        has_space_alert: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let space_right = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .when(!snap.is_private, |el| {
                el.child(crate::ui::status_dot(
                    6.,
                    crate::ui::rgb_to_rgba(snap.current_space_accent),
                ))
            })
            .child(
                div()
                    .max_w(px(96.))
                    .truncate()
                    .text_xs()
                    .text_color(rgba(colors().text_dim))
                    .child(SharedString::from(snap.current_space_name.clone())),
            )
            .when(has_space_alert, |el| {
                el.child(crate::ui::status_dot(5., AGENT_AURORA_A))
            })
            .child(chevron_right())
            .into_any_element();

        let spaces_row = menu_row(
            "hub-nav-spaces",
            icon(
                if snap.is_private { "eye-off" } else { "users" },
                rgba(colors().text_dim),
            )
            .into_any_element(),
            t("空间", "Spaces"),
            Some(space_right),
            true,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.navigate_to(HubTab::Spaces, cx);
        }));

        let zoom_row = div()
            .h(px(30.))
            .px(px(8.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon("adjustments-horizontal", rgba(colors().text_dim)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(if snap.has_page {
                                colors().text
                            } else {
                                colors().text_faint
                            }))
                            .child(t("缩放", "Zoom")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        small_action("hub-zoom-out", t("缩小", "Zoom Out"), snap.has_page)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::ZoomOut, false, window, cx);
                            }))
                            .child(icon("minus", rgba(colors().text_dim))),
                    )
                    .child(
                        div()
                            .id("hub-zoom-reset")
                            .role(Role::Button)
                            .aria_label(t("重置缩放", "Reset Zoom"))
                            .px(px(6.))
                            .h(px(20.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(if snap.has_page {
                                colors().text
                            } else {
                                colors().text_faint
                            }))
                            .when(snap.has_page, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(rgba(colors().glass_hover)))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.trigger(HubAction::ZoomReset, false, window, cx);
                                    }))
                            })
                            .child(SharedString::from(snap.zoom_percent.clone())),
                    )
                    .child(
                        small_action("hub-zoom-in", t("放大", "Zoom In"), snap.has_page)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::ZoomIn, false, window, cx);
                            }))
                            .child(icon("plus", rgba(colors().text_dim))),
                    ),
            );

        let split_right = snap.split_active.then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(crate::ui::status_dot(6., colors().accent))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .child(t("开启", "On")),
                )
                .into_any_element()
        });

        let adblock_status = if snap.adblock_enabled {
            if snap.adblock_blocked > 0 {
                tf(
                    || format!("开启 · {}", snap.adblock_blocked),
                    || format!("On · {}", snap.adblock_blocked),
                )
            } else {
                t("开启", "On").to_string()
            }
        } else {
            t("关闭", "Off").to_string()
        };

        let downloads_right = if active_downloads > 0 {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(crate::ui::status_dot(6., colors().accent))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .child(SharedString::from(format!("{active_downloads}"))),
                )
                .child(chevron_right())
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(shortcut_label("⌘⇧J"))
                .child(chevron_right())
                .into_any_element()
        };

        let agent_needs_attention = snap.spaces.iter().any(|s| s.needs_attention);
        let agent_dot_color = if !snap.agents_enabled {
            colors().text_faint
        } else if agent_needs_attention {
            AGENT_WAIT
        } else {
            AGENT_AURORA_A
        };
        let agent_status = if !snap.agents_enabled {
            t("关闭", "Off").to_string()
        } else if snap.agent_spaces_count > 0 {
            tf(
                || format!("{} 个活跃", snap.agent_spaces_count),
                || format!("{} active", snap.agent_spaces_count),
            )
        } else if snap.agents_quiet {
            t("静默", "Quiet").to_string()
        } else {
            t("就绪", "Ready").to_string()
        };

        div()
            .flex()
            .flex_col()
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-quick-private",
                    icon: icon("eye-off", rgba(colors().text_dim)).into_any_element(),
                    label: t("新建无痕窗口", "New Private Window").into(),
                    right: Some(shortcut_label("⌘⇧N")),
                    enabled: true,
                    action: HubAction::NewPrivateWindow,
                    close: true,
                },
                cx,
            ))
            .child(spaces_row)
            .child(menu_separator())
            .child(zoom_row)
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-find-in-page",
                    icon: icon("search", rgba(colors().text_dim)).into_any_element(),
                    label: t("在页面中查找", "Find in Page").into(),
                    right: Some(shortcut_label("⌘F")),
                    enabled: snap.has_page,
                    action: HubAction::FindInPage,
                    close: true,
                },
                cx,
            ))
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-reader-mode",
                    icon: icon("book", rgba(colors().text_dim)).into_any_element(),
                    label: t("阅读模式", "Reader Mode").into(),
                    right: None,
                    enabled: snap.can_reader,
                    action: HubAction::StartReaderMode,
                    close: true,
                },
                cx,
            ))
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-split-view",
                    icon: icon("layout-columns", rgba(colors().text_dim)).into_any_element(),
                    label: t("分屏视图", "Split View").into(),
                    right: split_right,
                    enabled: true,
                    action: HubAction::ToggleSplitView,
                    close: true,
                },
                cx,
            ))
            .child(
                self.action_row(
                    ActionRowSpec {
                        id: "hub-adblock-toggle",
                        icon: crate::ui::status_dot(
                            7.,
                            if snap.adblock_enabled {
                                colors().accent
                            } else {
                                colors().text_faint
                            },
                        )
                        .into_any_element(),
                        label: t("广告拦截", "Adblock").into(),
                        right: Some(
                            div()
                                .text_xs()
                                .text_color(rgba(colors().text_faint))
                                .child(SharedString::from(adblock_status))
                                .into_any_element(),
                        ),
                        enabled: true,
                        action: HubAction::ToggleSpaceAdblock,
                        close: false,
                    },
                    cx,
                ),
            )
            .child(menu_separator())
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-quick-history",
                    icon: icon("history", rgba(colors().text_dim)).into_any_element(),
                    label: t("历史记录", "History").into(),
                    right: Some(shortcut_label("⌘Y")),
                    enabled: true,
                    action: HubAction::OpenHistory,
                    close: true,
                },
                cx,
            ))
            .child(
                menu_row(
                    "hub-nav-downloads",
                    icon("download", rgba(colors().text_dim)).into_any_element(),
                    t("下载", "Downloads"),
                    Some(downloads_right),
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.navigate_to(HubTab::Downloads, cx);
                })),
            )
            .child(
                menu_row(
                    "hub-nav-tools",
                    icon("puzzle", rgba(colors().text_dim)).into_any_element(),
                    t("扩展与工具", "Extensions & Tools"),
                    Some(chevron_right()),
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.navigate_to(HubTab::Tools, cx);
                })),
            )
            .child(
                menu_row(
                    "hub-nav-agents",
                    crate::ui::status_dot(7., agent_dot_color).into_any_element(),
                    t("Agent 桥接", "Agent Bridge"),
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgba(colors().text_faint))
                                    .child(SharedString::from(agent_status)),
                            )
                            .child(chevron_right())
                            .into_any_element(),
                    ),
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.navigate_to(HubTab::Agents, cx);
                })),
            )
            .child(menu_separator())
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-footer-settings",
                    icon: icon("settings", rgba(colors().text_dim)).into_any_element(),
                    label: t("设置", "Settings").into(),
                    right: Some(shortcut_label("⌘,")),
                    enabled: true,
                    action: HubAction::OpenSettings,
                    close: true,
                },
                cx,
            ))
    }

    fn render_spaces_view(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(self.subview_header(t("空间", "Spaces"), cx))
            .child(menu_separator())
            .children(
                snap.spaces
                    .iter()
                    .map(|space| self.render_space_row(space, false, cx)),
            )
            .child(menu_separator())
            .when(!snap.is_private, |col| {
                col.child(self.action_row(
                    ActionRowSpec {
                        id: "hub-new-space",
                        icon: icon("plus", rgba(colors().text_dim)).into_any_element(),
                        label: t("新建空间", "New Space").into(),
                        right: None,
                        enabled: true,
                        action: HubAction::NewSpace,
                        close: true,
                    },
                    cx,
                ))
                .child(self.action_row(
                    ActionRowSpec {
                        id: "hub-edit-space",
                        icon: icon("pencil", rgba(colors().text_dim)).into_any_element(),
                        label: t("编辑当前空间", "Edit Current Space").into(),
                        right: None,
                        enabled: true,
                        action: HubAction::EditCurrentSpace,
                        close: true,
                    },
                    cx,
                ))
            })
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-all-overview",
                    icon: icon("layout-columns", rgba(colors().text_dim)).into_any_element(),
                    label: t("空间概览", "Spaces Overview").into(),
                    right: None,
                    enabled: true,
                    action: HubAction::OpenSpacesOverview,
                    close: true,
                },
                cx,
            ))
    }

    fn render_tools_view(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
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

        div()
            .flex()
            .flex_col()
            .child(self.subview_header(t("扩展与工具", "Extensions & Tools"), cx))
            .child(menu_separator())
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-quick-extensions",
                    icon: icon("puzzle", rgba(colors().text_dim)).into_any_element(),
                    label: t("扩展程序", "Extensions").into(),
                    right: None,
                    enabled: true,
                    action: HubAction::ManageExtensions,
                    close: true,
                },
                cx,
            ))
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-quick-passwords",
                    icon: icon("key", rgba(colors().text_dim)).into_any_element(),
                    label: t("密码", "Passwords").into(),
                    right: None,
                    enabled: !snap.is_private,
                    action: HubAction::OpenPasswords,
                    close: true,
                },
                cx,
            ))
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
                ActionRowSpec {
                    id: "hub-quick-import",
                    icon: icon("external-link", rgba(colors().text_dim)).into_any_element(),
                    label: t("导入数据", "Import Data").into(),
                    right: None,
                    enabled: true,
                    action: HubAction::OpenImport,
                    close: true,
                },
                cx,
            ))
            .child(menu_separator())
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-footer-sidebar",
                    icon: icon(sidebar_icon, rgba(colors().text_dim)).into_any_element(),
                    label: sidebar_label.into(),
                    right: Some(shortcut_label("⌘S")),
                    enabled: true,
                    action: HubAction::ToggleSidebar,
                    close: false,
                },
                cx,
            ))
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-footer-devtools",
                    icon: icon("code", rgba(colors().text_dim)).into_any_element(),
                    label: t("开发者工具", "Developer Tools").into(),
                    right: Some(shortcut_label("⌥⌘I")),
                    enabled: true,
                    action: HubAction::OpenDevTools,
                    close: true,
                },
                cx,
            ))
    }

    fn render_agents_view(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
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
                            .child(t("活跃的 Agent 空间", "Active Agent Spaces")),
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
                        t("暂无活跃的 Agent 空间", "No active agent spaces")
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
                        let space_index = agent.space_index;
                        let pause_label = if agent.paused {
                            t("继续", "Resume")
                        } else {
                            t("暂停", "Pause")
                        };
                        div()
                            .id(("hub-agent-space", space_id))
                            .p(px(7.))
                            .rounded(px(8.))
                            .bg(rgba(colors().glass))
                            .border_1()
                            .border_color(rgba(colors().stroke))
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
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .size(px(7.))
                                                    .flex_none()
                                                    .rounded_full()
                                                    .bg(rgba(agent.state_color)),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgba(colors().text))
                                                    .child(SharedString::from(format!(
                                                        "{} · {}",
                                                        agent.agent_name, agent.space_name
                                                    ))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded_full()
                                                    .bg(rgba(rail_bg()))
                                                    .text_xs()
                                                    .text_color(rgba(colors().text_dim))
                                                    .child(agent.state_label),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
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
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        chip_button(
                                            "hub-agent-view",
                                            t("查看空间", "View Space"),
                                            false,
                                            true,
                                        )
                                        .id(("hub-agent-view", space_id))
                                        .h(px(22.))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.trigger(
                                                HubAction::SwitchSpace(space_index),
                                                true,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(t("查看", "View")),
                                    )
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

        div()
            .flex()
            .flex_col()
            .child(self.subview_header(t("Agent 桥接", "Agent Bridge"), cx))
            .child(menu_separator())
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
                    icon: icon("settings", rgba(colors().text_dim)).into_any_element(),
                    label: t("Agent 设置", "Agent Settings").into(),
                    right: Some(chevron_right()),
                    enabled: true,
                    action: HubAction::OpenAgentsSettings,
                    close: true,
                },
                cx,
            ))
            .child(menu_separator())
            .child(spaces_section)
            .child(menu_separator())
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
    ) -> impl IntoElement {
        let has_finished = downloads.iter().any(|item| !item.is_active());
        div()
            .flex()
            .flex_col()
            .child(self.subview_header(t("下载", "Downloads"), cx))
            .child(menu_separator())
            .child(if downloads.is_empty() {
                div()
                    .py_5()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .child(icon("download", rgba(colors().text_faint)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(colors().text_dim))
                            .child(t("暂无下载", "No downloads yet")),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(
                        downloads
                            .iter()
                            .map(|item| self.render_download_row(item, false, cx)),
                    )
                    .into_any_element()
            })
            .child(menu_separator())
            .when(has_finished, |col| {
                col.child(self.action_row(
                    ActionRowSpec {
                        id: "hub-clear-downloads",
                        icon: icon("trash", rgba(colors().text_dim)).into_any_element(),
                        label: t("清除已完成", "Clear Finished").into(),
                        right: None,
                        enabled: true,
                        action: HubAction::ClearFinishedDownloads,
                        close: false,
                    },
                    cx,
                ))
            })
            .child(self.action_row(
                ActionRowSpec {
                    id: "hub-open-downloads",
                    icon: icon("download", rgba(colors().text_dim)).into_any_element(),
                    label: t("全部下载", "All Downloads").into(),
                    right: Some(shortcut_label("⌘⇧J")),
                    enabled: true,
                    action: HubAction::OpenDownloadsPage,
                    close: true,
                },
                cx,
            ))
    }

    fn render_space_row(
        &self,
        space: &HubSpaceSummary,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let index = space.index;
        let tabs_text = if !compact && space.sleeping_count > 0 {
            tf(
                || {
                    format!(
                        "{} 个标签页 · {} 个已休眠",
                        space.tab_count, space.sleeping_count
                    )
                },
                || {
                    format!(
                        "{} tabs · {} sleeping",
                        space.tab_count, space.sleeping_count
                    )
                },
            )
        } else {
            tf(
                || format!("{} 个标签页", space.tab_count),
                || format!("{} tabs", space.tab_count),
            )
        };
        div()
            .id(ElementId::NamedInteger("hub-space-row".into(), space.id))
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
                            .text_xs()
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
                                .text_size(px(10.))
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
                                .text_size(px(10.))
                                .text_color(rgba(colors().text_faint))
                                .child(SharedString::from(space.profile_label.clone())),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgba(colors().text_faint))
                            .child(SharedString::from(tabs_text)),
                    ),
            )
            .into_any_element()
    }

    fn render_download_row(
        &self,
        item: &DownloadItem,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
            compact,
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
        let has_space_alert = snap
            .spaces
            .iter()
            .any(|s| s.delivered_unread || s.needs_attention);

        let extra_y = crate::browser::top_tabs::top_tabs_extra_y(
            crate::settings::current().tab_bar_layout == crate::settings::TabBarLayout::Top,
        );
        let max_h = hub_panel_max_height(f32::from(window.viewport_size().height) - extra_y);

        let body = match self.active_tab {
            HubTab::Overview => self
                .render_root_menu(&snap, active_downloads, has_space_alert, cx)
                .into_any_element(),
            HubTab::Spaces => self.render_spaces_view(&snap, cx).into_any_element(),
            HubTab::Agents => self.render_agents_view(&snap, cx).into_any_element(),
            HubTab::Downloads => self
                .render_downloads_view(&recent_downloads, cx)
                .into_any_element(),
            HubTab::Tools => self.render_tools_view(&snap, cx).into_any_element(),
        };

        let panel = menu_surface()
            .absolute()
            .top(px(crate::browser::top_tabs::toolbar_anchor_base_y() + 6.))
            .right(px(SIDEBAR_PAD_X))
            .w(px(HUB_WIDTH))
            .max_h(px(max_h))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("hub-scroll-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(body),
            );

        crate::ui::dismissible_backdrop(&self.focus, cx, |this, window, cx| {
            this.finish(false, window, cx)
        })
        .child(panel)
        .into_any_element()
    }
}

use crate::ui::{chip_btn as chip_button, icon_btn};

fn small_action(id: impl Into<ElementId>, label: &'static str, enabled: bool) -> Stateful<Div> {
    icon_btn(id, 20., 5., label, enabled)
}

fn shortcut_label(keys: &'static str) -> AnyElement {
    div()
        .text_xs()
        .text_color(rgba(colors().text_faint))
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
    let label = label.into();
    let base = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .h(px(30.))
        .px(px(8.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .text_xs()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .size(px(16.))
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
        });

    if enabled {
        base.cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
    } else {
        base.opacity(0.45)
    }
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
        let agent_needs_attention = self
            .spaces
            .iter()
            .any(|s| s.control.as_ref().is_some_and(|c| c.needs_attention()));
        let has_delivered_unread = self.spaces.iter().any(|s| s.delivered_unread);
        let badge_color = hub_button_badge_color(
            active_downloads,
            agent_needs_attention,
            has_delivered_unread,
            colors().accent,
        );
        let open = self.is_hub_open();

        div()
            .id("browser-hub-button")
            .role(Role::Button)
            .aria_label(t("浏览器控制中心", "Browser Hub"))
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded_full()
            .bg(rgba(if open {
                pill_active_bg()
            } else {
                colors().glass
            }))
            .border_1()
            .border_color(rgba(if open { ring_active() } else { colors().stroke }))
            .cursor_pointer()
            .hover(|style| {
                style
                    .bg(rgba(colors().glass_hover))
                    .border_color(rgba(ring_active()))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.toggle_hub(window, cx);
            }))
            .child(icon("dots", rgba(colors().text_dim)))
            .when_some(badge_color, |btn, dot| {
                btn.child(
                    div()
                        .absolute()
                        .top(px(-1.))
                        .right(px(-1.))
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
        if self.spaces_overview || self.overview_opening {
            self.close_spaces_overview(window, cx);
        }
        let initial_snap = HubSnapshot::from_window(self, cx);
        let browser_entity = cx.entity();
        let hub = cx.new(|cx| BrowserHub::new(browser_entity, initial_tab, initial_snap, cx));
        let opened = crate::ui::open_popup_overlay(window, cx, true, &hub, |hub, window, cx| {
            hub.attach(window, cx)
        });
        match opened {
            Ok(handle) => {
                let sub = cx.subscribe_in(&hub, window, |this, _, event, window, cx| match event {
                    HubEvent::Dismissed { deactivated } => {
                        this.close_hub(cx);
                        if *deactivated {
                            this.page_ui.hub_closed_at = Some(Instant::now());
                        } else {
                            window.activate_window();
                            this.focus_page(window, cx);
                        }
                        cx.notify();
                    }
                    HubEvent::Action { action, close } => {
                        let action = action.clone();
                        let close = *close;
                        if close {
                            this.close_hub(cx);
                            window.activate_window();
                        }
                        this.handle_hub_action(action, close, window, cx);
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
            HubAction::EditCurrentSpace => self.open_space_dialog(true, true, window, cx),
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
    fn panel_height_clamps_for_min_and_large_windows() {
        assert_eq!(hub_panel_max_height(480.), 412.);
        assert_eq!(hub_panel_max_height(200.), 260.);
        assert_eq!(hub_panel_max_height(1200.), 600.);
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
    fn hub_button_badge_prioritizes_download_then_attention_then_unread() {
        assert_eq!(
            hub_button_badge_color(2, true, true, 0x112233ff),
            Some(0x112233ff)
        );
        assert_eq!(
            hub_button_badge_color(0, true, true, 0x112233ff),
            Some(AGENT_WAIT)
        );
        assert_eq!(
            hub_button_badge_color(0, false, true, 0x112233ff),
            Some(AGENT_AURORA_A)
        );
        assert_eq!(hub_button_badge_color(0, false, false, 0x112233ff), None);
    }

    #[test]
    fn hub_width_and_activity_filters_and_formatters() {
        assert_eq!(HUB_WIDTH, 290.);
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
}
