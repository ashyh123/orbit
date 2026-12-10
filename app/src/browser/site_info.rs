//! The site info popover, from the button in the address field: how the page
//! got here, its certificate, and what the site has been allowed.
//!
//! It is a panel window laid over the browser window, like the command bar,
//! because gpui cannot draw over a windowed page.

use gpui::{
    div, prelude::*, px, rgba, App, Bounds, Context, Div, ElementId, EventEmitter, FocusHandle,
    FontWeight, MouseButton, Pixels, Role, SharedString, Stateful, Subscription, Window,
};
use gpui_cef::{PageSecurity, SiteCertificate};

use super::{close_overlay, BrowserWindow};
use crate::{
    site_settings::{self, SitePermission},
    style::*,
    url::display_host,
};

/// How wide the popover is, its margin from the window edge, and its gap
/// below the address bar / titlebar.
const WIDTH: f32 = 320.;
const WINDOW_MARGIN: f32 = 8.;
const ANCHOR_GAP: f32 = 6.;
const MIN_PANEL_HEIGHT: f32 = 160.;
const SECONDS_PER_DAY: i64 = 86_400;

/// Computed position and size constraints for the `#site-info` popover.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SiteInfoLayout {
    x: f32,
    y: f32,
    width: f32,
    max_height: f32,
}

/// Anchors `#site-info` beneath the trailing end of the address pill (where
/// its button lives), clamping position and maximum height to the live window
/// viewport so certificates and site permissions stay visible and scrollable.
fn compute_site_info_layout(
    address: Option<Bounds<Pixels>>,
    viewport_width: f32,
    viewport_height: f32,
) -> SiteInfoLayout {
    let margin = WINDOW_MARGIN;
    let width = WIDTH.min((viewport_width - margin * 2.).max(160.));
    let (raw_x, raw_y) = match address {
        Some(bounds) if f32::from(bounds.size.width) > 0. && f32::from(bounds.size.height) > 0. => {
            let right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
            let bottom = f32::from(bounds.origin.y) + f32::from(bounds.size.height);
            (
                right - width,
                (bottom + ANCHOR_GAP).max(TITLEBAR_HEIGHT + ANCHOR_GAP),
            )
        }
        _ => (
            viewport_width - width - margin,
            TITLEBAR_HEIGHT + ANCHOR_GAP,
        ),
    };
    let max_x = (viewport_width - width - margin).max(margin);
    let x = raw_x.clamp(margin, max_x);

    let min_h = MIN_PANEL_HEIGHT.min((viewport_height - margin * 2.).max(80.));
    let max_y = (viewport_height - margin - min_h).max(margin);
    let y = raw_y.clamp(margin, max_y);
    let max_height = (viewport_height - y - margin).max(min_h);

    SiteInfoLayout {
        x,
        y,
        width,
        max_height,
    }
}

/// Events emitted by the site info popover.
pub(super) enum SiteInfoEvent {
    Dismissed { deactivated: bool },
    ToggleSiteAdblock { host: String },
}

pub(super) struct SiteInfo {
    /// The site, if decisions can be kept for it.
    origin: Option<String>,
    host: String,
    is_web: bool,
    adblock_space_enabled: bool,
    adblock_site_paused: bool,
    adblock_page_blocked: u64,
    connection: Connection,
    certificate: Option<SiteCertificate>,
    permissions: Vec<SitePermission>,
    address_bounds: Option<Bounds<Pixels>>,
    focus: FocusHandle,
    done: bool,
    _activation: Option<Subscription>,
}

impl EventEmitter<SiteInfoEvent> for SiteInfo {}

/// How a page got here, as the user is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Connection {
    icon: &'static str,
    title_zh: &'static str,
    title_en: &'static str,
    detail_zh: &'static str,
    detail_en: &'static str,
}

impl Connection {
    fn title(self) -> &'static str {
        crate::i18n::t(self.title_zh, self.title_en)
    }

    fn detail(self) -> &'static str {
        crate::i18n::t(self.detail_zh, self.detail_en)
    }
}

