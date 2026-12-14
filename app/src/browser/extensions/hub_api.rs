//! Chrome extension API dispatch (`on_call`, `run_call`), tab/action control, and popups.

use std::{collections::HashSet, sync::Arc, time::Instant};

use gpui::{
    point, px, size, App, AppContext, Bounds, Context, Focusable, RenderImage,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowId, WindowKind, WindowOptions,
};
use gpui_cef::{Webview, WebviewOptions};
use serde_json::{json, Value};

use super::menus::update_menus;
use super::popup::{PopupWindow, POPUP_RADIUS};
use super::types::{
    action_clicked_args, badge_color, compute_popup_bounds, decode_extension_icon_path,
    decode_icon_data_url, parse_call, popup_matches_window, Badge, Call, Later, OpenPopup, Outcome,
    PopupAnchor, Snapshot, Waiting, LATER_LIMIT, MAX_BADGE, POPUP_REOPEN_GUARD, TAB_WINDOW_BASE,
};
use super::windows;
use super::Hub;
use crate::{
    browser::{home_url, BrowserWindow, SIDEBAR_PAD_X},
    extensions::access::{self, Access},
};

impl Hub {
    // The bridge

    /// A call from an extension, through its host page.
    pub(super) fn on_call(&mut self, extension: &str, message: &str, cx: &mut Context<Self>) {
        let Some(call) = parse_call(message) else {
            log::warn!("{extension} sent something that is not a call");
            return;
        };
        self.run_and_answer(extension, &call, cx);
    }

    pub(super) fn run_and_answer(&mut self, extension: &str, call: &Call, cx: &mut Context<Self>) {
        let call = call.clone();
        match self.run_call(extension, &call, cx) {
            Ok(Outcome::Done(value)) => self.reply(extension, &call.id, Ok(value), cx),
            Ok(Outcome::Opened(waiting)) => self.later.push(Later {
                extension: extension.to_string(),
                call: call.id,
                waiting,
                asked: Instant::now(),
            }),
            Ok(Outcome::Pending) => {}
            Err(error) => self.reply(extension, &call.id, Err(error), cx),
        }
        self.schedule_sync(cx);
    }

    /// Whether the window an extension's popup, panel or command would go to
    /// is a first run, which has room for none of them. Another window, an
    /// agent's say, is the browser as ever.
    pub(super) fn first_run_in_front(&self, cx: &App) -> bool {
        self.focused_window(cx)
            .is_some_and(|(_, handle)| handle.read(cx).is_ok_and(|this| this.is_onboarding()))
    }

    /// Tells an extension its call is kept for later, so it waits longer.
    pub(super) fn hold(&self, extension: &str, call: &str, cx: &App) {
        let script = format!("window.__orbitHold?.({})", Value::from(call));
        if let Some(extension) = self.extension(extension) {
            extension.host.read(cx).eval(&script);
        }
    }

    pub(super) fn reply(
        &self,
        extension: &str,
        call: &str,
        result: Result<Value, String>,
        cx: &App,
    ) {
        let (value, error) = match result {
            Ok(value) => (value, Value::Null),
            Err(error) => (Value::Null, Value::String(error)),
        };
        let script = format!(
            "window.__orbitReply?.({}, {value}, {error})",
            Value::from(call)
        );
        if let Some(extension) = self.extension(extension) {
            extension.host.read(cx).eval(&script);
        }
    }

    /// What an extension declared. Nothing, for one no longer loaded.
    pub(super) fn access_of(&self, extension: &str) -> Access {
        self.extension(extension)
            .map(|extension| extension.info.access.clone())
            .unwrap_or_default()
    }

    /// The tabs activeTab lets an extension see right now.
    pub(super) fn granted_tabs(&self, extension: &str) -> HashSet<i64> {
        self.active_tabs
            .get(extension)
            .map(|tabs| tabs.keys().copied().collect())
            .unwrap_or_default()
    }

    /// A tab, the way this extension is allowed to have it.
    pub(super) fn tab_seen_by(&self, extension: &str, tab: Value) -> Value {
        access::tab_for(
            &self.access_of(extension),
            &self.granted_tabs(extension),
            tab,
        )
    }

