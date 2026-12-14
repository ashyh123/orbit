//! BrowserWindow extension toolbar, action buttons, offer banner, and agent helpers.

use std::{path::PathBuf, sync::Arc};

use gpui::{
    div, img, prelude::*, px, rgba, AnyElement, App, Context, Entity, FontWeight, MouseButton,
    RenderImage, SharedString, Window,
};
use gpui_cef::Webview;
use serde_json::{json, Value};

use super::types::{tab_json, Offer, PopupAnchor, TabIds};
use super::{hub, hub_for, relaunch, Hub};
use crate::{
    browser::{BrowserWindow, SIDEBAR_PAD_X},
    extensions::{self, Staged},
    style::*,
};

/// No more extensions than this are pinned beside the address: each takes
/// room from the address itself, and the rest are a hover away.
pub(in crate::browser) const MAX_PINNED: usize = MAX_TOOLBAR_EXTENSIONS;

/// Which of the pins show: the first few that are extensions `here`, in this
/// profile. Pins are kept for every profile together, and some are from
/// before there was a limit.
pub(super) fn shown_pins(pinned: &[String], here: impl Fn(&str) -> bool) -> Vec<&String> {
    pinned
        .iter()
        .filter(|key| here(key))
        .take(MAX_PINNED)
        .collect()
}
/// Where "Get Extensions" goes.
pub(super) const STORE_URL: &str = "https://chromewebstore.google.com/category/extensions";

impl BrowserWindow {
    /// The profile whose extensions this window shows: the tab in front's,
    /// which a favorite may have from another space, or else the space's.
    pub(crate) fn extensions_profile(&self) -> Option<&str> {
        match self
            .active
            .and_then(|id| self.all_tabs().find(|tab| tab.id == id))
        {
            Some(tab) => tab.profile.as_deref(),
            None => self.space().profile.as_deref(),
        }
    }

    /// The hub for [`Self::extensions_profile`], if it has started.
    pub(in crate::browser) fn space_hub(&self, cx: &App) -> Option<Entity<Hub>> {
        hub_for(self.extensions_profile(), cx)
    }

    /// Starts the extensions of a profile about to be used. Later: this
    /// window is out of reach while it is being updated.
    pub(in crate::browser) fn start_extensions_for(&self, profile: Option<&str>, cx: &mut App) {
        if let Some(profile) = profile.map(str::to_string) {
            cx.defer(move |cx| Hub::start_for(&profile, cx));
        }
    }