const NOT_ENCRYPTED: Connection = Connection {
    icon: "alert-triangle",
    title_zh: "连接不安全",
    title_en: "Not secure",
    detail_zh: "发送到此网站的任何内容都可能在传输途中被读取。",
    detail_en: "Anything sent to this site can be read on the way.",
};
const BAD_CERTIFICATE: Connection = Connection {
    icon: "alert-triangle",
    title_zh: "连接不安全",
    title_en: "Not secure",
    detail_zh: "此网站的证书存在问题。",
    detail_en: "This site's certificate has a problem.",
};
const MIXED_CONTENT: Connection = Connection {
    icon: "alert-triangle",
    title_zh: "部分安全",
    title_en: "Partly secure",
    detail_zh: "此页面的部分内容通过未加密的连接加载。",
    detail_en: "Parts of this page came over an unencrypted connection.",
};
const SECURE: Connection = Connection {
    icon: "lock",
    title_zh: "连接安全",
    title_en: "Connection is secure",
    detail_zh: "此页面通过加密连接加载。",
    detail_en: "This page came over an encrypted connection.",
};
const NOT_KNOWN_YET: Connection = Connection {
    icon: "world",
    title_zh: "正在检查此页面",
    title_en: "Checking this page",
    detail_zh: "暂未获取此连接的安全信息。",
    detail_en: "Nothing is known about its connection yet.",
};
const LOCAL_FILE: Connection = Connection {
    icon: "world",
    title_zh: "本机上的文件",
    title_en: "File on this Mac",
    detail_zh: "此页面并非来自网络。",
    detail_en: "This page did not come from the network.",
};
const EXTENSION_PAGE: Connection = Connection {
    icon: "puzzle",
    title_zh: "扩展程序页面",
    title_en: "Extension page",
    detail_zh: "此页面属于某个扩展程序。",
    detail_en: "This page is part of an extension.",
};
const NO_SITE: Connection = Connection {
    icon: "world",
    title_zh: "非网站页面",
    title_en: "No site",
    detail_zh: "此页面并非来自网络。",
    detail_en: "This page did not come from the network.",
};

/// What to say about the page at `url`. A page on its way in has an empty
/// status with nothing wrong in it, and is not called insecure for that.
fn connection(url: &str, security: Option<&PageSecurity>) -> Connection {
    let (scheme, _) = url.split_once(':').unwrap_or_default();
    match scheme.to_ascii_lowercase().as_str() {
        "http" => NOT_ENCRYPTED,
        "file" => LOCAL_FILE,
        "chrome-extension" => EXTENSION_PAGE,
        "https" => match security {
            Some(security) if security.certificate_errors => BAD_CERTIFICATE,
            Some(security) if security.encrypted && security.insecure_content => MIXED_CONTENT,
            Some(security) if security.encrypted => SECURE,
            _ => NOT_KNOWN_YET,
        },
        _ => NO_SITE,
    }
}

impl Connection {
    /// Whatever is typed into this page can be read or tampered with on
    /// the way: shown in the danger color, not the quiet gray of the rest.
    fn is_not_secure(self) -> bool {
        self == NOT_ENCRYPTED || self == BAD_CERTIFICATE
    }

    fn tint(self) -> u32 {
        if self.is_not_secure() {
            colors().danger
        } else {
            colors().text_dim
        }
    }
}

/// The icon and its color that sum up `url`'s connection, for chrome that
/// has room for no more than that (a little window's address).
pub(super) fn connection_mark(url: &str, security: Option<&PageSecurity>) -> (&'static str, u32) {
    let connection = connection(url, security);
    (connection.icon, connection.tint())
}

/// A date as "12 Mar 2027", from seconds since the Unix epoch. In UTC, which
/// is what a certificate's dates are in.
fn format_date(seconds: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // Howard Hinnant's civil_from_days: counts in 400-year eras from a year
    // that starts in March, which puts the leap day last.
    let days = seconds.div_euclid(SECONDS_PER_DAY) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + (month <= 2) as i64;
    crate::i18n::tf(
        || format!("{year}年{month}月{day}日"),
        || format!("{day} {} {year}", MONTHS[(month - 1) as usize]),
    )
}

fn is_web_url(url: &str) -> bool {
    let (scheme, _) = url.split_once(':').unwrap_or_default();
    matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        && gpui_cef::normalize_adblock_host(url).is_some()
}

fn adblock_status_text(
    space_enabled: bool,
    site_paused: bool,
    page_blocked: u64,
    host: &str,
) -> String {
    if !space_enabled {
        crate::i18n::t("在此空间中已关闭", "Off in this Space").to_string()
    } else if site_paused {
        crate::i18n::tf(
            || format!("已在 {host} 上暂停"),
            || format!("Paused on {host}"),
        )
    } else {
        crate::i18n::tf(
            || format!("广告拦截已开启 · 已拦截 {page_blocked} 项"),
            || format!("Adblock On · {page_blocked} blocked"),
        )
    }
}

