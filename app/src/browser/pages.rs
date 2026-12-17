//! Orbit's own pages: what they ask of the browser, and what it tells them.
//!
//! The pages themselves are in `extensions/`. Everything here reaches this
//! file through orbit-core's hidden page, and even so nothing is taken on
//! trust: a setting is checked by `settings.rs`, a download is named by our own
//! key, a command must be in the table, and a page never gives a path.

use std::{collections::VecDeque, time::Duration};

use gpui::{App, Context, Global, InteractiveElement, PathPromptOptions, Window, WindowHandle};
use gpui_cef::DownloadAction;
use serde_json::{json, Value};

use super::{
    extensions::eval_in_core, links::frontmost_window, shared::SharedSpaces, BrowserWindow,
    WindowStart,
};
use crate::{
    actions::{
        command_named, LoadUnpackedExtension, ManageExtensions, ReaderMode, ShowAbout,
        ShowDownloads, ShowExtensions, ShowHistory, ShowImport, ShowPasswords, ShowSettings,
        ShowSiteInfo,
    },
    default_browser,
    downloads::Downloads,
    extensions::page_url,
    history::{self, History},
    prefs, reader, settings,
    settings::Settings,
    site_settings, sync,
};

/// How many reader articles stay around for Back and Forward.
const MAX_ARTICLES: usize = 16;
/// What an export is called until someone says otherwise.
const EXPORT_NAME: &str = concat!(crate::brand::short_name!(), " Export.json");

/// Articles waiting for their reader page.
#[derive(Default)]
struct Articles {
    next: u64,
    kept: VecDeque<(u64, Value)>,
}

impl Global for Articles {}

impl Articles {
    fn add(&mut self, article: Value) -> u64 {
        self.next += 1;
        self.kept.push_back((self.next, article));
        if self.kept.len() > MAX_ARTICLES {
            self.kept.pop_front();
        }
        self.next
    }

    fn get(&self, id: u64) -> Option<&Value> {
        let found = self.kept.iter().find(|(kept, _)| *kept == id);
        found.map(|(_, article)| article)
    }
}

/// A reader article on its way from the page in this tab.
pub(super) struct ReaderRequest {
    tab: u64,
    /// In every message of the script that was run, and known to nothing else.
    nonce: String,
    pieces: reader::Pieces,
}

pub(crate) fn browser_windows_front_first(
    cx: &App,
) -> impl Iterator<Item = WindowHandle<BrowserWindow>> {
    cx.window_stack()
        .filter(|stack| !stack.is_empty())
        .unwrap_or_else(|| cx.windows())
        .into_iter()
        .filter_map(|window| window.downcast::<BrowserWindow>())
}

fn front_window(cx: &App) -> Option<WindowHandle<BrowserWindow>> {
    let active = cx
        .active_window()
        .and_then(|window| window.downcast::<BrowserWindow>());
    // With another app in front no window is active: the one on top then.
    active.or_else(|| browser_windows_front_first(cx).next())
}

/// The frontmost normal (non-private, non-agent) browser window, for imports
/// triggered from Settings or the CLI.
pub(crate) fn normal_browser_window(cx: &App) -> Option<WindowHandle<BrowserWindow>> {
    browser_windows_front_first(cx)
        .find(|window| {
            window
                .read(cx)
                .is_ok_and(|this| this.refuses_import().is_none())
        })
        .or_else(|| front_window(cx))
}

/// The window with Orbit's page `name` in one of its tabs, front first: the
/// one whose page sent a request, since pages don't say which tab they are
/// in. Only if no window has it, the one in front.
fn window_showing(name: &str, cx: &App) -> Option<WindowHandle<BrowserWindow>> {
    let showing = page_url(name).and_then(|url| {
        browser_windows_front_first(cx).find(|window| {
            window
                .read(cx)
                .is_ok_and(|this| this.all_tabs().any(|tab| tab.url(cx).starts_with(&url)))
        })
    });
    showing.or_else(|| front_window(cx))
}

/// What the History menu lists as recently closed, to tell when it changes.
#[derive(Default)]
struct ListedClosed(Vec<String>);
impl gpui::Global for ListedClosed {}

/// Puts the front window's closed tabs in the History menu. The menu bar is
/// the app's, not a window's, so this runs whenever a window changes or
/// another comes to the front, and rebuilds the menus only for a new list.
pub(super) fn sync_history_menu(cx: &mut App) {
    let closed = front_window(cx)
        .and_then(|window| window.read(cx).ok())
        .map(|window| window.recently_closed())
        .unwrap_or_default();
    if cx
        .try_global::<ListedClosed>()
        .is_some_and(|listed| listed.0 == closed)
    {
        return;
    }
    log::debug!("history menu: {} recently closed", closed.len());
    cx.set_menus(crate::actions::menus(&closed));
    cx.set_global(ListedClosed(closed));
}

/// Tells a page something. If it is not open nobody hears.
fn post(page: &str, mut state: Value, cx: &App) {
    state["to"] = page.into();
    eval_in_core(&format!("window.__orbitPage?.({state})"), cx);
}