    /// The user just pressed an extension: for an extension asking for
    /// activeTab, that hands it the tab in front of them.
    pub(super) fn grant_active_tab(&mut self, extension: &str, cx: &App) {
        if !self.access_of(extension).has("activeTab") {
            return;
        }
        let snapshot = self.snapshot(cx);
        let tab = self
            .active_tab_id(cx)
            .and_then(|id| snapshot.tabs.iter().find(|tab| tab["id"] == id));
        let grant = tab.and_then(|tab| {
            let origin = tab["url"].as_str().and_then(access::grantable_origin)?;
            Some((tab["id"].as_i64()?, origin))
        });
        if let Some((tab, origin)) = grant {
            self.active_tabs
                .entry(extension.to_string())
                .or_default()
                .insert(tab, origin);
        }
    }

    /// Drops what no longer applies to `now`'s tabs: grants for tabs that left
    /// their site, and badges and popups of tabs that closed.
    pub(super) fn prune_for_tabs(&mut self, now: &Snapshot, cx: &mut Context<Self>) {
        let url_of = |id: i64| {
            now.tabs
                .iter()
                .find(|tab| tab["id"] == id)
                .and_then(|tab| tab["url"].as_str())
        };
        for tabs in self.active_tabs.values_mut() {
            tabs.retain(|tab, origin| {
                url_of(*tab).and_then(access::origin).as_deref() == Some(origin.as_str())
            });
        }
        let live = |tab: &Option<i64>| tab.is_none_or(|tab| url_of(tab).is_some());
        let closed_tab_panels: Vec<_> = self
            .panels
            .keys()
            .filter(|key| !live(&key.tab_id))
            .copied()
            .collect();
        for key in closed_tab_panels {
            self.close_panel(key, cx);
        }
        self.panel_paths.retain_live_tabs(live);
        self.panel_enabled.retain_live_tabs(live);
        self.badges.retain_live_tabs(live);
        self.tab_icons.retain(|(_, tab), _| {
            i64::try_from(*tab)
                .ok()
                .is_some_and(|id| url_of(id).is_some())
        });
        self.popup_pages.retain_live_tabs(live);
    }

    /// Answers the calls whose new page has its id by now.
    pub(super) fn answer_later(&mut self, cx: &App) {
        for later in std::mem::take(&mut self.later) {
            let value = match &later.waiting {
                Waiting::Tab {
                    tab,
                    window,
                    window_id,
                    as_window,
                } => {
                    let tab = window.read(cx).ok().and_then(|browser| {
                        browser.extension_tab_info(*tab, *window_id, &self.tab_ids, cx)
                    });
                    tab.map(|tab| {
                        let id = tab["id"].as_i64().unwrap_or_default();
                        let tab = self.tab_seen_by(&later.extension, tab);
                        if *as_window {
                            json!({
                                "id": TAB_WINDOW_BASE + id,
                                "focused": true,
                                "incognito": false,
                                "type": "normal",
                                "state": "normal",
                                "alwaysOnTop": false,
                                "tabs": [tab],
                            })
                        } else {
                            tab
                        }
                    })
                }
                Waiting::PageWindow(id) => self.page_window_info(*id, &later.extension, cx),
            };
            match value {
                Some(value) => self.reply(&later.extension, &later.call, Ok(value), cx),
                None if later.asked.elapsed() > LATER_LIMIT => self.reply(
                    &later.extension,
                    &later.call,
                    Err("The page went away".into()),
                    cx,
                ),
                None => self.later.push(later),
            }
        }
    }