    /// Joins this window to the extensions. Call once, as it opens.
    pub(in crate::browser) fn attach_extensions(window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |this, window, cx| {
            let profile = this.extensions_profile().map(str::to_string);
            Hub::attach(profile, window, cx)
        });
    }

    /// The loaded tabs, as `chrome.tabs` gives them out. A tab that has not
    /// been opened has no page yet, so nothing an extension could act on.
    pub(super) fn extension_tabs(&self, window_id: i64, ids: &TabIds, cx: &App) -> Vec<Value> {
        self.all_tabs()
            .filter(|tab| tab.webview.is_some())
            .enumerate()
            .filter_map(|(index, tab)| self.tab_info(tab, index, window_id, ids, cx))
            .collect()
    }

    /// Only the pages of the hub's profile: Orbit's own extension there can
    /// only see those, so asking again about the rest would never end.
    pub(super) fn has_page_without_tab_id(
        &self,
        profile: Option<&str>,
        ids: &TabIds,
        cx: &App,
    ) -> bool {
        let mut here = self
            .all_tabs()
            .filter(|tab| crate::browser::profiles::same(tab.profile.as_deref(), profile));
        here.any(|tab| {
            tab.webview.as_ref().is_some_and(|page| {
                page.read(cx)
                    .target_id()
                    .is_some_and(|target| !ids.contains_key(&target))
            })
        })
    }

    /// The id extensions know a page by.
    fn extension_tab_id(page: &Webview, ids: &TabIds) -> Option<i64> {
        ids.get(&page.target_id()?).copied()
    }

    /// The tab whose badges this window shows. The hub cannot find it while
    /// this window renders, as gpui holds a window out of reach during that.
    pub(super) fn tab_for_badges(&self, hub: &Hub, cx: &App) -> Option<i64> {
        Self::extension_tab_id(self.active_webview()?.read(cx), &hub.tab_ids)
    }

    fn tab_info(
        &self,
        tab: &crate::browser::Tab,
        index: usize,
        window_id: i64,
        ids: &TabIds,
        cx: &App,
    ) -> Option<Value> {
        let page = tab.webview.as_ref()?.read(cx);
        let active = self.active == Some(tab.id);
        Some(tab_json(
            Self::extension_tab_id(page, ids)?,
            index,
            window_id,
            &tab.url(cx),
            &tab.title(cx),
            active,
            tab.pinned,
            page.is_audio_muted(),
            page.is_loading(),
        ))
    }

    pub(super) fn extension_tab_info(
        &self,
        id: u64,
        window_id: i64,
        ids: &TabIds,
        cx: &App,
    ) -> Option<Value> {
        let index = self
            .all_tabs()
            .filter(|tab| tab.webview.is_some())
            .position(|tab| tab.id == id)?;
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        self.tab_info(tab, index, window_id, ids, cx)
    }

    pub(super) fn tab_with_extension_id(&self, id: i64, ids: &TabIds, cx: &App) -> Option<u64> {
        self.all_tabs()
            .find(|tab| {
                tab.webview
                    .as_ref()
                    .is_some_and(|page| Self::extension_tab_id(page.read(cx), ids) == Some(id))
            })
            .map(|tab| tab.id)
    }

    /// Opens a tab for an extension, in the background if it asks.
    pub(super) fn open_extension_tab(
        &mut self,
        url: String,
        profile: Option<String>,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        // A first run is only its welcome page, with no tabs to switch with:
        // a tab put in front of it, as extensions open theirs when the import
        // adds them, would leave no way back. It waits behind instead, there
        // with the rest once the browser comes in.
        let background = background || self.is_onboarding();
        let id = self.add_tab(url.clone(), String::new(), "world", false);
        // In the extension's profile, whatever the space: that is the only one
        // it can tell the tab's id in, and the call waits for it.
        if let Some(tab) = self.tab_mut(id) {
            tab.profile = profile.clone();
        }
        if background {
            self.load_hidden_when_ready(id, window, cx);
        } else {
            self.activate(id, window, cx);
        }
        id
    }

    /// Whether `id` is the tab a first run shows, its welcome page: with no
    /// tabs or commands to get back to it, nothing but the page itself may
    /// put anything else there.
    pub(in crate::browser) fn holds_welcome(&self, id: u64) -> bool {
        self.is_onboarding() && self.active == Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_extension_tab(
        &mut self,
        id: u64,
        url: Option<String>,
        active: bool,
        pinned: Option<bool>,
        muted: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nor taken somewhere else: see `open_extension_tab`.
        let url = url.filter(|_| !self.holds_welcome(id));
        if let Some(page) = self.tab_mut(id).and_then(|tab| tab.webview.clone()) {
            if let Some(url) = &url {
                page.read(cx).load_url(url);
            }
            if let Some(muted) = muted {
                page.read(cx).set_audio_muted(muted);
            }
        }
        // Nor pinned, which would keep it past the first run.
        let pinned = pinned.filter(|_| !self.holds_welcome(id));
        let is_pinned = self
            .all_tabs()
            .find(|tab| tab.id == id)
            .map(|tab| tab.pinned);
        if pinned.is_some() && pinned != is_pinned {
            self.toggle_pin(id, cx);
        }
        // Not over a first run's welcome page: see `open_extension_tab`.
        if active && !self.is_onboarding() {
            self.activate(id, window, cx);
        }
    }

    /// Offers uBlock Origin Lite.
    pub(in crate::browser) fn install_ublock_lite(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = self.space_hub(cx).or_else(|| hub(cx)) {
            hub.update(cx, |hub, cx| hub.install_ublock_lite(cx));
        }
    }

    /// The address of a page in Orbit's own extension, once it has loaded.
    pub(in crate::browser) fn core_page_base() -> Option<String> {
        extensions::core_base()
    }

    /// Opens the Manage Extensions page.
    pub(in crate::browser) fn manage_extensions(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = hub(cx) else { return };
        // After this update: the hub reaches back into this window to do it.
        cx.defer(move |cx| {
            hub.update(cx, |hub, cx| {
                if let Some(url) = extensions::page_url("extensions") {
                    hub.open_page(url, cx);
                }
            });
        });
    }

    /// Shows a page in a tab of this window, the one already on it if any.
    ///
    /// Never in an agent's window: the page goes to the person's own window
    /// instead, so an agent never sees or drives Orbit's pages, Manage
    /// Extensions or the saved passwords.
    pub(in crate::browser) fn show_page(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_agent() {
            cx.defer(move |cx| crate::browser::pages::show_outside_private(url, cx));
            return;
        }
        let open = self.all_tabs().find(|tab| tab.url(cx) == url);
        match open.map(|tab| tab.id) {
            Some(id) => self.activate(id, window, cx),
            None => self.open_tab(url, window, cx),
        }
    }

    /// Lets the user pick an extension's folder.
    pub(in crate::browser) fn load_unpacked(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(crate::i18n::t("添加扩展程序", "Add Extension").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(folders))) = picked.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(hub) = this.space_hub(cx).or_else(|| hub(cx)) {
                    hub.update(cx, |hub, cx| hub.stage_folders(folders, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// A toolbar extension button in the top-right toolbar. Left-click opens
    /// its popup or triggers its action; right-click toggles pinning.
    fn render_toolbar_extension(
        hub_entity: &Entity<Hub>,
        id: String,
        key: String,
        dynamic_icon: Option<Arc<RenderImage>>,
        path: Option<PathBuf>,
        badge: Option<(SharedString, u32)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let symbol: AnyElement = match dynamic_icon {
            Some(image) => img(image).size(px(16.)).into_any_element(),
            None => match path {
                Some(path) => img(path).size(px(16.)).into_any_element(),
                None => icon("puzzle", rgba(colors().text_dim)).into_any_element(),
            },
        };
        let element_id = SharedString::from(format!("pinned-{id}"));
        let name = hub_entity
            .read(cx)
            .extensions
            .iter()
            .find(|extension| extension.id == id)
            .map(|extension| SharedString::from(extension.info.name.clone()))
            .unwrap_or_else(|| SharedString::from(crate::i18n::t("扩展程序", "Extension")));
        let press = {
            let hub = hub_entity.clone();
            cx.listener(move |_this, _event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                let bounds = window.bounds();
                let anchor = PopupAnchor::for_window(
                    window,
                    cx,
                    bounds.origin.x + bounds.size.width - px(SIDEBAR_PAD_X),
                    bounds.origin.y + px(crate::browser::top_tabs::toolbar_anchor_base_y() + 4.),
                    true,
                );
                let (hub, id) = (hub.clone(), id.clone());
                cx.defer(move |cx| hub.update(cx, |hub, cx| hub.press(&id, anchor, cx)));
            })
        };
        Self::toolbar_button(element_id, name, false)
            .on_mouse_down(MouseButton::Right, {
                let hub = hub_entity.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    hub.update(cx, |hub, cx| hub.toggle_pin(&key, cx));
                }
            })
            .on_click(press)
            .child(symbol)
            .children(badge.map(|(text, color)| badge_mark(text, color)))
    }

    /// Top-right toolbar extensions cluster: directly shows pinned extensions
    /// (or automatically up to 5 installed extensions when none are pinned),
    /// paired with a puzzle button for the extension list (right-click to manage).
    pub(in crate::browser) fn render_extensions_button(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.is_private() || self.is_agent() {
            return div().id("extensions-button");
        }
        let mut buttons = Vec::new();
        if let Some(hub_entity) = self.space_hub(cx) {
            let hub = hub_entity.read(cx);
            let tab = self.tab_for_badges(hub, cx);
            let visible = select_toolbar_indices(
                hub.extensions.len(),
                |idx| hub.is_pinned(&hub.extensions[idx].info),
                MAX_TOOLBAR_EXTENSIONS,
            );
            let shown: Vec<_> = visible
                .into_iter()
                .map(|idx| {
                    let extension = &hub.extensions[idx];
                    let badge = hub
                        .badge(&extension.id, tab)
                        .map(|badge| (SharedString::from(badge.text.clone()), badge.color));
                    let dynamic_icon = hub.dynamic_icon(&extension.id, tab);
                    (
                        extension.id.clone(),
                        extensions::folder_key(&extension.info.dir),
                        dynamic_icon,
                        extension.info.icon.clone(),
                        badge,
                    )
                })
                .collect();
            for (id, key, dynamic_icon, path, badge) in shown {
                buttons.push(Self::render_toolbar_extension(
                    &hub_entity,
                    id,
                    key,
                    dynamic_icon,
                    path,
                    badge,
                    cx,
                ));
            }
        }
        let open = self.is_extensions_popover_open();
        let puzzle_button = Self::toolbar_button(
            "extensions-stand-in",
            crate::i18n::t("扩展程序", "Extensions"),
            open,
        )
        .aria_expanded(open)
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.manage_extensions(cx);
            }),
        )
        .on_click(cx.listener(|this, _, window, cx| {
            cx.stop_propagation();
            this.toggle_extensions_popover(window, cx);
        }))
        .child(sized_icon("puzzle", 21., rgba(colors().text_dim)));

        div()
            .id("extensions-button")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(crate::browser::TOOLBAR_BUTTON_GAP))
            .on_click(|_, _, cx| cx.stop_propagation())
            .children(buttons)
            .child(puzzle_button)
    }

    /// A strip above the page, on the way to adding an extension. On a Chrome
    /// Web Store page it offers that extension: the store's own button only
    /// works in Chrome.
    pub(in crate::browser) fn render_extension_offer(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let hub_entity = self.space_hub(cx)?;
        let hub = hub_entity.read(cx);
        // A store page's own offer: its button and prompt say all of it.
        if hub.store_request.is_some() && hub.offer.is_some() {
            return None;
        }
        let button = |id: &'static str, label: &'static str, primary: bool| {
            crate::browser::notice::button(id, label, primary)
        };
        let dismiss = {
            let hub = hub_entity.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                hub.update(cx, |hub, cx| hub.dismiss_offer(cx));
            }
        };
        let (message, buttons): (String, Vec<AnyElement>) = match &hub.offer {
            Some(Offer::Fetching) => (
                crate::i18n::t("正在准备扩展程序…", "Getting the extension ready…").into(),
                Vec::new(),
            ),
            Some(Offer::Failed(error)) => (
                crate::i18n::tf(
                    || format!("无法添加：{error}"),
                    || format!("Could not add that: {error}"),
                ),
                vec![
                    button("offer-dismiss", crate::i18n::t("关闭", "Dismiss"), false)
                        .on_click(dismiss)
                        .into_any_element(),
                ],
            ),
            Some(offer @ (Offer::Ready { .. } | Offer::Update { .. })) => {
                let accept = {
                    let hub = hub_entity.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        hub.update(cx, |hub, cx| hub.accept_offer(cx));
                    }
                };
                let (message, label) = match offer {
                    Offer::Ready { items, skipped } => (
                        describe_offer(items, skipped),
                        crate::i18n::t("添加", "Add"),
                    ),
                    Offer::Update { item, gained } => (
                        crate::i18n::tf(
                            || {
                                format!(
                                    "要更新 {} 吗？它现在可以{}。",
                                    item.info.name,
                                    gained.join("、")
                                )
                            },
                            || {
                                format!(
                                    "Update {}? It can now {}.",
                                    item.info.name,
                                    gained.join(", ")
                                )
                            },
                        ),
                        crate::i18n::t("更新", "Update"),
                    ),
                    _ => (String::new(), crate::i18n::t("添加", "Add")),
                };
                (
                    message,
                    vec![
                        button("offer-cancel", crate::i18n::t("取消", "Cancel"), false)
                            .on_click(dismiss)
                            .into_any_element(),
                        button("offer-add", label, true)
                            .on_click(accept)
                            .into_any_element(),
                    ],
                )
            }
            None if !hub.needs_restart.is_empty() => {
                let restart = |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| relaunch(cx);
                (
                    crate::i18n::tf(
                        || {
                            format!(
                                "重启 {} 以在此空间中启动 {}。您的标签页将会恢复。",
                                crate::brand::SHORT_NAME,
                                names_list(&hub.needs_restart)
                            )
                        },
                        || {
                            format!(
                                "Restart {} to start {} in this space. Your tabs come back.",
                                crate::brand::SHORT_NAME,
                                names_list(&hub.needs_restart)
                            )
                        },
                    ),
                    vec![
                        button("offer-restart", crate::i18n::t("重启", "Restart"), true)
                            .on_click(restart)
                            .into_any_element(),
                    ],
                )
            }
            // A store page asks with its own button: see `store_page`.
            None => return None,
        };
        Some(
            crate::browser::notice::card(
                "extension-offer",
                "puzzle",
                crate::browser::notice::text(message, None),
                buttons,
            )
            .into_any_element(),
        )
    }
}