/// Tells an import page (`welcome` or `settings`) what an import is doing now.
pub(super) fn post_import_step(target_page: &str, of: &str, step: &str, cx: &App) {
    post(
        target_page,
        json!({ of: { "running": true, "step": step } }),
        cx,
    );
}

/// Sends structured per-step progress to an import page (`welcome` or `settings`).
pub(super) fn post_import_progress(target_page: &str, step: &str, steps: Vec<Value>, cx: &App) {
    post(
        target_page,
        json!({ "import": { "running": true, "step": step, "steps": steps } }),
        cx,
    );
}

/// Asks an already-open Settings page to switch to `tab` immediately.
pub(super) fn post_settings_tab(tab: &str, cx: &App) {
    post("settings", json!({ "openTab": tab }), cx);
}

/// Tells `sedna://downloads` the list as it is now.
pub(crate) fn send_downloads_to_page(downloads: Value, cx: &App) {
    post("downloads", json!({ "downloads": downloads }), cx);
}

fn send_settings(error: Option<String>, cx: &App) {
    let current = settings::current();
    post(
        "settings",
        json!({
            "settings": current.to_json(),
            "choices": settings::choices(),
            "defaultBrowser": default_browser::is_default(),
            "openAtLogin": crate::login_item::is_on(),
            "savesPasswords": gpui_cef::saves_passwords(),
            "usageCounts": crate::telemetry::available(),
            "sites": remembered_sites(),
            "spaces": space_choices(cx),
            "agentSpaces": crate::agent::space_levels(cx),
            "agentTool": crate::agent::tool_path(),
            "agentCli": orbit_agent::install::cli_install_status().to_json(),
            "error": error,
        }),
        cx,
    );
}

/// The spaces changed. An open Settings page lists them, for its routes.
pub(super) fn send_spaces(cx: &App) {
    post("settings", json!({ "spaces": space_choices(cx) }), cx);
}

/// The spaces a link from another app can be sent to.
fn space_choices(cx: &App) -> Vec<Value> {
    let spaces = SharedSpaces::names(cx).into_iter();
    spaces
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect()
}

/// One row for each thing decided for a site, for Settings to list.
fn remembered_sites() -> Vec<Value> {
    let sites = site_settings::sites();
    let rows = sites.iter().flat_map(|site| {
        site.permissions.iter().map(|permission| {
            json!({
                "host": site.origin,
                "kind": permission.kind,
                "permission": permission.label(),
                "allowed": permission.allowed,
            })
        })
    });
    rows.collect()
}

fn send_welcome(cx: &App) {
    let state = json!({
        "defaultBrowser": default_browser::is_default(),
        "savesPasswords": gpui_cef::saves_passwords(),
        // The question, while there is one to ask; the page leaves the step
        // out otherwise.
        "usageQuestion": crate::telemetry::should_ask().then(crate::telemetry::question),
    });
    post("welcome", state, cx);
}

fn apply_privacy(cx: &App) {
    let current = settings::current();
    let wanted = json!({
        "blockThirdPartyCookies": current.block_third_party_cookies,
        "doNotTrack": current.do_not_track,
    });
    eval_in_core(&format!("window.__orbitPrivacy?.({wanted})"), cx);
}

fn apply_global_adblock(cx: &App) {
    for window in cx.windows() {
        if let Some(handle) = window.downcast::<crate::browser::BrowserWindow>() {
            let _ = handle.read_with(cx, |this, cx| this.apply_global_adblock(cx));
        }
    }
}

fn apply_tab_bar_layout_change(cx: &mut App) {
    for window in cx.windows() {
        if let Some(handle) = window.downcast::<crate::browser::BrowserWindow>() {
            let _ = handle.update(cx, |this, _, cx| this.apply_tab_bar_layout_change(cx));
        }
    }
}

/// The hidden page is up: what had to wait for it can go ahead.
fn on_core_ready(cx: &mut App) {
    apply_privacy(cx);
    refresh_history(crate::extensions::MAIN_PROFILE, cx);
    // A first run's window has waited for this: its page can load now. The
    // page says when it is done, and only then is the profile through it.
    if let Some(handle) = front_window(cx) {
        handle
            .update(cx, |this, window, cx| {
                if this.is_onboarding() {
                    this.show_welcome(window, cx)
                }
            })
            .ok();
    }
}

/// What the hidden page said that the extensions hub does not deal with
/// itself. The hub has checked that it came from there.
pub(super) fn on_core_message(message: &Value, cx: &mut App) {
    if message["ready"] == true {
        on_core_ready(cx);
    } else if let Some(error) = message["privacyError"].as_str() {
        log::warn!("could not apply privacy settings: {error}");
    } else if message.get("page").is_some() {
        on_page_request(&message["page"], cx);
    }
}

/// What a profile's hidden page found in that profile's history.
pub(super) fn on_history(profile: &str, found: &Value, cx: &mut App) {
    let found = history::parse(found);
    log::debug!("history: {} pages from profile {profile:?}", found.len());
    History::global(cx).update(cx, |history, cx| history.add(profile, found, cx));
}