impl SiteInfo {
    #[allow(clippy::too_many_arguments)]
    fn new(
        url: &str,
        security: Option<PageSecurity>,
        adblock_space_enabled: bool,
        adblock_site_paused: bool,
        adblock_page_blocked: u64,
        address_bounds: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let origin = site_settings::origin_of(url);
        Self {
            permissions: site_settings::permissions(url),
            origin,
            host: display_host(url),
            is_web: is_web_url(url),
            adblock_space_enabled,
            adblock_site_paused,
            adblock_page_blocked,
            connection: connection(url, security.as_ref()),
            certificate: security.and_then(|security| security.certificate),
            address_bounds,
            focus: cx.focus_handle(),
            done: false,
            _activation: None,
        }
    }

    /// Takes the keyboard in the window it shows in, and goes when that stops
    /// being the active one.
    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self._activation = Some(crate::ui::dismiss_on_deactivate(
            window,
            cx,
            |_| true,
            |this, cx| this.finish(true, cx),
        ));
    }

    fn finish(&mut self, deactivated: bool, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.done, true) {
            cx.emit(SiteInfoEvent::Dismissed { deactivated });
        }
    }

    fn toggle_site_adblock(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.done, true) {
            cx.emit(SiteInfoEvent::ToggleSiteAdblock {
                host: self.host.clone(),
            });
        }
    }

    fn revoke(&mut self, kind: &str, cx: &mut Context<Self>) {
        if let Some(origin) = &self.origin {
            site_settings::revoke(origin, kind, cx);
            self.permissions = site_settings::permissions(origin);
            cx.notify();
        }
    }

    fn revoke_all(&mut self, cx: &mut Context<Self>) {
        if let Some(origin) = &self.origin {
            site_settings::revoke_site(origin, cx);
            self.permissions.clear();
            cx.notify();
        }
    }

    fn render_certificate(certificate: &SiteCertificate) -> Div {
        let row = |label: &'static str, value: String| {
            div()
                .flex()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .w(px(56.))
                        .flex_shrink_0()
                        .text_color(rgba(colors().text_faint))
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgba(colors().text_dim))
                        .child(SharedString::from(value)),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(row(
                crate::i18n::t("颁发给", "Issued to"),
                certificate.subject.clone(),
            ))
            .child(row(
                crate::i18n::t("颁发者", "Issued by"),
                certificate.issuer.clone(),
            ))
            .children(
                certificate.expires.map(|expires| {
                    row(crate::i18n::t("有效期至", "Expires"), format_date(expires))
                }),
            )
    }

    fn render_permission(
        &self,
        index: usize,
        permission: &SitePermission,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let kind = permission.kind.clone();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(px(28.))
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgba(colors().text))
                    .child(SharedString::from(permission.label())),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgba(colors().text_dim))
                    .child(if permission.allowed {
                        crate::i18n::t("已允许", "Allowed")
                    } else {
                        crate::i18n::t("已拦截", "Blocked")
                    }),
            )
            .child(
                revoke_button(
                    ElementId::NamedInteger("revoke".into(), index as u64),
                    crate::i18n::t("撤销", "Revoke"),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.revoke(&kind, cx))),
            )
    }
}

/// Goes back to asking. The site only has to ask again, so this has no need to
/// look dangerous.
fn revoke_button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .px_2()
        .py(px(3.))
        .rounded(px(6.))
        .text_xs()
        .cursor_pointer()
        .text_color(rgba(colors().text_dim))
        .hover(|style| style.bg(rgba(colors().glass_hover)))
        .child(label)
}