/// Names as a sentence lists them: "A", "A and B", "A, B and C".
pub(super) fn names_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => crate::i18n::tf(
            || format!("{} 和 {last}", rest.join("、")),
            || format!("{} and {last}", rest.join(", ")),
        ),
    }
}

/// A badge on the corner of a button.
pub(super) fn badge_mark(text: SharedString, color: u32) -> impl IntoElement {
    div()
        .absolute()
        .top(px(-2.))
        .right(px(-3.))
        .px(px(3.))
        .rounded(px(4.))
        .bg(rgba(color))
        .text_color(rgba(0xffffffff))
        .text_size(px(9.))
        .font_weight(FontWeight::MEDIUM)
        .child(text)
}

/// What the install prompt says: what is being added, what it can do, and
/// what is being left behind.
fn describe_offer(items: &[Staged], skipped: &[String]) -> String {
    let mut text = match items {
        [item] => {
            let abilities = &item.info.abilities;
            if abilities.is_empty() {
                crate::i18n::tf(
                    || format!("要添加 {} 吗？", item.info.name),
                    || format!("Add {}?", item.info.name),
                )
            } else {
                crate::i18n::tf(
                    || {
                        format!(
                            "要添加 {} 吗？它可以{}。",
                            item.info.name,
                            abilities.join("、")
                        )
                    },
                    || format!("Add {}? It can {}.", item.info.name, abilities.join(", ")),
                )
            }
        }
        items => {
            let names: Vec<_> = items.iter().map(|item| item.info.name.as_str()).collect();
            let mut abilities: Vec<_> = items
                .iter()
                .flat_map(|item| item.info.abilities.iter().copied())
                .collect();
            abilities.sort_unstable();
            abilities.dedup();
            crate::i18n::tf(
                || {
                    format!(
                        "要添加 {} 个扩展程序（{}）吗？它们合计可以{}。",
                        items.len(),
                        names.join("、"),
                        abilities.join("、")
                    )
                },
                || {
                    format!(
                        "Add {} extensions: {}? Together they can {}.",
                        items.len(),
                        names.join(", "),
                        abilities.join(", ")
                    )
                },
            )
        }
    };
    if !skipped.is_empty() {
        text.push_str(&crate::i18n::tf(
            || format!(" 无法添加 {}。", skipped.join("；")),
            || format!(" Can't add {}.", skipped.join("; ")),
        ));
    }
    text
}