/// Asks a profile's hidden page for its recent history, unless it just was.
pub(super) fn refresh_history(profile: &str, cx: &mut App) {
    History::global(cx).update(cx, |history, cx| history.refresh(profile, cx));
}

fn on_page_request(request: &Value, cx: &mut App) {
    let page = request["page"].as_str().unwrap_or_default();
    let action = request["action"].as_str().unwrap_or_default();
    match (page, action) {
        (_, "lang") => post(
            "*",
            json!({ "action": "language", "lang": crate::i18n::code() }),
            cx,
        ),
        ("settings", "load") => send_settings(None, cx),
        ("settings", "set") => change_setting(request, cx),
        ("settings", "agent-cli-install") => {
            let error = orbit_agent::install::install_cli(None, None).err();
            send_settings(error, cx);
        }
        ("settings", "agent-cli-uninstall") => {
            let error = orbit_agent::install::uninstall_cli(None).err();
            send_settings(error, cx);
        }
        ("settings", "pick-downloads") => pick_downloads_folder(cx),
        ("settings", "passwords") => run_command("Passwords", cx),
        // For testing without a pointer: gpui draws the strip, so nothing
        // that drives the pages can press its buttons.
        // For testing without a keyboard: any command of the command bar, by
        // name. No page of the browser's sends this.
        ("dev", "command") if crate::dev::var_os("ORBIT_DEV_COMMANDS").is_some() => {
            run_command(request["name"].as_str().unwrap_or_default(), cx)
        }
        // A tab in the window in front, with no page having to be clicked.
        ("dev", "open") if crate::dev::var_os("ORBIT_DEV_COMMANDS").is_some() => {
            let url = request["url"].as_str().unwrap_or_default().to_string();
            if let Some(handle) = normal_browser_window(cx).or_else(|| front_window(cx)) {
                handle
                    .update(cx, |this, window, cx| this.open_tab(url, window, cx))
                    .ok();
            }
        }
        // The tabs a launch after a crash brought back asleep, woken as a
        // click on each window's tab would. Every restored window is woken so
        // an asleep tab in a background window is not left behind.
        ("dev", "wake") if crate::dev::var_os("ORBIT_DEV_COMMANDS").is_some() => {
            for window in cx.windows() {
                if let Some(handle) = window.downcast::<BrowserWindow>() {
                    handle
                        .update(cx, |this, window, cx| this.wake_asleep_tab(window, cx))
                        .ok();
                }
            }
        }
        // And the dialog New Space puts up, filled in and answered.
        ("dev", "space-answer") if crate::dev::var_os("ORBIT_DEV_COMMANDS").is_some() => {
            if let Some(handle) = front_window(cx) {
                cx.defer(move |cx| {
                    handle
                        .update(cx, |this, _, cx| this.dev_answer_space_dialog_now(cx))
                        .ok();
                });
            }
        }
        // Tucks private windows behind the front normal window without taking
        // OS focus, so a private window opened at the same bounds does not
        // occlude every normal tab on smaller displays.
        ("dev", "lower-private") if crate::dev::var_os("ORBIT_DEV_COMMANDS").is_some() => {
            let target = normal_browser_window(cx).and_then(|handle| {
                handle
                    .update(cx, |this, window, _| {
                        (!this.is_private())
                            .then(|| crate::window_chrome::window_number(window))
                            .flatten()
                    })
                    .ok()
                    .flatten()
            });
            if let Some(target_number) = target {
                for window in cx.windows() {
                    if let Some(handle) = window.downcast::<BrowserWindow>() {
                        handle
                            .update(cx, |this, window, cx| {
                                if this.is_private() {
                                    crate::window_chrome::show_behind(
                                        window,
                                        Some(target_number),
                                        cx,
                                    );
                                }
                            })
                            .ok();
                    }
                }
            }
        }
        ("settings", "export") => export(cx),
        ("settings", "import") => import(cx),
        ("settings" | "welcome", "default-browser") => {
            crate::system::make_default_browser(cx);
            send_settings(None, cx);
            send_welcome(cx);
        }
        ("settings", "open-at-login") => {
            let on = request["on"].as_bool().unwrap_or(false);
            let error = crate::login_item::set(on).err().map(|error| {
                crate::i18n::tf(
                    || format!("无法更改开机自启设置：{error}"),
                    || format!("Could not change opening at login: {error}"),
                )
            });
            send_settings(error, cx);
        }
        ("settings", "site-forget") => {
            let origin = request["host"].as_str().unwrap_or_default();
            let kind = request["kind"].as_str().unwrap_or_default();
            site_settings::revoke(origin, kind, cx);
            send_settings(None, cx);
        }
        ("settings", "history-cleared") => clear_own_history(request["hours"].as_u64(), cx),
        ("settings" | "history", "history-changed") => {
            History::global(cx).update(cx, |history, cx| history.reload(cx));
        }
        ("about", "notices") => show_notice(request["which"].as_str().unwrap_or_default(), cx),
        ("downloads", _) => on_downloads_request(action, request, cx),
        ("reader", "load") => {
            let id = request["id"].as_u64();
            let article = id.and_then(|id| cx.try_global::<Articles>()?.get(id));
            post("reader", json!({ "id": id, "article": article }), cx);
        }
        ("welcome", "load") => send_welcome(cx),
        ("welcome", "import-scan" | "import-run") => {
            on_import_request("welcome", action, request, cx)
        }
        ("welcome", "import-safari") => import_safari("welcome", cx),
        ("settings", "import-scan" | "import-run") => {
            on_import_request("settings", action, request, cx)
        }
        ("settings", "import-pick-folder") => pick_custom_import_folder(cx),
        ("settings", "import-open-privacy") => {
            std::process::Command::new("/usr/bin/open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
                .spawn()
                .ok();
        }
        ("settings", "import-safari") => import_safari("settings", cx),
        ("settings", "import-open-space") => {
            if let Some(space_id) = request["spaceId"].as_u64() {
                if let Some(handle) = normal_browser_window(cx) {
                    handle
                        .update(cx, |this, window, cx| {
                            window.activate_window();
                            this.switch_to_space_id(space_id, window, cx);
                        })
                        .ok();
                }
            }
        }
        ("welcome", "finish") => {
            // Only a yes counts as one, as for usage counts.
            let block_ads = request["ads"] == true;
            if let Some(handle) = front_window(cx) {
                handle
                    .update(cx, |this, window, cx| {
                        this.finish_welcome(block_ads, window, cx)
                    })
                    .ok();
            }
        }
        ("welcome", "usage") => {
            // Only a yes counts as one: anything else is a no.
            crate::telemetry::answer(request["agreed"] == true, cx);
            send_welcome(cx);
        }
        _ => log::warn!("unknown request from {page}: {action}"),
    }
}

/// Moving in from another browser, for Settings › Import or Onboarding.
fn on_import_request(target_page: &'static str, action: &str, request: &Value, cx: &mut App) {
    if action == "import-scan" {
        cx.spawn(async move |cx| {
            let (sources, icons) = cx
                .background_executor()
                .spawn(async {
                    let sources = crate::browser_import::scan();
                    let icons = crate::browser_import::icons(&sources);
                    (sources, icons)
                })
                .await;
            let sources: Vec<Value> = sources
                .iter()
                .map(|source| {
                    let mut row = source.to_json();
                    row["icon"] = json!(icons.get(source.browser.key));
                    row
                })
                .collect();
            cx.update(|cx| post(target_page, json!({ "import": { "sources": sources } }), cx));
        })
        .detach();
        return;
    }
    let choice = crate::browser_import::Choice::from_request(request);
    let handle = if target_page == "welcome" {
        window_showing("welcome", cx)
    } else {
        normal_browser_window(cx)
    };
    let Some(handle) = handle else {
        let error = crate::i18n::t("请先打开一个浏览器窗口。", "Open a browser window first.");
        post(target_page, json!({ "import": { "error": error } }), cx);
        return;
    };
    let Ok(task) = handle.update(cx, |this, _, cx| {
        this.run_import(choice, Some(target_page), cx)
    }) else {
        let error = crate::i18n::t("窗口已关闭。", "The window closed.");
        post(target_page, json!({ "import": { "error": error } }), cx);
        return;
    };
    post(target_page, json!({ "import": { "running": true } }), cx);
    cx.spawn(async move |cx| {
        let result = task.await;
        let trouble = match &result {
            Ok(done) => done["warnings"][0].as_str().map(str::to_string),
            Err(error) => Some(error.clone()),
        };
        let reply = match result {
            Ok(done) => json!({ "import": { "done": done } }),
            Err(error) => json!({ "import": { "error": error } }),
        };
        cx.update(|cx| {
            if target_page == "welcome" {
                if let Some(why) = trouble.filter(|_| window_showing("welcome", cx).is_none()) {
                    let text = crate::i18n::tf(
                        || format!("部分数据未能成功导入：{why}"),
                        || format!("The import didn't all come over: {why}"),
                    );
                    if let Some(front) = front_window(cx) {
                        front
                            .update(cx, |this, _, cx| this.show_toast(text, cx))
                            .ok();
                    }
                }
            }
            post(target_page, reply, cx);
            // Refresh Settings spaces list if new Spaces were created.
            send_spaces(cx);
        });
    })
    .detach();
}

/// Lets the user pick an arbitrary Chromium User Data directory from Settings › Import.
fn pick_custom_import_folder(cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(crate::i18n::t("选择用户数据文件夹", "Choose User Data Folder").into()),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(folders))) = picked.await else {
            return;
        };
        let Some(folder) = folders.into_iter().next() else {
            return;
        };
        let dir_str = folder.to_string_lossy().to_string();
        let sources = cx
            .background_executor()
            .spawn(async move { crate::browser_import::scan_custom_chromium(&folder, None) })
            .await;
        let rows: Vec<Value> = sources
            .iter()
            .map(crate::browser_import::Source::to_json)
            .collect();
        cx.update(|cx| {
            post(
                "settings",
                json!({
                    "import": {
                        "customDir": dir_str,
                        "customSources": rows,
                    }
                }),
                cx,
            );
        });
    })
    .detach();
}