    pub(super) fn run_call(
        &mut self,
        extension: &str,
        call: &Call,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        if self
            .held
            .iter()
            .any(|(owner, held, _)| owner == extension && held.id == call.id)
        {
            self.hold(extension, &call.id, cx);
            return Ok(Outcome::Pending);
        }
        if self
            .later
            .iter()
            .any(|later| later.extension == extension && later.call == call.id)
            || self.has_in_flight_auth(extension, &call.id)
        {
            return Ok(Outcome::Pending);
        }
        let args = call.args.as_slice();
        let first = args.first().unwrap_or(&Value::Null);
        let second = args.get(1).unwrap_or(&Value::Null);
        let done = |value| Ok(Outcome::Done(value));
        let access = self.access_of(extension);
        let needs = |permission: &str| {
            if access.has(permission) {
                Ok(())
            } else {
                Err(format!("This extension does not have {permission}"))
            }
        };
        if let Some((ns, _)) = call.method.split_once('.') {
            if matches!(ns, "sidePanel" | "contextMenus" | "identity") {
                needs(ns)?;
            }
        }
        match call.method.as_str() {
            "state" => {
                if let Some(active) = self.active_tab_id(cx) {
                    self.unfreeze_tab(active, cx);
                }
                let snapshot = self.snapshot(cx);
                let granted = self.granted_tabs(extension);
                let tabs: Vec<_> = snapshot
                    .tabs
                    .into_iter()
                    .map(|tab| access::tab_for(&access, &granted, tab))
                    .collect();
                done(json!({
                    "tabs": tabs,
                    "windows": snapshot.windows,
                    "focused": snapshot.focused,
                }))
            }
            "tabs.create" => self.create_tab(extension, first, cx),
            "tabs.remove" => {
                let ids: Vec<i64> = first
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_i64)
                    .collect();
                // All or none, as Chrome checks them all first.
                if ids.iter().any(|id| self.holds_welcome(*id, cx)) {
                    return Err(windows::NOT_YET.into());
                }
                for id in ids {
                    self.close_tab(id, cx);
                }
                done(Value::Null)
            }
            // Asked by the shim before what it does with Chromium itself:
            // reloading a tab, going back or forward in it, unloading it.
            "tabs.mayChange" => {
                let id = first.as_i64().ok_or("no tab id")?;
                self.unfreeze_tab(id, cx);
                match self.holds_welcome(id, cx) {
                    true => Err(windows::NOT_YET.into()),
                    false => done(Value::Null),
                }
            }
            "tabs.update" => {
                let id = first.as_i64().ok_or("no tab id")?;
                self.unfreeze_tab(id, cx);
                self.update_tab(extension, id, second, cx)
                    .map(Outcome::Done)
            }
            "tabs.captureVisibleTab" => self.capture_tab(extension, &call.id, first, second, cx),
            // A popup asked for during a first run waits for it to be done,
            // to open in a window of its own as it would have.
            "windows.create"
                if crate::browser::onboarding_under_way() && windows::is_popup(first) =>
            {
                // One each: the newest stands for the rest, which are told no,
                // or an extension asking on every tab that loads behind the
                // welcome page would open a window for each when it is done.
                let older = self.held.iter().position(|(owner, ..)| owner == extension);
                if let Some(index) = older {
                    let (_, older, _) = self.held.remove(index);
                    self.reply(extension, &older.id, Err(windows::NOT_YET.into()), cx);
                }
                self.held
                    .push((extension.to_string(), call.clone(), Instant::now()));
                self.hold(extension, &call.id, cx);
                Ok(Outcome::Pending)
            }
            "windows.create" => self.create_window(extension, first, cx),
            "windows.update" => {
                let id = first.as_i64().ok_or("no window id")?;
                self.update_window(id, second, cx);
                self.refresh_bounds(cx);
                let snapshot = self.snapshot(cx);
                done(
                    snapshot
                        .windows
                        .into_iter()
                        .find(|window| window["id"] == id)
                        .unwrap_or_else(|| json!({ "id": id })),
                )
            }
            "windows.remove" => {
                let id = first.as_i64().ok_or("no window id")?;
                let onboarding = |handle: &WindowHandle<BrowserWindow>| {
                    handle.read(cx).is_ok_and(|this| this.is_onboarding())
                };
                if id >= TAB_WINDOW_BASE {
                    if !self.close_tab(id - TAB_WINDOW_BASE, cx) {
                        return Err(windows::NOT_YET.into());
                    }
                } else if self
                    .windows
                    .iter()
                    .any(|(window, handle)| *window == id && onboarding(handle))
                {
                    // A first run's window is the whole browser.
                    return Err(windows::NOT_YET.into());
                } else if self.is_sign_in_window(id) {
                    return Err(format!("No window with id: {id}"));
                } else if !self.close_page_window(id, cx) {
                    let window = self.windows.iter().find(|(window, _)| *window == id);
                    if let Some((_, handle)) = window {
                        handle
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    }
                }
                done(Value::Null)
            }
            "action.set" => {
                let name = first.as_str().ok_or("no action")?;
                self.set_action(extension, name, second, cx)?;
                done(Value::Null)
            }
            "action.openPopup" => {
                // Over a first run's welcome page there is no address bar
                // for it to hang from, nor anything of the browser to use.
                if self.first_run_in_front(cx) {
                    return Err(windows::NOT_YET.into());
                }
                let (page, anchor) = (self.popup_page(extension, cx), self.default_anchor(cx));
                let page = page.ok_or("This extension has no popup")?;
                self.open_popup(extension, &page, anchor, cx);
                done(Value::Null)
            }
            "sidePanel.open" => {
                // No room beside a first run's welcome page.
                if self.first_run_in_front(cx) {
                    return Err(windows::NOT_YET.into());
                }
                if let Some(tab_id) = first["tabId"].as_i64().or_else(|| self.active_tab_id(cx)) {
                    self.unfreeze_tab(tab_id, cx);
                }
                self.open_panel(extension, first, cx)?;
                done(Value::Null)
            }
            "sidePanel.close" => {
                self.close_panel_matching(extension, first, cx);
                done(Value::Null)
            }
            "sidePanel.setOptions" => {
                if let Some(tab_id) = first["tabId"].as_i64() {
                    self.unfreeze_tab(tab_id, cx);
                }
                self.set_panel_options(extension, first, cx)?;
                done(Value::Null)
            }
            "sidePanel.setPanelBehavior" => {
                if first["openPanelOnActionClick"] == true {
                    self.panel_on_click.insert(extension.to_string());
                } else {
                    self.panel_on_click.remove(extension);
                }
                done(Value::Null)
            }
            "runtime.contexts" => done(self.page_contexts(extension, cx).into()),
            "page.close" => {
                self.close_page(extension, first.as_i64(), second.as_str(), cx);
                done(Value::Null)
            }
            "contextMenus.create" => {
                let name = self
                    .extension(extension)
                    .map(|extension| extension.info.name.clone())
                    .unwrap_or_default();
                update_menus(&self.key, |menus| menus.create(extension, &name, first))?;
                done(Value::Null)
            }
            "contextMenus.update" => {
                update_menus(&self.key, |menus| menus.update(extension, first, second))?;
                done(Value::Null)
            }
            "contextMenus.remove" => {
                update_menus(&self.key, |menus| menus.remove(extension, first));
                done(Value::Null)
            }
            "contextMenus.removeAll" => {
                update_menus(&self.key, |menus| menus.remove_all(extension));
                done(Value::Null)
            }
            "identity.launchWebAuthFlow" => self.start_web_auth(extension, &call.id, first, cx),
            "identity.getAuthToken" => self.start_auth_token(extension, &call.id, first, cx),
            "identity.removeCachedAuthToken" => {
                let token = first["token"].as_str().unwrap_or_default();
                self.tokens
                    .retain(|(owner, _), (held, _)| owner != extension || held != token);
                done(Value::Null)
            }
            "identity.clearAllCachedAuthTokens" => {
                self.tokens.retain(|(owner, _), _| owner != extension);
                done(Value::Null)
            }
            _ => Err(format!(
                "{} does not support {}",
                crate::brand::SHORT_NAME,
                call.method
            )),
        }
    }

    pub(super) fn focused_window(&self, cx: &App) -> Option<(i64, WindowHandle<BrowserWindow>)> {
        let active = cx.active_window();
        let live = |(_, handle): &&(i64, WindowHandle<BrowserWindow>)| handle.read(cx).is_ok();
        self.windows
            .iter()
            .filter(live)
            .find(|(_, handle)| Some(handle.window_id()) == active.map(|w| w.window_id()))
            .or_else(|| {
                self.windows
                    .iter()
                    .filter(live)
                    .find(|(id, _)| *id == self.seen.focused)
            })
            .or_else(|| self.windows.iter().find(live))
            .copied()
    }

    pub(super) fn create_tab(
        &mut self,
        extension: &str,
        properties: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let url = match properties["url"].as_str() {
            Some(url) => access::resolve_url(extension, url)?,
            None => home_url(),
        };
        let background = properties["active"].as_bool() == Some(false);
        let (window_id, handle) = self.focused_window(cx).ok_or("No window")?;
        let profile = self.profile.clone();
        let tab = handle
            .update(cx, |this, window, cx| {
                this.open_extension_tab(url, profile, background, window, cx)
            })
            .map_err(|error| error.to_string())?;
        Ok(Outcome::Opened(Waiting::Tab {
            tab,
            window: handle,
            window_id,
            as_window: false,
        }))
    }

    /// `windows.create` for an ordinary window: Orbit puts the page in a tab.
    pub(super) fn create_window_as_tab(
        &mut self,
        extension: &str,
        url: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        match self.create_tab(extension, &json!({ "url": url }), cx)? {
            Outcome::Opened(Waiting::Tab {
                tab,
                window,
                window_id,
                ..
            }) => Ok(Outcome::Opened(Waiting::Tab {
                tab,
                window,
                window_id,
                as_window: true,
            })),
            other => Ok(other),
        }
    }

    /// The window and browser-side id of the tab extensions call `id`.
    pub(super) fn find_tab(&self, id: i64, cx: &App) -> Option<(WindowHandle<BrowserWindow>, u64)> {
        self.windows.iter().find_map(|(_, handle)| {
            let tab = handle
                .read(cx)
                .ok()?
                .tab_with_extension_id(id, &self.tab_ids, cx)?;
            Some((*handle, tab))
        })
    }

    /// Resumes a frozen Chromium tab before an extension acts on it.
    pub(super) fn unfreeze_tab(&self, id: i64, cx: &App) {
        let Some((handle, tab)) = self.find_tab(id, cx) else {
            return;
        };
        let Ok(browser) = handle.read(cx) else {
            return;
        };
        if let Some(webview) = browser
            .all_tabs()
            .find(|t| t.id == tab)
            .and_then(|t| t.webview.as_ref())
        {
            webview.read(cx).unfreeze();
        }
    }

    /// Whether an open extension side panel or active extension access holds
    /// a tab in `window_id` (optionally identified by Chromium `target_id`)
    /// so idle freezing/sleeping skips it.
    pub(in crate::browser) fn holds_target(
        &self,
        window_id: WindowId,
        target_id: Option<&str>,
    ) -> bool {
        let Some((ext_window_id, _)) = self
            .windows
            .iter()
            .find(|(_, handle)| handle.window_id() == window_id)
        else {
            return false;
        };
        let ext_tab_id = target_id.and_then(|id| self.tab_ids.get(id).copied());
        self.panel_or_access_holds(*ext_window_id, ext_tab_id)
    }

    pub(super) fn panel_or_access_holds(
        &self,
        ext_window_id: i64,
        ext_tab_id: Option<i64>,
    ) -> bool {
        let panel_holds = self.panels.keys().any(|key| {
            key.window_id == ext_window_id
                && (key.tab_id.is_none() || (ext_tab_id.is_some() && key.tab_id == ext_tab_id))
        });
        let access_holds = ext_tab_id.is_some_and(|tid| {
            self.active_tabs
                .values()
                .any(|tabs| tabs.contains_key(&tid))
        });
        panel_holds || access_holds
    }

    /// Closes the tab extensions call `id`. Says no, closing nothing, for a
    /// first run's welcome page: it is all its window has.
    pub(super) fn close_tab(&mut self, id: i64, cx: &mut Context<Self>) -> bool {
        if let Some(window) = self.page_window_with_tab(id, cx) {
            self.close_page_window(window, cx);
        } else if let Some((handle, tab)) = self.find_tab(id, cx) {
            if self.holds_welcome(id, cx) {
                return false;
            }
            handle
                .update(cx, |this, window, cx| this.close_tab(tab, window, cx))
                .ok();
        }
        true
    }

    /// Whether the tab extensions call `id` is a first run's welcome page,
    /// which none of them may change.
    pub(super) fn holds_welcome(&self, id: i64, cx: &App) -> bool {
        self.find_tab(id, cx)
            .is_some_and(|(handle, tab)| handle.read(cx).is_ok_and(|this| this.holds_welcome(tab)))
    }

    pub(super) fn update_tab(
        &mut self,
        extension: &str,
        id: i64,
        properties: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let url = properties["url"]
            .as_str()
            .map(|url| access::resolve_url(extension, url))
            .transpose()?;
        if let Some(window) = self.page_window_with_tab(id, cx) {
            return self.update_page_window_tab(window, url, extension, cx);
        }
        let (handle, tab) = self
            .find_tab(id, cx)
            .ok_or_else(|| format!("No tab with id: {id}."))?;
        // A first run's welcome page stays as it is, and says so.
        let changes = url.is_some() || properties["pinned"].is_boolean();
        if changes && self.holds_welcome(id, cx) {
            return Err(windows::NOT_YET.into());
        }
        let active = properties["active"].as_bool() == Some(true);
        let pinned = properties["pinned"].as_bool();
        let muted = properties["muted"].as_bool();
        handle
            .update(cx, |this, window, cx| {
                this.update_extension_tab(tab, url, active, pinned, muted, window, cx)
            })
            .map_err(|error| error.to_string())?;
        let window_id = self
            .windows
            .iter()
            .find(|(_, window)| *window == handle)
            .map_or(0, |(id, _)| *id);
        Ok(handle
            .read(cx)
            .ok()
            .and_then(|this| this.extension_tab_info(tab, window_id, &self.tab_ids, cx))
            .map_or(Value::Null, |tab| self.tab_seen_by(extension, tab)))
    }

    /// The picture behind `tabs.captureVisibleTab`. Chrome wants `<all_urls>`
    /// or activeTab for it, and never lets it near pages of the browser's own.
    pub(super) fn capture_tab(
        &mut self,
        extension: &str,
        call: &str,
        window: &Value,
        options: &Value,
        cx: &mut Context<Self>,
    ) -> Result<Outcome, String> {
        let snapshot = self.snapshot(cx);
        // Below zero is `WINDOW_ID_CURRENT`.
        let window_id = window
            .as_i64()
            .filter(|id| *id >= 0)
            .unwrap_or(snapshot.focused);
        let tab = snapshot
            .tabs
            .iter()
            .find(|tab| tab["active"] == true && tab["windowId"] == window_id)
            .ok_or("No active tab")?;
        let id = tab["id"].as_i64().ok_or("No active tab")?;
        self.unfreeze_tab(id, cx);
        let url = tab["url"].as_str().unwrap_or_default();
        let allowed = self.granted_tabs(extension).contains(&id)
            || (self.access_of(extension).captures_everywhere()
                && access::host_matches("<all_urls>", url));
        if !allowed {
            return Err("Either the '<all_urls>' or 'activeTab' permission is required.".into());
        }
        let target = self
            .tab_ids
            .iter()
            .find(|(_, tab)| **tab == id)
            .map(|(target, _)| target.clone())
            .ok_or("No active tab")?;
        let format = match options["format"].as_str() {
            Some("png") => "png",
            None | Some("jpeg") => "jpeg",
            Some(format) => return Err(format!("Unknown image format: {format}")),
        };
        let quality =
            (format == "jpeg").then(|| options["quality"].as_u64().unwrap_or(92).min(100) as u8);
        let (extension, call) = (extension.to_string(), call.to_string());
        cx.spawn(async move |this, cx| {
            let picture = cx
                .background_executor()
                .spawn(async move { gpui_cef::extensions::capture_page(&target, format, quality) })
                .await;
            let result = picture.map(|data| format!("data:image/{format};base64,{data}").into());
            this.update(cx, |this, cx| this.reply(&extension, &call, result, cx))
                .ok();
        })
        .detach();
        Ok(Outcome::Pending)
    }

    /// The tab an action's badge or popup is being looked up for.
    pub(super) fn active_tab_id(&self, cx: &App) -> Option<i64> {
        let (window_id, _) = self.focused_window(cx)?;
        self.snapshot(cx)
            .tabs
            .iter()
            .find(|tab| tab["active"] == true && tab["windowId"] == window_id)
            .and_then(|tab| tab["id"].as_i64())
    }

    pub(super) fn set_action(
        &mut self,
        extension: &str,
        name: &str,
        details: &Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = details["tabId"].as_i64();
        if let Some(tab) = tab {
            let known = self
                .snapshot(cx)
                .tabs
                .iter()
                .any(|known| known["id"] == tab);
            if !known {
                return Err(format!("No tab with id: {tab}."));
            }
        }
        match name {
            "setBadgeText" => {
                let text = details["text"].as_str().unwrap_or_default();
                self.badges.entry(extension, tab).or_default().text =
                    text.chars().take(MAX_BADGE).collect();
            }
            "setBadgeBackgroundColor" => {
                if let Some(color) = badge_color(&details["color"]) {
                    self.badges.entry(extension, tab).or_default().color = color;
                }
            }
            "setPopup" => {
                // An empty one means none, and clicks go to the extension.
                let page = match details["popup"].as_str().unwrap_or_default() {
                    "" => String::new(),
                    page => access::own_page(extension, page)
                        .ok_or_else(|| format!("Cannot use {page} as a popup"))?,
                };
                self.popup_pages.insert(extension, tab, page);
            }
            "setIcon" => {
                let image =
                    if let Some(data_url) = details["dataUrl"].as_str().filter(|s| !s.is_empty()) {
                        Some(
                            decode_icon_data_url(data_url)
                                .ok_or_else(|| "Invalid icon data URL".to_string())?,
                        )
                    } else if let Some(path) = details["path"].as_str().filter(|s| !s.is_empty()) {
                        let ext_dir = self
                            .extensions
                            .iter()
                            .find(|ext| ext.id == extension)
                            .map(|ext| ext.info.dir.as_path())
                            .ok_or_else(|| "Unknown extension".to_string())?;
                        Some(
                            decode_extension_icon_path(ext_dir, path)
                                .ok_or_else(|| format!("Invalid icon path: {path}"))?,
                        )
                    } else {
                        None
                    };
                if let Some(image) = image {
                    if let Some(tab_id) = tab.and_then(|id| u64::try_from(id).ok()) {
                        self.tab_icons
                            .insert((extension.to_string(), tab_id), image);
                    } else {
                        self.icons.insert(extension.to_string(), image);
                    }
                }
            }
            _ => {}
        }
        cx.notify();
        Ok(())
    }
}

