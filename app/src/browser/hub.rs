//! The top-right Browser Hub popover: a unified control center for profile
//! & Google Account access, Space switching, live/recent downloads, page
//! quick controls, common destinations, and local BYO-Agent bridge status.
//!
//! Rendered as a transparent `WindowKind::PopUp` laid over the browser window
//! (like `site_info`), because GPUI cannot draw over CEF's windowed NSView.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    div, prelude::*, px, relative, rgb, rgba, AnyElement, App, Context, Div, ElementId,
    EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Role, SharedString, Stateful,
    Subscription, Task, WeakEntity, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions,
};
use gpui_cef::{DownloadAction, DownloadState, Zoom};

use super::{
    agent::{self, AGENT_AURORA_A, AGENT_WAIT},
    close_overlay, BrowserWindow, SIDEBAR_PAD_X,
};
use crate::{
    agent::audit::{self, ActivityEntry},
    downloads::{Downloads, Item as DownloadItem},
    settings,
    style::*,
};

const HUB_WIDTH: f32 = 380.;
const HUB_RECENT_DOWNLOAD_LIMIT: usize = 10;
const HUB_OVERVIEW_SPACES_LIMIT: usize = 4;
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
    OpenGoogleAccount,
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

/// True when `url` is a Google Account sign-in or account management host.
pub(super) fn is_google_account_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        host.as_str(),
        "accounts.google.com" | "myaccount.google.com"
    )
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
        return "now".to_string();
    }
    let secs = (now_ms - ts_ms) / 1000;
    if secs < 2 {
        "now".to_string()
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h", secs / 3600)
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
    profile_label: String,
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
        let profile_label = if is_private {
            "Private Window".to_string()
        } else {
            active_space
                .profile
                .clone()
                .unwrap_or_else(|| "Main Profile".to_string())
        };
        let current_space_name = if active_space.name.trim().is_empty() {
            "Untitled".to_string()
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
                    "Untitled".to_string()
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
                        finished: state_label == "Finished",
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
            profile_label,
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
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.finish(true, window, cx);
            }
        });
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

    fn render_header(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .pt_3()
            .pb_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(26.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(rgba(pill_active_bg()))
                            .border_1()
                            .border_color(rgba(if snap.is_private {
                                colors().stroke
                            } else {
                                agent::with_alpha(snap.current_space_accent, 0x99)
                            }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(
                                if snap.is_private { "eye-off" } else { "users" },
                                rgba(colors().text),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgba(colors().text))
                                    .child(SharedString::from(snap.profile_label.clone())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgba(colors().text_faint))
                                    .child(SharedString::from(snap.current_space_name.clone())),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        pill_button("hub-header-google", "Google Account")
                            .px(px(8.))
                            .h(px(26.))
                            .gap(px(5.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::OpenGoogleAccount, true, window, cx);
                            }))
                            .child(icon("brand-google", rgba(colors().text)))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(colors().text))
                                    .child("Google"),
                            ),
                    )
                    .when(!snap.is_private, |row| {
                        row.child(
                            pill_button("hub-header-edit-space", "Edit Space & Profile")
                                .size(px(26.))
                                .justify_center()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::EditCurrentSpace, true, window, cx);
                                }))
                                .child(icon("adjustments-horizontal", rgba(colors().text_dim))),
                        )
                    }),
            )
    }

    fn render_tabs(
        &self,
        active_downloads: usize,
        has_space_alert: bool,
        agent_spaces_count: usize,
        agent_needs_attention: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab_pill = |id: &'static str,
                        tab: HubTab,
                        label: String,
                        dot_color: Option<u32>,
                        cx: &mut Context<Self>| {
            let active = self.active_tab == tab;
            div()
                .id(id)
                .role(Role::Tab)
                .aria_label(SharedString::from(label.clone()))
                .flex_1()
                .h(px(24.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .cursor_pointer()
                .text_xs()
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(rgba(if active {
                    colors().text
                } else {
                    colors().text_dim
                }))
                .when(active, |el| el.bg(rgba(pill_active_bg())))
                .when(!active, |el| el.hover(|s| s.bg(rgba(colors().glass_hover))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_tab = tab;
                    this.sync_activity_polling(cx);
                    cx.notify();
                }))
                .child(SharedString::from(label))
                .when_some(dot_color, |el, color| {
                    el.child(div().size(px(5.)).rounded_full().bg(rgba(color)))
                })
        };

        let agents_label = if agent_spaces_count > 0 {
            format!("Agents ({agent_spaces_count})")
        } else {
            "Agents".to_string()
        };
        let agents_dot = if agent_needs_attention {
            Some(AGENT_WAIT)
        } else if agent_spaces_count > 0 {
            Some(AGENT_AURORA_A)
        } else {
            None
        };
        let downloads_label = if active_downloads > 0 {
            format!("Downloads ({active_downloads})")
        } else {
            "Downloads".to_string()
        };

        div().px_3().pb_2().child(
            div()
                .p(px(2.))
                .rounded(px(9.))
                .bg(rgba(rail_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .flex()
                .items_center()
                .gap(px(2.))
                .child(tab_pill(
                    "hub-tab-overview",
                    HubTab::Overview,
                    "Hub".into(),
                    None,
                    cx,
                ))
                .child(tab_pill(
                    "hub-tab-spaces",
                    HubTab::Spaces,
                    "Spaces".into(),
                    has_space_alert.then_some(AGENT_AURORA_A),
                    cx,
                ))
                .child(tab_pill(
                    "hub-tab-agents",
                    HubTab::Agents,
                    agents_label,
                    agents_dot,
                    cx,
                ))
                .child(tab_pill(
                    "hub-tab-downloads",
                    HubTab::Downloads,
                    downloads_label,
                    (active_downloads > 0).then_some(colors().accent),
                    cx,
                )),
        )
    }

    fn render_overview_tab(
        &self,
        snap: &HubSnapshot,
        downloads: &[DownloadItem],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let adblock_label = if snap.adblock_enabled {
            if snap.adblock_blocked > 0 {
                format!("Adblock · {}", snap.adblock_blocked)
            } else {
                "Adblock On".to_string()
            }
        } else {
            "Adblock Off".to_string()
        };

        let page_controls = section_card()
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
                            .gap(px(2.))
                            .h(px(26.))
                            .px(px(4.))
                            .rounded(px(7.))
                            .bg(rgba(colors().glass))
                            .border_1()
                            .border_color(rgba(if snap.is_private {
                                colors().stroke
                            } else {
                                agent::with_alpha(snap.current_space_accent, 0x99)
                            }))
                            .child(
                                small_action("hub-zoom-out", "Zoom Out", snap.has_page)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.trigger(HubAction::ZoomOut, false, window, cx);
                                    }))
                                    .child(icon("minus", rgba(colors().text_dim))),
                            )
                            .child(
                                div()
                                    .id("hub-zoom-reset")
                                    .role(Role::Button)
                                    .aria_label("Reset Zoom")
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
                                                this.trigger(
                                                    HubAction::ZoomReset,
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            }))
                                    })
                                    .child(SharedString::from(snap.zoom_percent.clone())),
                            )
                            .child(
                                small_action("hub-zoom-in", "Zoom In", snap.has_page)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.trigger(HubAction::ZoomIn, false, window, cx);
                                    }))
                                    .child(icon("plus", rgba(colors().text_dim))),
                            ),
                    )
                    .child(
                        chip_button(
                            "hub-adblock-toggle",
                            "Toggle Space Adblock",
                            snap.adblock_enabled,
                            true,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.trigger(HubAction::ToggleSpaceAdblock, false, window, cx);
                        }))
                        .child(div().size(px(6.)).rounded_full().bg(rgba(
                            if snap.adblock_enabled {
                                colors().accent
                            } else {
                                colors().text_faint
                            },
                        )))
                        .child(SharedString::from(adblock_label)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        chip_button("hub-split-view", "Split View", snap.split_active, true)
                            .flex_1()
                            .justify_center()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::ToggleSplitView, true, window, cx);
                            }))
                            .child(icon("layout-columns", rgba(colors().text_dim)))
                            .child("Split"),
                    )
                    .child(
                        chip_button("hub-reader-mode", "Reader Mode", false, snap.can_reader)
                            .flex_1()
                            .justify_center()
                            .when(snap.can_reader, |el| {
                                el.on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::StartReaderMode, true, window, cx);
                                }))
                            })
                            .child(icon("book", rgba(colors().text_dim)))
                            .child("Reader"),
                    )
                    .child(
                        chip_button("hub-site-info", "Site Info", false, snap.has_page)
                            .flex_1()
                            .justify_center()
                            .when(snap.has_page, |el| {
                                el.on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::OpenSiteInfo, true, window, cx);
                                }))
                            })
                            .child(icon(
                                if snap.page_insecure {
                                    "alert-triangle"
                                } else {
                                    "lock"
                                },
                                rgba(if snap.page_insecure {
                                    AGENT_WAIT
                                } else {
                                    colors().text_dim
                                }),
                            ))
                            .child("Site Info"),
                    ),
            )
            .child(
                chip_button(
                    "hub-pin-context",
                    if snap.pinned_for_agents {
                        "Unpin from Agents (MCP)"
                    } else {
                        "Pin for Agents (MCP)"
                    },
                    snap.pinned_for_agents,
                    snap.has_page && !snap.is_private,
                )
                .w_full()
                .justify_center()
                .when(snap.has_page && !snap.is_private, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| {
                        this.trigger(HubAction::PinContextForAgent, true, window, cx);
                    }))
                })
                .child(icon(
                    "map-pin",
                    rgba(if snap.pinned_for_agents {
                        colors().accent
                    } else {
                        colors().text_dim
                    }),
                ))
                .child(if snap.pinned_for_agents {
                    "Pinned for Agents (MCP)"
                } else {
                    "Pin for Agents (MCP)"
                }),
            );

        let spaces_section = (!snap.is_private || snap.spaces.len() > 1).then(|| {
            let mut preview: Vec<&HubSpaceSummary> = snap.spaces.iter().collect();
            preview.sort_by_key(|s| {
                (
                    !s.is_active,
                    !s.needs_attention,
                    !s.delivered_unread,
                    s.index,
                )
            });
            preview.truncate(HUB_OVERVIEW_SPACES_LIMIT);

            section_card()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(section_title("Spaces"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(link_text("hub-spaces-all", "All →").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.active_tab = HubTab::Spaces;
                                        cx.notify();
                                    },
                                )))
                                .child(link_text("hub-spaces-overview", "Overview").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.trigger(
                                            HubAction::OpenSpacesOverview,
                                            true,
                                            window,
                                            cx,
                                        );
                                    }),
                                )),
                        ),
                )
                .children(
                    preview
                        .into_iter()
                        .map(|space| self.render_space_row(space, true, cx)),
                )
        });

        let downloads_preview =
            section_card()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(section_title("Downloads"))
                        .child(link_text("hub-downloads-more", "View all →").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.active_tab = HubTab::Downloads;
                                cx.notify();
                            }),
                        )),
                )
                .child(match downloads.first() {
                    Some(item) => self.render_download_row(item, true, cx),
                    None => div()
                        .py(px(2.))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child("No recent downloads")
                        .into_any_element(),
                });

        let quick_tiles = [
            QuickTile {
                id: "hub-quick-google",
                icon_name: "brand-google",
                label: "Google Account",
                shortcut: None,
                enabled: true,
                action: HubAction::OpenGoogleAccount,
            },
            QuickTile {
                id: "hub-quick-history",
                icon_name: "history",
                label: "History",
                shortcut: Some("⌘Y"),
                enabled: true,
                action: HubAction::OpenHistory,
            },
            QuickTile {
                id: "hub-quick-passwords",
                icon_name: "key",
                label: "Passwords",
                shortcut: None,
                enabled: !snap.is_private,
                action: HubAction::OpenPasswords,
            },
            QuickTile {
                id: "hub-quick-extensions",
                icon_name: "puzzle",
                label: "Extensions",
                shortcut: None,
                enabled: true,
                action: HubAction::ManageExtensions,
            },
            QuickTile {
                id: "hub-quick-private",
                icon_name: "eye-off",
                label: "Private Window",
                shortcut: Some("⌘⇧N"),
                enabled: true,
                action: HubAction::NewPrivateWindow,
            },
            QuickTile {
                id: "hub-quick-import",
                icon_name: "external-link",
                label: "Import Data",
                shortcut: None,
                enabled: true,
                action: HubAction::OpenImport,
            },
        ];
        let quick_grid = div().flex().flex_wrap().gap(px(6.)).children(
            quick_tiles
                .into_iter()
                .map(|tile| self.quick_tile(tile, cx)),
        );

        let agent_status = if !snap.agents_enabled {
            "Off".to_string()
        } else if snap.agent_spaces_count > 0 {
            format!("{} active", snap.agent_spaces_count)
        } else if snap.agents_quiet {
            "Ready · Quiet".to_string()
        } else {
            "Ready".to_string()
        };

        let agent_strip = section_card().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(rgba(
                            if snap.agents_enabled {
                                AGENT_AURORA_A
                            } else {
                                colors().text_faint
                            },
                        )))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgba(colors().text))
                                .child("Agent Bridge"),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(colors().text_faint))
                                .child(SharedString::from(agent_status)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.))
                        .when(snap.agents_enabled, |row| {
                            row.child(
                                chip_button(
                                    "hub-agent-quiet",
                                    "Toggle Quiet Mode",
                                    snap.agents_quiet,
                                    true,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::ToggleAgentsQuiet, false, window, cx);
                                }))
                                .child("Quiet"),
                            )
                        })
                        .child(
                            link_text("hub-agent-configure", "Config").on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.trigger(HubAction::OpenAgentsSettings, true, window, cx);
                                },
                            )),
                        ),
                ),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(page_controls)
            .children(spaces_section)
            .child(downloads_preview)
            .child(quick_grid)
            .child(agent_strip)
    }

    fn render_spaces_tab(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                section_card().gap(px(3.)).children(
                    snap.spaces
                        .iter()
                        .map(|space| self.render_space_row(space, false, cx)),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(!snap.is_private, |row| {
                        row.child(
                            chip_button("hub-new-space", "New Space", false, true)
                                .flex_1()
                                .justify_center()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::NewSpace, true, window, cx);
                                }))
                                .child(icon("plus", rgba(colors().text_dim)))
                                .child("New Space"),
                        )
                        .child(
                            chip_button("hub-edit-space", "Edit Space", false, true)
                                .flex_1()
                                .justify_center()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger(HubAction::EditCurrentSpace, true, window, cx);
                                }))
                                .child(icon("pencil", rgba(colors().text_dim)))
                                .child("Edit"),
                        )
                    })
                    .child(
                        chip_button("hub-all-overview", "Spaces Overview", false, true)
                            .flex_1()
                            .justify_center()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::OpenSpacesOverview, true, window, cx);
                            }))
                            .child("Overview"),
                    ),
            )
    }

    fn render_agents_tab(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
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

        let spaces_section = section_card()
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
                            .child("Active Agent Spaces"),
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
                    .py_2()
                    .text_xs()
                    .text_color(rgba(colors().text_faint))
                    .child(if snap.agents_enabled {
                        "No active agent spaces"
                    } else {
                        "Agent bridge is disabled in Settings"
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
                        let pause_label = if agent.paused { "Resume" } else { "Pause" };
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
                                        chip_button("hub-agent-view", "View Space", false, true)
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
                                            .child("View"),
                                    )
                                    .child(
                                        chip_button(
                                            "hub-agent-pip",
                                            "Toggle Agent PiP",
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
                                        .child("PiP"),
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
                                        chip_button("hub-agent-stop", "Stop Agent", false, true)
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
                                            .child("Stop"),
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
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(filter_pill("hub-act-all", "All", ActivityFilter::All, cx))
                    .child(filter_pill(
                        "hub-act-errors",
                        "Errors",
                        ActivityFilter::Errors,
                        cx,
                    ))
                    .child(filter_pill(
                        "hub-act-space",
                        "Current",
                        ActivityFilter::CurrentSpace,
                        cx,
                    )),
            )
            .child(
                chip_button("hub-act-clear", "Clear", false, !entries.is_empty())
                    .h(px(22.))
                    .when(!entries.is_empty(), |btn| {
                        btn.on_click(cx.listener(|this, _, window, cx| {
                            this.trigger(HubAction::ClearAgentActivity, false, window, cx);
                        }))
                    })
                    .child("Clear"),
            );

        let timeline_section = section_card().gap(px(4.)).child(if entries.is_empty() {
            div()
                .py_4()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .child("No agent activity yet"),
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
                        .or_else(|| (!entry.ok).then_some(entry.error_code.as_deref()).flatten())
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
            .gap(px(8.))
            .child(spaces_section)
            .child(filter_bar)
            .child(timeline_section)
    }

    fn render_downloads_tab(
        &self,
        downloads: &[DownloadItem],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_finished = downloads.iter().any(|item| !item.is_active());
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(if downloads.is_empty() {
                section_card()
                    .py_5()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .child(icon("download", rgba(colors().text_faint)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(colors().text_dim))
                            .child("No downloads yet"),
                    )
                    .into_any_element()
            } else {
                section_card()
                    .gap(px(4.))
                    .children(
                        downloads
                            .iter()
                            .map(|item| self.render_download_row(item, false, cx)),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(if has_finished {
                        chip_button("hub-clear-downloads", "Clear Finished", false, true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::ClearFinishedDownloads, false, window, cx);
                            }))
                            .child("Clear Finished")
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        chip_button("hub-open-downloads", "All Downloads", false, true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger(HubAction::OpenDownloadsPage, true, window, cx);
                            }))
                            .child("All Downloads ⌘⇧J"),
                    ),
            )
    }

    fn render_space_row(
        &self,
        space: &HubSpaceSummary,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let index = space.index;
        let tabs_text = if !compact && space.sleeping_count > 0 {
            format!(
                "{} tabs · {} sleeping",
                space.tab_count, space.sleeping_count
            )
        } else {
            format!("{} tabs", space.tab_count)
        };
        div()
            .id(ElementId::NamedInteger("hub-space-row".into(), space.id))
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Switch to {}", space.name)))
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
                                    "Needs you"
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
                ("player-play", DownloadAction::Resume, "Resume Download")
            } else {
                ("player-pause", DownloadAction::Pause, "Pause Download")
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
                    "Cancel Download",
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
                "Show in Finder",
                true,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.trigger(HubAction::RevealDownload(key), false, window, cx);
            }))
            .child(icon("folder", rgba(colors().text_dim)))
            .into_any_element()]
        };

        div()
            .id(ElementId::NamedInteger("hub-dl-row".into(), key))
            .role(Role::Group)
            .px(px(6.))
            .py(px(if compact { 3. } else { 5. }))
            .rounded(px(7.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(icon("download", rgba(colors().text_dim)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(colors().text))
                                    .child(SharedString::from(item.name())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(10.))
                                    .text_color(rgba(colors().text_faint))
                                    .child(SharedString::from(item.status())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(2.))
                            .children(controls),
                    ),
            )
            .when(active, |row| {
                let done = item.progress().unwrap_or(0.);
                row.child(
                    div()
                        .h(px(3.))
                        .w_full()
                        .rounded(px(2.))
                        .bg(rgba(colors().stroke))
                        .child(
                            div()
                                .h_full()
                                .w(relative(done))
                                .rounded(px(2.))
                                .bg(rgba(colors().accent)),
                        ),
                )
            })
            .into_any_element()
    }

    fn quick_tile(&self, tile: QuickTile, cx: &mut Context<Self>) -> impl IntoElement {
        let QuickTile {
            id,
            icon_name,
            label,
            shortcut,
            enabled,
            action,
        } = tile;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .w(px(155.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(9.))
            .bg(rgba(rail_bg()))
            .border_1()
            .border_color(rgba(colors().stroke))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(|s| {
                        s.bg(rgba(colors().glass_hover))
                            .border_color(rgba(ring_active()))
                    })
                    .active(|s| s.bg(rgba(colors().glass_active)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.trigger(action.clone(), true, window, cx);
                    }))
            })
            .when(!enabled, |el| el.opacity(0.45))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(icon(icon_name, rgba(colors().text_dim)))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text))
                            .child(label),
                    ),
            )
            .when_some(shortcut, |el, keys| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.))
                        .text_color(rgba(colors().text_faint))
                        .child(keys),
                )
            })
    }

    fn render_footer(&self, snap: &HubSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let footer_btn = |id: &'static str,
                          icon_name: &'static str,
                          label: &'static str,
                          action: HubAction,
                          close: bool,
                          cx: &mut Context<Self>| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .px(px(8.))
                .py(px(5.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .hover(|s| {
                    s.bg(rgba(colors().glass_hover))
                        .text_color(rgba(colors().text))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.trigger(action.clone(), close, window, cx);
                }))
                .child(icon(icon_name, rgba(colors().text_dim)))
                .child(label)
        };

        div()
            .px_3()
            .py(px(7.))
            .border_t_1()
            .border_color(rgba(colors().stroke))
            .flex()
            .items_center()
            .justify_between()
            .child(footer_btn(
                "hub-footer-sidebar",
                if snap.sidebar_open {
                    "layout-sidebar-left-collapse"
                } else {
                    "layout-sidebar-left-expand"
                },
                "Sidebar",
                HubAction::ToggleSidebar,
                false,
                cx,
            ))
            .child(footer_btn(
                "hub-footer-devtools",
                "code",
                "DevTools",
                HubAction::OpenDevTools,
                true,
                cx,
            ))
            .child(footer_btn(
                "hub-footer-settings",
                "settings",
                "Settings",
                HubAction::OpenSettings,
                true,
                cx,
            ))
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
        let agent_needs_attention = snap.spaces.iter().any(|s| s.needs_attention);

        let max_h = hub_panel_max_height(f32::from(window.viewport_size().height));

        let body = match self.active_tab {
            HubTab::Overview => self
                .render_overview_tab(&snap, &recent_downloads, cx)
                .into_any_element(),
            HubTab::Spaces => self.render_spaces_tab(&snap, cx).into_any_element(),
            HubTab::Agents => self.render_agents_tab(&snap, cx).into_any_element(),
            HubTab::Downloads => self
                .render_downloads_tab(&recent_downloads, cx)
                .into_any_element(),
        };

        let panel = floating_glass()
            .absolute()
            .top(px(TITLEBAR_HEIGHT + 6.))
            .right(px(SIDEBAR_PAD_X))
            .w(px(HUB_WIDTH))
            .max_h(px(max_h))
            .rounded(px(14.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(rgba(colors().text))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.render_header(&snap, cx))
            .child(self.render_tabs(
                active_downloads,
                has_space_alert,
                snap.agent_spaces_count,
                agent_needs_attention,
                cx,
            ))
            .child(
                div()
                    .id("hub-scroll-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_3()
                    .child(body),
            )
            .child(self.render_footer(&snap, cx));

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.finish(false, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish(false, window, cx)),
            )
            .child(panel)
            .into_any_element()
    }
}