/// Safari's export: the user picks the .zip Safari saved, and it is read off
/// the main thread.
fn import_safari(target_page: &'static str, cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(crate::i18n::t("导入", "Import").into()),
    });
    cx.spawn(async move |cx| {
        let file = match picked.await {
            Ok(Ok(Some(files))) => files.into_iter().next(),
            _ => None,
        };
        let Some(file) = file else {
            cx.update(|cx| post(target_page, json!({ "safari": {} }), cx));
            return;
        };
        let task = cx.update(|cx| {
            let handle = if target_page == "welcome" {
                window_showing("welcome", cx)
            } else {
                normal_browser_window(cx)
            }
            .ok_or_else(|| {
                crate::i18n::t("请先打开一个浏览器窗口。", "Open a browser window first.")
            })?;
            let task = handle
                .update(cx, |this, _, cx| {
                    this.run_safari_import(file, target_page, cx)
                })
                .map_err(|_| crate::i18n::t("窗口已关闭。", "The window closed."))?;
            post(target_page, json!({ "safari": { "running": true } }), cx);
            Ok::<_, &str>(task)
        });
        let reply = match task {
            Ok(task) => match task.await {
                Ok(done) => json!({ "safari": { "done": done } }),
                Err(error) => json!({ "safari": { "error": error } }),
            },
            Err(error) => json!({ "safari": { "error": error } }),
        };
        cx.update(|cx| {
            post(target_page, reply, cx);
            send_spaces(cx);
        });
    })
    .detach();
}