const MAX_TOOLBAR_EXTENSIONS: usize = 5;

/// Picks up to `max` extension indices for direct display in the top-right
/// toolbar: prefers explicitly pinned extensions when any exist, otherwise
/// automatically surfaces the first `max` installed extensions.
pub(super) fn select_toolbar_indices(
    total: usize,
    is_pinned: impl Fn(usize) -> bool,
    max: usize,
) -> Vec<usize> {
    let pinned: Vec<usize> = (0..total).filter(|&i| is_pinned(i)).take(max).collect();
    if !pinned.is_empty() {
        return pinned;
    }
    (0..total).take(max).collect()
}

fn extension_json(
    key: &str,
    chromium_id: Option<&str>,
    info: &extensions::Info,
    enabled: bool,
    pinned: bool,
    detail: bool,
) -> Value {
    let mut obj = json!({
        "id": key,
        "chromium_id": chromium_id,
        "name": info.name,
        "version": info.version,
        "description": info.description,
        "enabled": enabled,
        "pinned": pinned,
    });
    if detail {
        obj["popup"] = json!(info.popup);
        obj["side_panel"] = json!(info.side_panel);
        obj["options"] = json!(info.options);
        obj["abilities"] = json!(info.abilities);
        obj["reach"] = json!(info.reach);
    }
    obj
}