impl Hub {
    // The toolbar buttons

    pub(super) fn popup_page(&self, extension: &str, cx: &App) -> Option<String> {
        let tab = self.active_tab_id(cx);
        let page = match self.popup_pages.get(extension, tab) {
            Some(page) => Some(page.clone()),
            None => self.extension(extension)?.info.popup.clone(),
        };
        page.filter(|page| !page.is_empty())
    }

    pub(super) fn badge(&self, extension: &str, tab: Option<i64>) -> Option<&Badge> {
        let non_empty = |t| self.badges.get(extension, t).filter(|b| !b.text.is_empty());
        tab.and_then(|t| non_empty(Some(t)))
            .or_else(|| non_empty(None))
    }

    pub(super) fn dynamic_icon(
        &self,
        extension: &str,
        tab: Option<i64>,
    ) -> Option<Arc<RenderImage>> {
        if let Some(tab_id) = tab.and_then(|id| u64::try_from(id).ok()) {
            if let Some(image) = self.tab_icons.get(&(extension.to_string(), tab_id)) {
                return Some(image.clone());
            }
        }
        self.icons.get(extension).cloned()
    }

    /// A click on an extension's button: its popup, or else its own handler.
    pub(super) fn press(&mut self, extension: &str, anchor: PopupAnchor, cx: &mut Context<Self>) {
        let just_closed = self
            .popup_closed
            .as_ref()
            .is_some_and(|(closed, at)| closed == extension && at.elapsed() < POPUP_REOPEN_GUARD);
        if just_closed {
            return;
        }
        self.grant_active_tab(extension, cx);
        let active_tab = self.active_tab_id(cx);
        if self.panel_on_click.contains(extension)
            && self.toggle_panel_for_tab(extension, active_tab, cx)
        {
            return;
        }
        if let Some(page) = self.popup_page(extension, cx) {
            self.open_popup(extension, &page, anchor, cx);
            return;
        }
        // Orbit has no menu of side panels, so with no popup this is the one way
        // to reach a panel. The extension still hears the click: it may open
        // the panel itself, which changes nothing.
        if self.panel_path(extension, active_tab).is_some() {
            self.toggle_panel_for_tab(extension, active_tab, cx);
        }
        if let Some(args) = action_clicked_args(self.active_tab_for(extension, cx)) {
            self.send_event(extension, "action.onClicked", args, cx);
        } else {
            self.request_tab_ids(cx);
        }
    }