/// Chromium has cleared its history. This is the copy only the browser knows
/// of: the Downloads page's list. `hours` of zero is all of it.
fn clear_own_history(hours: Option<u64>, cx: &mut App) {
    let hours = hours.unwrap_or(0);
    let span = (hours > 0).then(|| Duration::from_secs(hours.saturating_mul(3600)));
    Downloads::global(cx).update(cx, |downloads, cx| {
        downloads.forget_finished_within(span, cx)
    });
    cx.background_executor()
        .spawn(async move { crate::browser_import::history::clear_within(span) })
        .detach();
}

fn change_setting(request: &Value, cx: &mut App) {
    let key = request["key"].as_str().unwrap_or_default();
    match settings::current().with_change(key, &request["value"]) {
        Ok(changed) => {
            if changed.app_icon != settings::current().app_icon {
                crate::app_icon::apply(&changed.app_icon);
            }
            settings::set(changed);
            apply_privacy(cx);
            if key == "usage_counts" {
                crate::telemetry::send_due(cx);
            }
            if key == "agents" {
                crate::agent::apply_setting(cx);
            }
            if key == "adblock" {
                apply_global_adblock(cx);
            }
            if matches!(key, "tab_bar_layout" | "reset_appearance") {
                apply_tab_bar_layout_change(cx);
                cx.refresh_windows();
            }
            if matches!(
                key,
                "background_material"
                    | "background_tint"
                    | "background_tint_strength"
                    | "reset_appearance"
            ) {
                cx.refresh_windows();
            }
            if key == "ui_language" {
                let closed = front_window(cx)
                    .and_then(|window| window.read(cx).ok())
                    .map(|window| window.recently_closed())
                    .unwrap_or_default();
                cx.set_menus(crate::actions::menus(&closed));
                cx.set_dock_menu(crate::actions::dock_menu());
                cx.refresh_windows();
                let _ = crate::extensions::write_core();
                post(
                    "*",
                    json!({ "action": "language", "lang": crate::i18n::code() }),
                    cx,
                );
            }
            send_settings(None, cx);
        }
        Err(error) => send_settings(Some(error), cx),
    }
}

fn on_downloads_request(action: &str, request: &Value, cx: &mut App) {
    let downloads = Downloads::global(cx);
    if action == "load" {
        let list = downloads.read(cx).list().to_page();
        send_downloads_to_page(list, cx);
        return;
    }
    if action == "forget-finished" {
        downloads.update(cx, |downloads, cx| downloads.forget_finished(cx));
        return;
    }
    let Some(key) = request["key"].as_u64() else {
        return;
    };
    let control = |action| {
        move |downloads: &mut Downloads, cx: &mut Context<Downloads>| {
            downloads.control(key, action, cx)
        }
    };
    match action {
        "pause" => downloads.update(cx, control(DownloadAction::Pause)),
        "resume" => downloads.update(cx, control(DownloadAction::Resume)),
        "cancel" => downloads.update(cx, control(DownloadAction::Cancel)),
        "reveal" => downloads.read(cx).reveal(key, cx),
        "open" => downloads.read(cx).open(key, cx),
        "forget" => downloads.update(cx, |downloads, cx| downloads.forget(key, cx)),
        _ => log::warn!("unknown request from Downloads: {action}"),
    }
}