fn hub_find_key(hub: &Hub, id: &str, include_disabled: bool) -> Option<(String, bool)> {
    for ext in &hub.extensions {
        let key = extensions::folder_key(&ext.info.dir);
        if key == id || ext.id == id {
            return Some((key, hub.is_pinned(&ext.info)));
        }
    }
    if include_disabled {
        for ext in &hub.disabled {
            let key = extensions::folder_key(&ext.info.dir);
            if key == id || ext.id.as_deref() == Some(id) {
                return Some((key, false));
            }
        }
    }
    None
}

impl BrowserWindow {
    pub(crate) fn agent_extensions_list(&self, cx: &App) -> Vec<Value> {
        if let Some(hub) = self.space_hub(cx) {
            let hub = hub.read(cx);
            let mut out = Vec::with_capacity(hub.extensions.len() + hub.disabled.len());
            for ext in &hub.extensions {
                let key = extensions::folder_key(&ext.info.dir);
                out.push(extension_json(
                    &key,
                    Some(&ext.id),
                    &ext.info,
                    true,
                    hub.is_pinned(&ext.info),
                    false,
                ));
            }
            for ext in &hub.disabled {
                let key = extensions::folder_key(&ext.info.dir);
                out.push(extension_json(
                    &key,
                    ext.id.as_deref(),
                    &ext.info,
                    false,
                    false,
                    false,
                ));
            }
            return out;
        }
        let pins = extensions::pinned();
        let profile = self
            .extensions_profile()
            .unwrap_or(extensions::MAIN_PROFILE);
        extensions::installed_dirs()
            .into_iter()
            .filter_map(|dir| {
                let info = extensions::info(&dir).ok()?;
                let key = extensions::folder_key(&dir);
                let enabled = extensions::state_in(&dir, profile).unwrap_or(info.enabled);
                Some(extension_json(
                    &key,
                    None,
                    &info,
                    enabled,
                    pins.iter().any(|p| p == &key),
                    false,
                ))
            })
            .collect()
    }