    /// The active tab, the way this extension is allowed to have it.
    pub(super) fn active_tab_for(&self, extension: &str, cx: &App) -> Option<Value> {
        let tab = self.active_tab_id(cx).and_then(|id| {
            self.snapshot(cx)
                .tabs
                .into_iter()
                .find(|tab| tab["id"] == id)
        });
        tab.map(|tab| self.tab_seen_by(extension, tab))
    }

    /// Top-right toolbar anchor, for popups an extension asks for itself.
    pub(super) fn default_anchor(&self, cx: &mut App) -> PopupAnchor {
        self.focused_window(cx)
            .and_then(|(_, handle)| {
                handle
                    .update(cx, |_, window, cx| {
                        let bounds = window.bounds();
                        PopupAnchor::for_window(
                            window,
                            cx,
                            bounds.origin.x + bounds.size.width - px(SIDEBAR_PAD_X),
                            bounds.origin.y
                                + px(crate::browser::top_tabs::toolbar_anchor_base_y() + 4.),
                            true,
                        )
                    })
                    .ok()
            })
            .unwrap_or_else(|| PopupAnchor {
                anchor_x: px(420.),
                anchor_y: px(80.),
                align_right: true,
                display_id: None,
                work_area: Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(1280.), px(800.)),
                },
            })
    }

    pub(super) fn open_popup(
        &mut self,
        extension: &str,
        page: &str,
        anchor: PopupAnchor,
        cx: &mut Context<Self>,
    ) {
        self.close_popup(cx);
        let Some(page) = access::own_page(extension, page) else {
            log::warn!("{extension} asked for a popup outside itself");
            log::debug!("the popup it asked for was {page}");
            return;
        };
        let url = format!("chrome-extension://{extension}/{page}");
        let hub = cx.entity();
        let initial_bounds = compute_popup_bounds(anchor, size(px(320.), px(120.)));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(initial_bounds)),
            display_id: anchor.display_id,
            titlebar: None,
            // Background launches and test runs must not steal the keyboard.
            focus: !crate::launch_in_background(),
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let owner = extension.to_string();
        let page_options = self.page_options(url);
        let mut made = None;
        let opened = cx.open_window(options, |window, cx| {
            let page = cx.new(|cx| {
                Webview::new(
                    window,
                    cx,
                    WebviewOptions {
                        windowed: true,
                        corner_radius: POPUP_RADIUS,
                        ..page_options
                    },
                )
            });
            window.focus(&page.focus_handle(cx), cx);
            made = Some(page.clone());
            cx.new(|cx| PopupWindow::new(owner, page, hub, anchor, window, cx))
        });
        let owner_window_id = self.focused_window(cx).map(|(id, _)| id);
        match (opened, made) {
            (Ok(window), Some(page)) => {
                self.popup = Some(OpenPopup {
                    extension: extension.to_string(),
                    window,
                    page,
                    owner_window_id,
                })
            }
            (Err(error), _) => log::error!("could not open an extension's popup: {error}"),
            (Ok(_), None) => {}
        }
    }

    pub(super) fn close_popup_if(&mut self, window_id: WindowId, cx: &mut Context<Self>) {
        if popup_matches_window(self.popup.as_ref().map(|p| p.window.window_id()), window_id) {
            self.close_popup(cx);
        }
    }

    pub(super) fn on_popup_released(&mut self, window_id: WindowId) {
        if popup_matches_window(self.popup.as_ref().map(|p| p.window.window_id()), window_id) {
            if let Some(popup) = self.popup.take() {
                self.popup_closed = Some((popup.extension, Instant::now()));
            }
        }
    }

    pub(super) fn close_popup(&mut self, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        self.popup_closed = Some((popup.extension, Instant::now()));
        // Not from inside a callback of that very window.
        cx.defer(move |cx| {
            popup
                .window
                .update(cx, |_, window, _| window.remove_window())
                .ok();
        });
    }

    pub(super) fn open_options(&mut self, extension: &str, cx: &mut Context<Self>) {
        let page = self
            .extension(extension)
            .and_then(|extension| extension.info.options.clone());
        if let Some(page) = page {
            if let Err(error) = self.create_tab(extension, &json!({ "url": page }), cx) {
                log::warn!("could not open an extension's options: {error}");
            }
        }
    }
}