/// Runs a command from the table, in the window in front.
fn run_command(name: &str, cx: &mut App) {
    use gpui::Focusable as _;
    let Some(command) = command_named(name) else {
        log::warn!("a page asked for a command that does not exist: {name}");
        return;
    };
    log::info!("command: {name}");
    if let Some(handle) = front_window(cx) {
        handle
            .update(cx, |this, window, cx| {
                let root_focus = this.focus_handle(cx);
                if !root_focus.contains_focused(window, cx) {
                    window.focus(&root_focus, cx);
                }
                window.dispatch_action((command.action)(), cx);
            })
            .ok();
    }
}

/// The notices xtask puts in the bundle's `Contents/Resources`, by the name
/// the About page asks for each by. Nothing else can be asked for.
fn notice_file(which: &str) -> Option<&'static str> {
    match which {
        "third-party" => Some("THIRD_PARTY_NOTICES.txt"),
        "chromium" => Some("CREDITS.html"),
        _ => None,
    }
}

/// Opens a notice in a tab of the window in front, as a file: Chromium
/// shows both kinds, and they are the bundle's own, never a page's.
fn show_notice(which: &str, cx: &mut App) {
    let Some(name) = notice_file(which) else {
        log::warn!("the About page asked for a notice that does not exist: {which}");
        return;
    };
    // `Contents/MacOS/orbit-browser` to `Contents/Resources`.
    let path = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("Resources").join(name)))
        .filter(|path| path.is_file());
    let Some(handle) = front_window(cx) else {
        return;
    };
    handle
        .update(cx, |this, window, cx| match path {
            Some(path) => this.open_tab(super::links::file_url(&path), window, cx),
            None => this.show_toast(
                crate::i18n::tf(
                    || format!("此版本不包含 {name}"),
                    || format!("This build has no {name}"),
                ),
                cx,
            ),
        })
        .ok();
}

/// Only this picker sets the downloads folder, so no page can name one.
fn pick_downloads_folder(cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(crate::i18n::t("选择", "Choose").into()),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(folders))) = picked.await else {
            return;
        };
        let Some(folder) = folders.into_iter().next() else {
            return;
        };
        cx.update(|cx| {
            settings::set(Settings {
                downloads_dir: Some(folder),
                ..(*settings::current()).clone()
            });
            send_settings(None, cx);
        });
    })
    .detach();
}

fn toast(text: &'static str, cx: &mut App) {
    if let Some(handle) = front_window(cx) {
        handle
            .update(cx, |this, _, cx| this.show_toast(text, cx))
            .ok();
    }
}

fn export(cx: &mut App) {
    let home = std::env::var_os("HOME").map_or_else(std::env::temp_dir, Into::into);
    let picked = cx.prompt_for_new_path(&home, Some(EXPORT_NAME));
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(path))) = picked.await else {
            return;
        };
        let file = sync::export(prefs::portable(), &settings::current());
        let written = cx
            .background_executor()
            .spawn(async move { prefs::write_atomic(&path, file.to_string().as_bytes()) })
            .await;
        cx.update(|cx| match written {
            Ok(()) => toast(crate::i18n::t("已导出", "Exported"), cx),
            Err(error) => {
                log::warn!("could not export: {error}");
                send_settings(
                    Some(crate::i18n::t("无法写入该文件", "That file could not be written").into()),
                    cx,
                );
            }
        });
    })
    .detach();
}

fn read_export(path: &std::path::Path) -> Result<String, String> {
    let unreadable =
        |_| crate::i18n::t("无法读取该文件", "That file could not be read").to_string();
    let length = std::fs::metadata(path).map_err(unreadable)?.len();
    if !sync::is_reasonable_size(length) {
        return Err(crate::i18n::t(
            concat!(
                "该文件过大，不是来自 ",
                crate::brand::short_name!(),
                " 的导出文件"
            ),
            concat!(
                "That file is too big to be an export from ",
                crate::brand::short_name!()
            ),
        )
        .into());
    }
    std::fs::read_to_string(path).map_err(unreadable)
}

fn import(cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(crate::i18n::t("导入", "Import").into()),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(files))) = picked.await else {
            return;
        };
        let Some(file) = files.into_iter().next() else {
            return;
        };
        let text = cx
            .background_executor()
            .spawn(async move { read_export(&file) })
            .await;
        cx.update(|cx| {
            let imported = text.and_then(|text| sync::parse(&text, &settings::current()));
            match imported {
                Ok(imported) => finish_import(imported, cx),
                Err(error) => send_settings(Some(error), cx),
            }
        });
    })
    .detach();
}