    pub(crate) fn agent_extension_info(&self, id: &str, cx: &App) -> Option<Value> {
        if let Some(hub) = self.space_hub(cx) {
            let hub = hub.read(cx);
            for ext in &hub.extensions {
                let key = extensions::folder_key(&ext.info.dir);
                if key == id || ext.id == id {
                    return Some(extension_json(
                        &key,
                        Some(&ext.id),
                        &ext.info,
                        true,
                        hub.is_pinned(&ext.info),
                        true,
                    ));
                }
            }
            for ext in &hub.disabled {
                let key = extensions::folder_key(&ext.info.dir);
                if key == id || ext.id.as_deref() == Some(id) {
                    return Some(extension_json(
                        &key,
                        ext.id.as_deref(),
                        &ext.info,
                        false,
                        false,
                        true,
                    ));
                }
            }
            return None;
        }
        let dir = extensions::installed_dirs()
            .into_iter()
            .find(|dir| extensions::folder_key(dir) == id)?;
        let info = extensions::info(&dir).ok()?;
        let key = extensions::folder_key(&dir);
        let profile = self
            .extensions_profile()
            .unwrap_or(extensions::MAIN_PROFILE);
        let enabled = extensions::state_in(&dir, profile).unwrap_or(info.enabled);
        let pinned = extensions::pinned().iter().any(|p| p == &key);
        Some(extension_json(&key, None, &info, enabled, pinned, true))
    }

    pub(crate) fn agent_extension_set_enabled(
        &self,
        id: &str,
        enabled: bool,
        cx: &mut App,
    ) -> Result<(), String> {
        if let Some(hub) = self.space_hub(cx) {
            let resolved_key = hub_find_key(hub.read(cx), id, true)
                .map(|(k, _)| k)
                .ok_or_else(|| format!("Extension {id:?} not found."))?;
            hub.update(cx, |hub, cx| {
                if enabled {
                    hub.enable(&resolved_key, cx);
                } else {
                    hub.disable(&resolved_key, cx);
                }
            });
            return Ok(());
        }
        let dir = extensions::installed_dirs()
            .into_iter()
            .find(|dir| extensions::folder_key(dir) == id)
            .ok_or_else(|| format!("Extension {id:?} not found."))?;
        let profile = self
            .extensions_profile()
            .unwrap_or(extensions::MAIN_PROFILE);
        extensions::set_state_in(&dir, profile, Some(enabled));
        Ok(())
    }

    pub(crate) fn agent_extension_pin(
        &self,
        id: &str,
        pinned: bool,
        cx: &mut App,
    ) -> Result<(), String> {
        if let Some(hub) = self.space_hub(cx) {
            let (resolved_key, currently_pinned) = hub_find_key(hub.read(cx), id, false)
                .ok_or_else(|| format!("Enabled extension {id:?} not found for pinning."))?;
            if currently_pinned != pinned {
                hub.update(cx, |hub, cx| hub.toggle_pin(&resolved_key, cx));
            }
            return Ok(());
        }
        let dir = extensions::installed_dirs()
            .into_iter()
            .find(|dir| extensions::folder_key(dir) == id)
            .ok_or_else(|| format!("Extension {id:?} not found."))?;
        let key = extensions::folder_key(&dir);
        let mut pins = extensions::pinned();
        pins.retain(|p| p != &key);
        if pinned {
            if pins.len() >= MAX_PINNED {
                return Err(format!(
                    "Only {MAX_PINNED} extensions can be pinned. Unpin one first."
                ));
            }
            pins.push(key);
        }
        extensions::set_pinned(&pins);
        Ok(())
    }
}