impl Render for SiteInfo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let permissions: Vec<_> = self
            .permissions
            .clone()
            .iter()
            .enumerate()
            .map(|(index, permission)| self.render_permission(index, permission, cx))
            .collect();
        let divider = || {
            div()
                .flex_shrink_0()
                .h(px(1.))
                .my_2()
                .bg(rgba(colors().stroke))
        };
        let viewport = window.viewport_size();
        let layout = compute_site_info_layout(
            self.address_bounds,
            f32::from(viewport.width),
            f32::from(viewport.height),
        );
        let content =
            div()
                .id("site-info-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(SharedString::from(self.host.clone())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .mt_1()
                        .text_sm()
                        .when(self.connection.is_not_secure(), |row| {
                            row.text_color(rgba(colors().danger))
                        })
                        .child(icon(self.connection.icon, rgba(self.connection.tint())))
                        .child(self.connection.title()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .child(self.connection.detail()),
                )
                .when_some(self.certificate.as_ref(), |panel, certificate| {
                    panel
                        .child(divider())
                        .child(Self::render_certificate(certificate))
                })
                .when(self.is_web, |panel| {
                    let status = adblock_status_text(
                        self.adblock_space_enabled,
                        self.adblock_site_paused,
                        self.adblock_page_blocked,
                        &self.host,
                    );
                    let action_label = if self.adblock_site_paused {
                        crate::i18n::t("在此网站恢复", "Resume on this site")
                    } else {
                        crate::i18n::t("在此网站暂停", "Pause on this site")
                    };
                    panel.child(divider()).child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgba(colors().text_dim))
                                    .child(SharedString::from(status)),
                            )
                            .child(revoke_button("toggle-site-adblock", action_label).on_click(
                                cx.listener(|this, _, _, cx| this.toggle_site_adblock(cx)),
                            )),
                    )
                })
                .when(self.origin.is_some(), |panel| {
                    let empty = permissions.is_empty();
                    let several = permissions.len() > 1;
                    panel
                        .child(divider())
                        .when(empty, |panel| {
                            panel.child(div().text_xs().text_color(rgba(colors().text_dim)).child(
                                crate::i18n::t(
                                    "尚未为此网站允许或拦截任何权限。",
                                    "Nothing has been allowed or blocked for this site.",
                                ),
                            ))
                        })
                        .children(permissions)
                        .when(several, |panel| {
                            panel.child(
                                div().flex().flex_shrink_0().justify_end().mt_1().child(
                                    revoke_button(
                                        "revoke-all",
                                        crate::i18n::t("全部撤销", "Revoke All"),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.revoke_all(cx))),
                                ),
                            )
                        })
                });

        let panel = floating_glass()
            .absolute()
            .left(px(layout.x))
            .top(px(layout.y))
            .w(px(layout.width))
            .max_h(px(layout.max_height))
            .overflow_hidden()
            .rounded(px(12.))
            .flex()
            .flex_col()
            .text_color(rgba(colors().text))
            // Clicks inside the panel must not count as clicks outside it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(content);

        // The window is see-through. A click on it anywhere but the panel
        // closes the panel.
        crate::ui::dismissible_backdrop(&self.focus, cx, |this, _, cx| this.finish(false, cx))
            .child(panel)
    }
}