struct QuickTile {
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    shortcut: Option<&'static str>,
    enabled: bool,
    action: HubAction,
}

fn section_card() -> Div {
    div()
        .p(px(8.))
        .rounded(px(10.))
        .bg(rgba(rail_bg()))
        .border_1()
        .border_color(rgba(colors().stroke))
        .flex()
        .flex_col()
}

fn section_title(label: &'static str) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgba(colors().text_dim))
        .child(label)
}

fn link_text(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .px(px(5.))
        .py(px(2.))
        .rounded(px(5.))
        .text_size(px(11.))
        .text_color(rgba(colors().text_dim))
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgba(colors().glass_hover))
                .text_color(rgba(colors().text))
        })
        .child(label)
}

fn pill_button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .rounded_full()
        .bg(rgba(colors().glass))
        .border_1()
        .border_color(rgba(colors().stroke))
        .flex()
        .items_center()
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgba(colors().glass_hover))
                .border_color(rgba(ring_active()))
        })
        .active(|s| s.bg(rgba(colors().glass_active)))
}

fn chip_button(
    id: &'static str,
    label: &'static str,
    active: bool,
    enabled: bool,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .h(px(26.))
        .px(px(8.))
        .rounded(px(7.))
        .bg(rgba(if active {
            pill_active_bg()
        } else {
            colors().glass
        }))
        .border_1()
        .border_color(rgba(if active {
            ring_active()
        } else {
            colors().stroke
        }))
        .flex()
        .items_center()
        .gap(px(5.))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(if enabled {
            colors().text
        } else {
            colors().text_faint
        }));
    if enabled {
        base.cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
    } else {
        base.opacity(0.5)
    }
}