/// Settings come from the Settings window, which is not a browser window, so
/// the spaces and pins go to the person's own browser window in front: not a
/// private window or an agent's, neither of which saves its sidebar, so what
/// came would be shown there and never kept. With none of the person's own
/// open, nothing is changed, settings included, and the page says why.
fn finish_import(imported: sync::Imported, cx: &mut App) {
    let Some(handle) = frontmost_window(cx) else {
        send_settings(
            Some(
                crate::i18n::t(
                    "请先打开一个普通窗口（非无痕窗口）以导入数据",
                    "Open one of your own windows, not a private one, to import into",
                )
                .into(),
            ),
            cx,
        );
        return;
    };
    let refused = handle
        .read(cx)
        .map(|this| this.refuses_import())
        .unwrap_or_else(|_| Some(crate::i18n::t("窗口已关闭。", "The window closed.")));
    if let Some(why) = refused {
        send_settings(Some(why.trim_end_matches(['.', '。']).to_string()), cx);
        return;
    }
    settings::set(imported.settings);
    apply_privacy(cx);
    apply_global_adblock(cx);
    send_settings(None, cx);
    let sync::Imported {
        spaces, favorites, ..
    } = imported;
    handle
        .update(cx, |this, _, cx| {
            this.add_imported(spaces, favorites, cx);
            this.show_toast(crate::i18n::t("已导入", "Imported"), cx);
        })
        .ok();
}

/// Orbit's pages talk to a hidden page in the main profile, which a private
/// window's pages cannot reach, so they open in a normal window. So do those
/// asked for in an agent's window: they are the person's, with what every
/// space has seen and what agents may do, and no agent's to read.
pub(super) fn show_outside_private(url: String, cx: &mut App) {
    let Some(handle) = frontmost_window(cx) else {
        crate::open_window(WindowStart::urls(vec![url]), cx);
        return;
    };
    handle
        .update(cx, |this, window, cx| {
            window.activate_window();
            this.show_page(url, window, cx);
        })
        .ok();
}