impl BrowserWindow {
    /// The button at the end of the address field, for the page's controls.
    /// It shows only while the pointer is on the field, as in Arc, unless
    /// something is wrong with the connection: that warning always shows.
    /// The warning in the address pill when something is wrong with the
    /// connection, which opens site info. Nothing otherwise: site info is a
    /// command then (Site Info), and the pill keeps to the address.
    pub(super) fn render_site_info_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let url = self.active_tab().map(|tab| tab.url(cx));
        let url_str = url.as_deref().unwrap_or_default();
        let security = self
            .active_webview()
            .and_then(|page| page.read(cx).page_security());
        let page_connection = connection(url_str, security.as_ref());
        let is_insecure = page_connection.icon == "alert-triangle";
        let is_web = is_web_url(url_str);
        if !is_insecure && !is_web {
            return None;
        }
        let enabled = url.is_some();
        let paused = is_web && gpui_cef::is_adblock_host_allowlisted(url_str);
        let space_enabled = self.effective_space_adblock(self.space().id);
        let page_blocked = self
            .active_webview()
            .map(|page| page.read(cx).adblock_page_blocked_count())
            .unwrap_or(0);
        let show_count = !is_insecure && is_web && page_blocked > 0 && !paused && space_enabled;
        let (icon_name, aria_label, icon_color) = if is_insecure {
            (
                "alert-triangle",
                crate::i18n::t("连接不安全", "Connection Not Secure"),
                if enabled {
                    rgba(page_connection.tint())
                } else {
                    rgba(colors().text_faint)
                },
            )
        } else {
            (
                "adjustments-horizontal",
                crate::i18n::t("网站信息", "Site Info"),
                if !enabled || paused || !space_enabled {
                    rgba(colors().text_faint)
                } else {
                    rgba(colors().text_dim)
                },
            )
        };
        // Part of the address pill: no tile of its own until the pointer is on
        // it. Not `icon_button`: gpui panics when `hover` is set twice on one
        // element.
        let tile = div()
            .id("site-info")
            .role(Role::Button)
            .aria_label(aria_label)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .h(px(26.))
            .when(show_count, |d| d.px_1p5().gap_1())
            .when(!show_count, |d| d.w(px(26.)))
            .rounded(px(7.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(icon_name, icon_color))
            .when(show_count, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .child(SharedString::from(page_blocked.to_string())),
                )
            });
        Some(if enabled {
            tile.cursor_pointer()
                .hover(|style| style.bg(rgba(colors().glass_active)))
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_site_info(window, cx)
                }))
        } else {
            tile
        })
    }

    pub(super) fn open_site_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_hub(cx);
        self.close_site_info(cx);
        self.close_extensions_popover(cx);
        let Some(url) = self.active_tab().map(|tab| tab.url(cx)) else {
            return;
        };
        let security = self
            .active_webview()
            .and_then(|page| page.read(cx).page_security());
        let adblock_space_enabled = self.effective_space_adblock(self.space().id);
        let adblock_site_paused = gpui_cef::is_adblock_host_allowlisted(&url);
        let adblock_page_blocked = self
            .active_webview()
            .map(|page| page.read(cx).adblock_page_blocked_count())
            .unwrap_or(0);
        let bounds = self.address_bar_bounds.get();
        let address_bounds =
            (bounds.size.width > px(0.) && bounds.size.height > px(0.)).then_some(bounds);
        let info = cx.new(|cx| {
            SiteInfo::new(
                &url,
                security,
                adblock_space_enabled,
                adblock_site_paused,
                adblock_page_blocked,
                address_bounds,
                cx,
            )
        });
        let opened = crate::ui::open_popup_overlay(window, cx, true, &info, |info, window, cx| {
            info.attach(window, cx)
        });
        match opened {
            Ok(handle) => {
                let dismissed =
                    cx.subscribe_in(&info, window, |this, _, event, window, cx| match event {
                        SiteInfoEvent::Dismissed { deactivated } => {
                            this.close_site_info(cx);
                            if !*deactivated {
                                window.activate_window();
                                this.focus_page(window, cx);
                            }
                        }
                        SiteInfoEvent::ToggleSiteAdblock { host } => {
                            this.close_site_info(cx);
                            if let Some((normalized, paused)) =
                                crate::settings::toggle_adblock_site(host)
                            {
                                if let Some(webview) = this.active_webview() {
                                    webview.update(cx, |page, _| {
                                        page.apply_adblock_cosmetic(!paused);
                                        page.reload();
                                    });
                                }
                                let msg = if paused {
                                    crate::i18n::tf(
                                        || format!("已在 {normalized} 上暂停广告拦截"),
                                        || format!("Adblock paused on {normalized}"),
                                    )
                                } else {
                                    crate::i18n::tf(
                                        || format!("已在 {normalized} 上恢复广告拦截"),
                                        || format!("Adblock resumed on {normalized}"),
                                    )
                                };
                                this.show_toast(msg, cx);
                            }
                            window.activate_window();
                            this.focus_page(window, cx);
                        }
                    });
                self.page_ui.site_info = Some((handle, dismissed));
            }
            Err(error) => log::error!("could not open site info: {error}"),
        }
    }

    pub(super) fn close_site_info(&mut self, cx: &mut App) {
        if let Some((handle, _)) = self.page_ui.site_info.take() {
            close_overlay(handle.into(), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn security(encrypted: bool) -> PageSecurity {
        PageSecurity {
            encrypted,
            ..Default::default()
        }
    }

    #[test]
    fn a_plain_http_page_is_not_secure_whatever_it_claims() {
        assert_eq!(connection("http://a.com/", None), NOT_ENCRYPTED);
        assert_eq!(
            connection("HTTP://a.com/", Some(&security(true))),
            NOT_ENCRYPTED
        );
    }

    #[test]
    fn an_encrypted_page_with_a_good_certificate_is_secure() {
        assert_eq!(connection("https://a.com/", Some(&security(true))), SECURE);
    }

    #[test]
    fn a_certificate_problem_outweighs_the_encryption() {
        let bad = PageSecurity {
            certificate_errors: true,
            ..security(true)
        };
        assert_eq!(connection("https://a.com/", Some(&bad)), BAD_CERTIFICATE);
    }

    #[test]
    fn plain_content_on_an_encrypted_page_is_called_out() {
        let mixed = PageSecurity {
            insecure_content: true,
            ..security(true)
        };
        assert_eq!(connection("https://a.com/", Some(&mixed)), MIXED_CONTENT);
    }

    #[test]
    fn a_page_on_its_way_in_is_not_accused_of_anything() {
        assert_eq!(connection("https://a.com/", None), NOT_KNOWN_YET);
        assert_eq!(
            connection("https://a.com/", Some(&security(false))),
            NOT_KNOWN_YET
        );
    }

    #[test]
    fn pages_that_are_not_sites_say_what_they_are() {
        assert_eq!(connection("file:///a.html", None), LOCAL_FILE);
        assert_eq!(
            connection("chrome-extension://abc/page.html", None),
            EXTENSION_PAGE
        );
        assert_eq!(connection("about:blank", None), NO_SITE);
        assert_eq!(connection("", None), NO_SITE);
    }

    #[test]
    fn a_date_reads_as_a_date() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(format_date(0), "1 Jan 1970");
            assert_eq!(format_date(1_709_164_800), "29 Feb 2024");
            assert_eq!(format_date(1_709_251_199), "29 Feb 2024");
            assert_eq!(format_date(1_709_251_200), "1 Mar 2024");
            assert_eq!(format_date(4_102_444_800), "1 Jan 2100");
            assert_eq!(format_date(-86_400), "31 Dec 1969");
        });
    }

    #[test]
    fn web_url_and_adblock_status_text() {
        assert!(is_web_url("https://example.com/path"));
        assert!(is_web_url("http://news.example.org"));
        assert!(!is_web_url("sedna://settings"));
        assert!(!is_web_url("file:///tmp/index.html"));
        assert!(!is_web_url("about:blank"));
        assert!(!is_web_url(""));

        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(
                adblock_status_text(false, false, 3, "example.com"),
                "Off in this Space"
            );
            assert_eq!(
                adblock_status_text(true, true, 3, "example.com"),
                "Paused on example.com"
            );
            assert_eq!(
                adblock_status_text(true, false, 5, "example.com"),
                "Adblock On · 5 blocked"
            );
        });
    }

    #[test]
    fn site_info_layout_anchors_to_address_bar_and_clamps_to_viewport() {
        let rect = |x: f32, y: f32, w: f32, h: f32| {
            Bounds::new(gpui::point(px(x), px(y)), gpui::size(px(w), px(h)))
        };

        // Normal desktop window: right-aligned under the trailing end of the address pill.
        let normal = compute_site_info_layout(Some(rect(300., 6., 680., 32.)), 1280., 800.);
        assert_eq!(normal.width, WIDTH);
        assert_eq!(normal.x, 300. + 680. - WIDTH);
        assert_eq!(normal.y, TITLEBAR_HEIGHT + ANCHOR_GAP);
        assert_eq!(normal.max_height, 800. - normal.y - WINDOW_MARGIN);

        // Narrow window where address bar's trailing edge is left of WIDTH: clamps to left margin.
        let left_clamped = compute_site_info_layout(Some(rect(80., 6., 180., 32.)), 480., 360.);
        assert_eq!(left_clamped.x, WINDOW_MARGIN);
        assert!(left_clamped.x + left_clamped.width <= 480. - WINDOW_MARGIN);
        assert!(left_clamped.y + left_clamped.max_height <= 360. - WINDOW_MARGIN);

        // Address bar extending past the right edge: clamps within right margin.
        let right_clamped = compute_site_info_layout(Some(rect(700., 6., 400., 32.)), 1000., 700.);
        assert_eq!(right_clamped.x, 1000. - WIDTH - WINDOW_MARGIN);

        // Fallback when chrome/address bar bounds are absent: top-right inside viewport.
        let fallback = compute_site_info_layout(None, 1200., 720.);
        assert_eq!(fallback.x, 1200. - WIDTH - WINDOW_MARGIN);
        assert_eq!(fallback.y, TITLEBAR_HEIGHT + ANCHOR_GAP);

        // Very narrow and short viewport shrinks width and caps max_height cleanly.
        let tiny = compute_site_info_layout(None, 300., 180.);
        assert_eq!(tiny.width, 300. - WINDOW_MARGIN * 2.);
        assert_eq!(tiny.x, WINDOW_MARGIN);
        assert!(tiny.y >= WINDOW_MARGIN);
        assert!(tiny.y + tiny.max_height <= 180. - WINDOW_MARGIN);
    }
}