fn small_action(id: impl Into<ElementId>, label: &'static str, enabled: bool) -> Stateful<Div> {
    let base = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .size(px(20.))
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center();
    if enabled {
        base.cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .active(|s| s.bg(rgba(colors().glass_active)))
    } else {
        base.opacity(0.4)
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
            .aria_label("Browser Hub")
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
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(window.bounds())),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: window.display(cx).map(|display| display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let over = crate::window_chrome::screen_frame(window);
        let opened = cx.open_window(options, {
            let hub = hub.clone();
            move |window, cx| {
                crate::window_chrome::lay_over(window, over, cx);
                hub.update(cx, |hub, cx| hub.attach(window, cx));
                hub
            }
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
            HubAction::OpenGoogleAccount => self.open_google_account(window, cx),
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
                None => self.show_toast("A private window could not start", cx),
            },
            HubAction::ToggleAgentsQuiet => self.toggle_agents_quiet(cx),
            HubAction::OpenAgentsSettings => {
                self.open_settings_tab(Some("experimental"), window, cx)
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
                HubAction::OpenSiteInfo | HubAction::EditCurrentSpace | HubAction::NewSpace
            )
        {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    fn open_google_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self
            .space()
            .tabs
            .iter()
            .chain(self.space().favorites.iter())
            .find(|tab| is_google_account_url(&tab.url(cx)))
            .map(|tab| tab.id);
        if let Some(tab_id) = existing {
            self.activate(tab_id, window, cx);
        } else {
            self.show_page("https://accounts.google.com/".to_string(), window, cx);
        }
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
    fn google_account_url_matches_exact_google_hosts_only() {
        assert!(is_google_account_url("https://accounts.google.com/"));
        assert!(is_google_account_url(
            "https://myaccount.google.com/personal-info"
        ));
        assert!(is_google_account_url(
            "HTTPS://Accounts.Google.com:443/ServiceLogin"
        ));
        assert!(!is_google_account_url("https://evil-accounts.google.com/"));
        assert!(!is_google_account_url(
            "https://accounts.google.com.evil.example/"
        ));
        assert!(!is_google_account_url("https://mail.google.com/"));
        assert!(!is_google_account_url("file:///accounts.google.com"));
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
        assert_eq!(HUB_WIDTH, 380.);
        assert_eq!(HubTab::default(), HubTab::Overview);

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
        assert_eq!(format_relative_time_ms(10_000, 10_500), "now");
        assert_eq!(format_relative_time_ms(10_000, 25_000), "15s");
        assert_eq!(format_relative_time_ms(10_000, 190_000), "3m");
        assert_eq!(format_relative_time_ms(10_000, 7_210_000), "2h");
    }
}