impl BrowserWindow {
    /// The shortcuts and commands that open Orbit's pages.
    pub(super) fn on_page_actions<E: InteractiveElement>(element: E, cx: &mut Context<Self>) -> E {
        element
            .on_action(cx.listener(|this, _: &ShowAbout, window, cx| {
                this.open_own_page("about", window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowImport, window, cx| {
                this.open_settings_tab(Some("import"), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowHistory, window, cx| {
                this.open_own_page("history", window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowDownloads, window, cx| {
                this.open_own_page("downloads", window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowPasswords, window, cx| this.open_passwords(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ReaderMode, _, cx| this.start_reader(cx)))
            .on_action(cx.listener(|this, _: &ManageExtensions, _, cx| this.manage_extensions(cx)))
            .on_action(
                cx.listener(|this, _: &ShowSiteInfo, window, cx| this.open_site_info(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowExtensions, _, cx| this.manage_extensions(cx)))
            .on_action(cx.listener(|this, _: &LoadUnpackedExtension, _, cx| this.load_unpacked(cx)))
    }

    /// Shows the settings, in their own window over this one.
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_tab(None, window, cx);
    }

    /// Shows the settings window, optionally landing straight on `tab` (e.g. `"import"`).
    pub(super) fn open_settings_tab(
        &mut self,
        tab: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(url) = page_url("settings") else {
            return self.open_own_page("settings", window, cx);
        };
        let around = (
            window.bounds(),
            window.display(cx).map(|display| display.id()),
        );
        let url = match tab {
            Some(tab) => format!("{url}#{tab}"),
            None => match crate::dev::var("ORBIT_DEV_SETTINGS") {
                Ok(tab) if tab.bytes().all(|byte| byte.is_ascii_lowercase()) => {
                    format!("{url}#{tab}")
                }
                _ => url,
            },
        };
        cx.defer(move |cx| super::settings_window::show(url, Some(around), cx));
    }

    /// Shows `sedna://<name>`, in the tab already on it if there is one.
    pub(super) fn open_own_page(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match page_url(name) {
            Some(url) if self.is_private() || self.is_agent() => {
                cx.defer(move |cx| show_outside_private(url, cx))
            }
            Some(url) => self.show_page(url, window, cx),
            None => self.show_toast(
                crate::i18n::tf(
                    || format!("不存在 {}://{name}", crate::brand::SCHEME),
                    || format!("There is no {}://{name}", crate::brand::SCHEME),
                ),
                cx,
            ),
        }
    }

    /// Asks the page in this tab for its article.
    pub(super) fn start_reader(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let (id, url) = (tab.id, tab.url(cx));
        // The reader page lives in the main profile, out of reach from here,
        // and sending the article elsewhere would take it out of the window.
        if self.is_private() {
            self.show_toast(
                crate::i18n::t(
                    "无痕窗口中不支持阅读模式",
                    "Reader mode is not available in private windows",
                ),
                cx,
            );
            return;
        }
        // Its page is one of Orbit's own, which an agent's window never has.
        if self.is_agent() {
            self.show_toast(
                crate::i18n::t(
                    "Agent 窗口中不支持阅读模式",
                    "Reader mode is not available in an agent's window",
                ),
                cx,
            );
            return;
        }
        if !url.starts_with("https://") && !url.starts_with("http://") {
            self.show_toast(
                crate::i18n::t("阅读模式仅适用于网页", "Reader mode is for web pages"),
                cx,
            );
            return;
        }
        let nonce = crate::page_channel::new_token();
        let script = reader::script(&nonce);
        self.reader = Some(ReaderRequest {
            tab: id,
            nonce,
            pieces: Default::default(),
        });
        self.with_page(cx, |page| page.eval(&script));
    }

    /// A message from a page. Only the article that was asked for, from the
    /// tab it was asked of, is taken. Even that is only as good as the page.
    pub(super) fn on_orbit_page_message(
        &mut self,
        tab_id: u64,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(piece) = message.strip_prefix(reader::MESSAGE_PREFIX) else {
            return;
        };
        let Some(request) = self.reader.as_mut().filter(|request| request.tab == tab_id) else {
            return;
        };
        let Some(piece) = piece
            .strip_prefix(request.nonce.as_str())
            .and_then(|piece| piece.strip_prefix(':'))
        else {
            return;
        };
        let finished = match request.pieces.add(piece) {
            Ok(None) => return,
            Ok(Some(text)) => Some(text),
            Err(()) => None,
        };
        self.reader = None;
        let tab = self.all_tabs().find(|tab| tab.id == tab_id);
        let page = tab.and_then(|tab| tab.webview.clone());
        let own_profile = tab.is_some_and(|tab| tab.profile.is_some());
        let url = tab.map(|tab| tab.url(cx)).unwrap_or_default();
        let article = finished.and_then(|text| reader::article(&text, &url));
        let (Some(page), Some(article)) = (page, article) else {
            self.show_toast(
                crate::i18n::t(
                    "此页面中没有可提取的文章",
                    "There is no article on this page",
                ),
                cx,
            );
            return;
        };
        let articles = cx.default_global::<Articles>();
        let id = articles.add(article);
        let Some(address) = page_url(&format!("reader?id={id}")) else {
            return;
        };
        // A tab's page stays in its profile, and the reader page only works
        // in the main one, so a Space with its own profile gets a new tab.
        if own_profile {
            self.open_tab(address, window, cx);
        } else {
            page.read(cx).load_url(&address);
        }
    }

    /// Adds favorites to the space showing, but not ones it has already.
    fn add_imported_favorites(&mut self, pins: Vec<prefs::SavedPin>, cx: &mut Context<Self>) {
        for pin in pins {
            if self.space().favorites.iter().any(|tab| tab.url == pin.url) {
                continue;
            }
            let id = self.add_tab(pin.url, pin.title, "world", true);
            if let Some(tab) = self.tab_mut(id) {
                if pin.profile.is_some() {
                    tab.profile = pin.profile;
                }
                tab.name = pin.name;
            }
            self.move_to_favorites(id, usize::MAX, cx);
        }
    }

    /// Adds what a file brought: spaces that are new, and pins not already
    /// there. Nothing here is taken away.
    pub(super) fn add_imported(
        &mut self,
        spaces: Vec<prefs::SavedSpace>,
        favorites: Vec<prefs::SavedPin>,
        cx: &mut Context<Self>,
    ) {
        let showing = self.current;
        for saved in spaces {
            let found = self
                .spaces
                .iter()
                .position(|space| space.name == saved.name);
            self.current = found.unwrap_or_else(|| {
                let mut s = super::Space::new(
                    crate::prefs::new_space_id(),
                    saved.name,
                    saved.icon,
                    saved.theme,
                );
                s.pins_collapsed = saved.pins_collapsed;
                s.keep_warm = saved.keep_warm;
                s.folders = super::folders::saved_folders(&saved.folders);
                s.profile = saved.profile;
                self.spaces.push(s);
                self.spaces.len() - 1
            });
            // Into a space that was here, folders of the same name are one.
            let folders = self.merge_imported_folders(&saved.folders);
            for pin in saved.pins {
                if !self.tabs().iter().any(|tab| tab.url == pin.url) {
                    let folder = pin.folder.and_then(|id| folders.get(&id).copied());
                    let id = self.add_tab(pin.url, pin.title, "world", true);
                    if let Some(tab) = self.tab_mut(id) {
                        tab.folder = folder;
                        tab.name = pin.name;
                    }
                }
            }
            self.settle_pins();
            self.add_imported_favorites(saved.favorites, cx);
        }
        // A file from before each space had its own.
        for pin in favorites {
            self.current = self.favorite_home(pin.profile.as_deref());
            self.add_imported_favorites(vec![pin], cx);
        }
        self.current = showing;
        self.save_spaces(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_about_page_can_ask_for_the_two_notices_only() {
        assert_eq!(notice_file("third-party"), Some("THIRD_PARTY_NOTICES.txt"));
        assert_eq!(notice_file("chromium"), Some("CREDITS.html"));
        assert_eq!(notice_file("../../etc/passwd"), None);
    }

    #[test]
    fn only_the_latest_articles_are_kept() {
        let mut articles = Articles::default();
        let first = articles.add(json!(1));
        assert_eq!(articles.get(first), Some(&json!(1)));
        let mut last = first;
        for number in 0..MAX_ARTICLES {
            last = articles.add(json!(number));
        }
        assert_eq!(articles.get(first), None);
        assert!(articles.get(last).is_some());
        assert_eq!(articles.get(0), None);
    }
}
