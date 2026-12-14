//! Extension [`Hub`] lifecycle, profile loading, management UI, install/remove, and pinning.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{px, App, AppContext, Context, Task, Window};
use gpui_cef::{Webview, WebviewEvent, WebviewOptions};
use serde_json::{json, Value};

use super::menus::{self, update_menus};
use super::toolbar::{shown_pins, STORE_URL};
use super::types::{manage_entry, same_path, Disabled, Extension, Offer, LIST_ATTEMPTS};
use super::windows;
use super::{
    all_hubs, eval_in_core, hub, hub_for, launched_id, next_window_id, profile_key, restart_host,
    CoreHost, Hub, Hubs, Launched,
};
use crate::{
    browser::{extensions::toolbar::MAX_PINNED, BrowserWindow},
    extensions::{self, Info, Staged},
};

impl Hub {
    /// Hooks a new browser window up to every hub, and starts the main
    /// profile's hub with the first one.
    pub(super) fn attach(
        profile: Option<String>,
        window: &mut Window,
        cx: &mut Context<BrowserWindow>,
    ) {
        let browser = cx.entity();
        let Some(handle) = window.window_handle().downcast::<BrowserWindow>() else {
            return;
        };
        if hub(cx).is_none() {
            {
                let hub = cx.new(|_| Hub {
                    key: extensions::MAIN_PROFILE.to_string(),
                    ..Hub::default()
                });
                cx.set_global(Hubs(vec![(
                    extensions::MAIN_PROFILE.to_string(),
                    hub.clone(),
                )]));
                hub.update(cx, |hub, cx| {
                    hub.pinned = extensions::pinned();
                    hub.listen_for_shortcuts(cx);
                    hub.schedule_updates(cx);
                    hub.load_installed(cx);
                });
            }
        }
        // One number for the window, whichever hub an extension asks.
        let id = next_window_id();
        cx.observe_window_activation(window, |this, window, _cx| {
            if window.is_window_active() && !this.is_private() && !this.is_agent() {
                menus::set_active_menu_profile(&profile_key(this.extensions_profile()));
            }
        })
        .detach();
        cx.on_release(move |_, cx| {
            cx.defer(move |cx| {
                for hub in all_hubs(cx) {
                    hub.update(cx, |hub, cx| hub.prune_windows(cx));
                }
            });
        })
        .detach();
        for hub in all_hubs(cx) {
            cx.observe(&hub, |this, _, cx| {
                this.sync_store_buttons(cx);
                cx.notify();
            })
            .detach();
            hub.update(cx, |hub, cx| {
                hub.windows.push((id, handle));
                let observer = cx.observe(&browser, |hub, _, cx| hub.schedule_sync(cx));
                hub.window_observers.insert(id, observer);
            });
        }
        // The space it opens on may be on a profile of its own.
        if let Some(profile) = profile {
            cx.defer(move |cx| Hub::start_for(&profile, cx));
        }
    }

    /// Starts a profile's hub, the first time a space on that profile shows.
    /// Its pages can only open once the profile has loaded.
    pub(super) fn start_for(profile: &str, cx: &mut App) {
        if hub_for(Some(profile), cx).is_some() {
            return;
        }
        let Some(main) = hub(cx) else { return };
        let (windows, pinned) = {
            let main = main.read(cx);
            let live_windows: Vec<_> = main
                .windows
                .iter()
                .copied()
                .filter(|(_, handle)| handle.read(cx).is_ok())
                .collect();
            (live_windows, main.pinned.clone())
        };
        let key = profile_key(Some(profile));
        let hub = cx.new(|_| Hub {
            profile: Some(profile.to_string()),
            key: key.clone(),
            windows: windows.clone(),
            pinned,
            ..Hub::default()
        });
        if let Some(hubs) = cx.try_global::<Hubs>().map(|hubs| hubs.0.clone()) {
            let mut hubs = hubs;
            hubs.push((key, hub.clone()));
            cx.set_global(Hubs(hubs));
        }
        for &(window_id, handle) in &windows {
            let hub = hub.clone();
            handle
                .update(cx, |_, _, cx| {
                    let browser = cx.entity();
                    cx.observe(&hub, |this, _, cx| {
                        this.sync_store_buttons(cx);
                        cx.notify();
                    })
                    .detach();
                    hub.update(cx, |hub, cx| {
                        let observer = cx.observe(&browser, |hub, _, cx| hub.schedule_sync(cx));
                        hub.window_observers.insert(window_id, observer);
                    });
                })
                .ok();
        }
        let path = crate::browser::profiles::folder(profile);
        hub.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                // Until the profile has loaded, and the main hub has heard what
                // Chromium loaded at launch.
                loop {
                    let ready = this
                        .update(cx, |_, cx| {
                            let launched = cx.has_global::<Launched>();
                            launched && path.as_deref().is_none_or(gpui_cef::profile_ready)
                        })
                        .unwrap_or(true);
                    if ready {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                }
                this.update(cx, |this, cx| this.load_for_profile(cx)).ok();
            })
            .detach();
        });
    }

    /// Where this hub's pages open: its profile.
    pub(super) fn page_options(&self, url: String) -> WebviewOptions {
        WebviewOptions {
            profile: self
                .profile
                .as_deref()
                .and_then(crate::browser::profiles::folder),
            ..WebviewOptions::url(url)
        }
    }

    pub(super) fn is_main(&self) -> bool {
        self.profile.is_none()
    }

    /// Chromium loaded the installed extensions at launch; this finds out
    /// their ids and opens their host pages.
    pub(super) fn load_installed(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // Chromium can be slow to answer right after it starts, most of
            // all when no page is loading: after a crash the tabs come back
            // asleep, and a window behind others gets little time to run. One
            // unanswered question used to leave every extension, Orbit's own
            // included, off until the next launch. So it is asked again.
            let mut attempt = 1;
            let loaded = loop {
                let answer = cx
                    .background_executor()
                    .spawn(async { gpui_cef::extensions::loaded() })
                    .await;
                match answer {
                    Ok(loaded) => break loaded,
                    Err(error) if attempt < LIST_ATTEMPTS => {
                        log::warn!("could not list extensions, asking again: {error}");
                        attempt += 1;
                    }
                    Err(error) => {
                        log::error!("could not list extensions: {error}");
                        return;
                    }
                }
            };
            this.update(cx, |this, cx| {
                cx.set_global(Launched(loaded));
                this.load_for_profile(cx);
                this.dev_install(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Puts this profile's extensions up, and has what Chromium loaded but
    /// this profile does not have turned off.
    pub(super) fn load_for_profile(&mut self, cx: &mut Context<Self>) {
        let loaded = cx
            .try_global::<Launched>()
            .map(|launched| launched.0.clone())
            .unwrap_or_default();
        let id_of = |dir: &Path| {
            loaded
                .iter()
                .find(|(_, path)| same_path(path, dir))
                .map(|(id, _)| id.clone())
        };
        // Orbit's own first: it turns the others off, and tells tab ids.
        let mut dirs = extensions::installed_dirs();
        dirs.sort_by_key(|dir| !extensions::is_core(dir));
        let all_members = dirs
            .first()
            .map(|dir| extensions::all_members(dir))
            .unwrap_or_default();
        for dir in dirs {
            let id = id_of(&dir);
            let mut info = match extensions::info(&dir) {
                Ok(info) => info,
                Err(error) => {
                    log::warn!("{}: {error}", dir.display());
                    continue;
                }
            };
            if extensions::is_core(&dir) {
                match id {
                    Some(id) => self.add(id, info, cx),
                    None => log::warn!("Chromium did not load Orbit's own extension"),
                }
                continue;
            }
            let state = extensions::state_from(&all_members, &dir, &self.key);
            match (state, id) {
                // Turned on as well: Chromium can keep a profile's "off" from
                // before, from a copy of its own installer's or a launch
                // that did not finish.
                (Some(true), Some(id)) => {
                    self.pending.push((id.clone(), true));
                    info.enabled = true;
                    self.add(id, info, cx)
                }
                (Some(true), None) if self.is_main() => {
                    log::warn!("Chromium did not load {}", dir.display())
                }
                // Added here while Orbit ran: it starts with the next launch.
                (Some(true), None) => {
                    self.needs_restart.push(info.name.clone());
                    info.enabled = true;
                    self.disabled.push(Disabled { id: None, info });
                }
                (Some(false), id) => {
                    if let Some(id) = &id {
                        self.pending.push((id.clone(), false));
                    }
                    info.enabled = false;
                    self.disabled.push(Disabled { id, info });
                }
                (None, Some(id)) => self.pending.push((id, false)),
                (None, None) => {}
            }
        }
        self.flush_pending(cx);
        let wanted = crate::dev::var("ORBIT_DEV_EXTENSION_PROFILE").ok();
        if !self.is_main() && wanted.as_deref() == self.profile.as_deref() {
            self.dev_install_here(cx);
            self.dev_press(cx);
        }
        cx.notify();
    }

    /// An extension's info, saying whether it is on in this profile.
    pub(super) fn as_here(&self, mut info: Info) -> Info {
        info.enabled = extensions::state_in(&info.dir, &self.key) == Some(true);
        info
    }

    /// Makes the changes that waited for Orbit's own extension's page.
    pub(super) fn flush_pending(&mut self, cx: &App) {
        if !self.core_ready {
            return;
        }
        for (id, enabled) in std::mem::take(&mut self.pending) {
            self.set_enabled_in_chromium(&id, enabled, cx);
        }
    }

    /// Dev tools, to try extensions without a mouse:
    /// - `ORBIT_DEV_EXTENSION=<folder>[,<folder>...]` installs those with no
    ///   prompt.
    /// - `ORBIT_DEV_STORE_EXTENSION=<id>` does the same from the Web Store.
    /// - `ORBIT_DEV_EXTENSION_PROFILE=<profile>` makes those two install into
    ///   that profile's spaces instead of the main one.
    /// - `ORBIT_DEV_EXTENSION_OFFER=<folder>[,<folder>...]` shows the prompt for
    ///   those.
    /// - `ORBIT_DEV_EXTENSION_PRESS=<name>` presses that extension's button after
    ///   a few seconds.
    /// - `ORBIT_DEV_EXTENSION_REMOVE=<name>` removes it after a few more.
    /// - ORBIT_DEV_EXTENSIONS_MENU=1 opens the puzzle button's list.
    /// - ORBIT_DEV_EXTENSIONS_CLUSTER=1 shows the bubbles of those not pinned,
    ///   as if the pointer stayed on the pinned ones; `replay` has them go
    ///   and come back over and over.
    /// - ORBIT_DEV_MANAGE_EXTENSIONS=1 opens the Manage Extensions page.
    pub(super) fn dev_install(&mut self, cx: &mut Context<Self>) {
        if crate::dev::var("ORBIT_DEV_EXTENSION_PROFILE").is_err() {
            self.dev_install_here(cx);
        }
        self.dev_tools(cx);
    }

    /// The installing part of [`Self::dev_install`], in the hub it is for.
    pub(super) fn dev_install_here(&mut self, cx: &mut Context<Self>) {
        if let Ok(folders) = crate::dev::var("ORBIT_DEV_EXTENSION") {
            let stage = |folder| extensions::stage(Path::new(folder), None);
            match folders.split(',').map(stage).collect() {
                Ok(staged) => self.install(staged, true, cx).detach(),
                Err(error) => log::error!("ORBIT_DEV_EXTENSION: {error}"),
            }
        }
        if let Ok(id) = crate::dev::var("ORBIT_DEV_STORE_EXTENSION") {
            cx.spawn(async move |this, cx| {
                let staged = cx
                    .background_executor()
                    .spawn(async move { extensions::stage_from_store(&id) })
                    .await;
                match staged {
                    Ok(staged) => this
                        .update(cx, |this, cx| this.install(vec![staged], true, cx).detach())
                        .ok(),
                    Err(error) => {
                        log::error!("ORBIT_DEV_STORE_EXTENSION: {error}");
                        None
                    }
                };
            })
            .detach();
        }
    }

    pub(super) fn dev_tools(&mut self, cx: &mut Context<Self>) {
        if let Ok(folders) = crate::dev::var("ORBIT_DEV_EXTENSION_OFFER") {
            self.stage_folders(folders.split(',').map(PathBuf::from).collect(), cx);
        }
        if crate::dev::var("ORBIT_DEV_MANAGE_EXTENSIONS").is_ok() {
            if let Some(url) = extensions::page_url("extensions") {
                self.open_page(url, cx);
            }
        }
        if crate::dev::var("ORBIT_DEV_EXTENSION_PROFILE").is_err() {
            self.dev_press(cx);
        }
    }

    /// ORBIT_DEV_EXTENSION_PRESS and _REMOVE, in the hub they are for.
    pub(super) fn dev_press(&mut self, cx: &mut Context<Self>) {
        let press = crate::dev::var("ORBIT_DEV_EXTENSION_PRESS").ok();
        let remove = crate::dev::var("ORBIT_DEV_EXTENSION_REMOVE").ok();
        if press.is_none() && remove.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let find = |this: &Self, name: &str| {
                let found = this.extensions.iter().find(|e| e.info.name.contains(name));
                found.map(|extension| extension.id.clone())
            };
            cx.background_executor().timer(Duration::from_secs(6)).await;
            if let Some(name) = press {
                this.update(cx, |this, cx| {
                    if let Some(id) = find(this, &name) {
                        let anchor = this.default_anchor(cx);
                        this.press(&id, anchor, cx);
                    }
                })
                .ok();
            }
            cx.background_executor().timer(Duration::from_secs(8)).await;
            if let Some(name) = remove {
                this.update(cx, |this, cx| {
                    if let Some(id) = find(this, &name) {
                        let dir = this.extension(&id).map(|e| e.info.dir.clone());
                        let key = dir.as_deref().map(extensions::folder_key);
                        this.remove(&key.unwrap_or_default(), cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Drops handles, observers, and cached bounds for closed browser windows.
    pub(super) fn prune_windows(&mut self, cx: &App) {
        let mut closed = Vec::new();
        self.windows.retain(|(id, handle)| {
            if handle.read(cx).is_ok() {
                true
            } else {
                closed.push(*id);
                false
            }
        });
        for id in closed {
            self.window_observers.remove(&id);
            self.window_bounds.remove(&id);
        }
    }

    pub(super) fn add(&mut self, id: String, info: Info, cx: &mut Context<Self>) {
        self.prune_windows(cx);
        let Some((_, handle)) = self.windows.first().copied() else {
            return;
        };
        let bridge = format!("chrome-extension://{id}/orbit_bridge/");
        let url = format!("{bridge}host.html");
        // Off-screen and never shown, so it costs no drawing. It outlives the
        // window it is made in: only a native page needs its window.
        let page = self.page_options(url.clone());
        let host = handle.update(cx, |_, window, cx| {
            cx.new(|cx| {
                Webview::new(
                    window,
                    cx,
                    WebviewOptions {
                        frame_rate: 1,
                        suppress_osr_frames: true,
                        initial_bounds: Some(gpui::Bounds {
                            origin: gpui::point(px(0.), px(0.)),
                            size: gpui::size(px(1.), px(1.)),
                        }),
                        // Any extension can send a page it knows the id of
                        // elsewhere with Chromium's own `tabs.update`, and
                        // what loads there could then say anything. Orbit's
                        // own host page is bound the same way.
                        message_source: Some(extensions::host_message_source(&id)),
                        ..page
                    },
                )
            })
        });
        let Ok(host) = host else { return };
        // Sent elsewhere it can no longer speak, and neither can its extension.
        let keep_home = cx.observe(&host, move |_, host, cx| {
            let host = host.read(cx);
            // On that very page, whatever follows it: another file of the
            // bridge's folder could take messages in its name, though it is
            // not running the script that sends them.
            let page = host.url();
            let page = page.split(['#', '?']).next().unwrap_or_default();
            if !host.is_loading() && page != url {
                log::warn!("an extension's host page was sent elsewhere");
                log::debug!("it was sent to {}", host.url());
                host.load_url(&url);
            }
        });
        if extensions::is_core(&info.dir) {
            let messages = cx.subscribe(&host, |this, host, event: &WebviewEvent, cx| {
                match event {
                    WebviewEvent::Message(message) => this.on_core_message(message, cx),
                    // Orbit's pages speak through it, the welcome page too.
                    WebviewEvent::Crashed(_) => restart_host(&host, cx),
                    _ => {}
                }
            });
            // Orbit's own pages live in the main profile only.
            if self.is_main() {
                extensions::core_loaded(&id);
                cx.set_global(CoreHost(host.clone()));
            }
            self.core = Some((host, [messages, keep_home]));
            return;
        }
        let extension = id.clone();
        let ext_broken = id.clone();
        let messages = cx.subscribe(
            &host,
            move |this, host, event: &WebviewEvent, cx| match event {
                WebviewEvent::Message(message) => {
                    if let Some(ext) = this.extensions.iter_mut().find(|e| e.id == ext_broken) {
                        ext.host_broken = false;
                    }
                    this.on_call(&extension, message, cx);
                }
                WebviewEvent::Crashed(_) => {
                    if let Some(ext) = this.extensions.iter_mut().find(|e| e.id == ext_broken) {
                        ext.host_broken = true;
                    }
                    restart_host(&host, cx);
                }
                _ => {}
            },
        );
        self.extensions.retain(|extension| extension.id != id);
        self.extensions.push(Extension {
            id,
            info,
            host,
            host_broken: false,
            _subscriptions: [messages, keep_home],
        });
        self.extensions
            .sort_by_key(|extension| extension.info.name.to_lowercase());
        self.refresh_shortcuts(cx);
        self.schedule_sync(cx);
        self.send_manage_state(cx);
        cx.notify();
    }

    pub(super) fn on_core_message(&mut self, message: &str, cx: &mut Context<Self>) {
        // This is what Orbit's pages' requests rest on. Those travel as console
        // lines, which any page can write, but only into its own webview. The
        // engine takes a line here only if `core.js` wrote it while a page
        // of orbit-core's own folder was showing (`message_source`, checked
        // as each line is written, not when it is handled), and Orbit's pages
        // reach `core.js` on a channel closed to every other origin. This
        // check is a second one: should the webview be showing anything else
        // by now, nothing it said counts.
        let at_home = self
            .core
            .as_ref()
            .is_some_and(|(core, _)| extensions::is_core_host(&core.read(cx).url()));
        if !at_home {
            log::warn!("ignored a message from somewhere other than Orbit's own page");
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            return;
        };
        if message["ready"] == true {
            self.core_ready = true;
            self.flush_pending(cx);
            self.schedule_sync(cx);
            if self.is_main() {
                cx.defer(move |cx| crate::browser::pages::on_core_message(&message, cx));
            } else {
                // Its history can be asked for now, and the command bar may
                // have wanted it already.
                let key = self.key.clone();
                cx.defer(move |cx| crate::browser::pages::refresh_history(&key, cx));
            }
            return;
        }
        if let Ok(targets) = serde_json::from_value::<Vec<(String, i64)>>(message.clone()) {
            // Each answer is the whole list, so closed pages drop out.
            self.tab_ids = targets.into_iter().collect();
            self.schedule_sync(cx);
        } else if message["on"] == true {
            // Back on: only now can its host page load.
            let id = message["enabled"].as_str().unwrap_or_default();
            let index = self
                .disabled
                .iter()
                .position(|d| d.id.as_deref() == Some(id));
            if let Some(disabled) = index.map(|index| self.disabled.remove(index)) {
                self.add(id.to_string(), disabled.info, cx);
            } else if let Some(extension) = self.extension(id) {
                // Its page opened while it was still off, and found nothing.
                let url = format!("chrome-extension://{id}/orbit_bridge/host.html");
                let host = extension.host.read(cx);
                let current = host.url();
                let current_page = current.split(['#', '?']).next().unwrap_or_default();
                if current_page != url || extension.host_broken {
                    host.load_url(&url);
                }
            }
        } else if message.get("history").is_some() {
            // Each profile has its own, and answers for its own.
            let key = self.key.clone();
            cx.defer(move |cx| crate::browser::pages::on_history(&key, &message["history"], cx));
        } else if !self.is_main() {
            // Orbit's pages, and what they ask, are the main profile's.
        } else if let Some(action) = message["manage"]["action"].as_str() {
            let key = message["manage"]["key"].as_str().unwrap_or_default();
            self.on_manage(action, key, cx);
        } else {
            // After this update: pages reach into windows, which reach back.
            cx.defer(move |cx| crate::browser::pages::on_core_message(&message, cx));
        }
    }

    // The Manage Extensions page

    pub(super) fn on_manage(&mut self, action: &str, key: &str, cx: &mut Context<Self>) {
        // The page is the main profile's, but it is about the space in front.
        if self.is_main() {
            if let Some(profile) = self.space_profile(cx) {
                Hub::start_for(&profile, cx);
                if let Some(other) = hub_for(Some(&profile), cx) {
                    let (action, key) = (action.to_string(), key.to_string());
                    other.update(cx, |other, cx| other.on_manage(&action, &key, cx));
                    return;
                }
            }
        }
        match action {
            "list" => self.send_manage_state(cx),
            "enable" => self.enable(key, cx),
            "disable" => self.disable(key, cx),
            "pin" => self.set_pin(key, true, cx),
            "unpin" => self.set_pin(key, false, cx),
            "toggle_pin" => self.toggle_pin(key, cx),
            "remove" => self.remove(key, cx),
            "options" => {
                let id = self
                    .extensions
                    .iter()
                    .find(|extension| extensions::folder_key(&extension.info.dir) == key)
                    .map(|extension| extension.id.clone());
                if let Some(id) = id {
                    self.open_options(&id, cx);
                }
            }
            "store" => self.open_page(STORE_URL.to_string(), cx),
            "update" => self.check_updates(true, cx),
            "ublock" => self.install_ublock_lite(cx),
            "folder" => {
                let Some((_, handle)) = self.focused_window(cx) else {
                    return;
                };
                handle.update(cx, |this, _, cx| this.load_unpacked(cx)).ok();
            }
            _ => log::warn!("unknown request from Manage Extensions: {action}"),
        }
    }

    /// Tells the Manage Extensions page, if it is open, what there is.
    pub(super) fn send_manage_state(&self, cx: &App) {
        let mut list: Vec<&Info> = self
            .extensions
            .iter()
            .map(|extension| &extension.info)
            .chain(self.disabled.iter().map(|disabled| &disabled.info))
            .collect();
        list.sort_by_key(|info| info.name.to_lowercase());
        let extensions: Vec<_> = list
            .into_iter()
            .map(|info| {
                let pinned = info.enabled && self.is_pinned(info);
                manage_entry(info, pinned)
            })
            .collect();
        let state = json!({
            "extensions": extensions,
            "checking": self.checking_updates,
            "note": self.update_note,
            "hasBlocker": self.has(extensions::UBLOCK_LITE),
            "space": self.space_name(cx),
            "maxPinned": MAX_PINNED,
            "pinnedCount": self.shown_pins().len(),
        });
        // Through the main profile's page, which is where Orbit's pages are.
        eval_in_core(&format!("window.__orbitManage?.({state})"), cx);
    }

    /// The profile of the space in front, if it has one of its own.
    pub(super) fn space_profile(&self, cx: &App) -> Option<String> {
        let (_, handle) = self.focused_window(cx)?;
        handle.read(cx).ok()?.space().profile.clone()
    }

    /// What the Manage Extensions page calls this hub's extensions: the
    /// space in front, when it is on this profile.
    pub(super) fn space_name(&self, cx: &App) -> Option<String> {
        let (_, handle) = self.focused_window(cx)?;
        let space = handle.read(cx).ok()?.space();
        let here =
            crate::browser::profiles::same(space.profile.as_deref(), self.profile.as_deref());
        here.then(|| space.name.clone())
    }

    /// Whether this profile has an extension of this id, on or off. A Web
    /// Store extension's folder is named by its id.
    pub(super) fn has(&self, id: &str) -> bool {
        let is_it = |info: &Info| extensions::folder_key(&info.dir) == id;
        self.extension(id).is_some()
            || self.extensions.iter().any(|e| is_it(&e.info))
            || self
                .disabled
                .iter()
                .any(|d| d.id.as_deref() == Some(id) || is_it(&d.info))
    }

    /// Shows a page in a tab, the one already showing it if there is one.
    pub(super) fn open_page(&mut self, url: String, cx: &mut Context<Self>) {
        let Some((_, handle)) = self.focused_window(cx) else {
            return;
        };
        handle
            .update(cx, |this, window, cx| this.show_page(url, window, cx))
            .ok();
    }

    /// Stops an extension without losing its data, which uninstalling it for
    /// a while would risk.
    pub(super) fn disable(&mut self, key: &str, cx: &mut Context<Self>) {
        let index = self
            .extensions
            .iter()
            .position(|extension| extensions::folder_key(&extension.info.dir) == key);
        let Some(extension) = index.map(|index| self.extensions.remove(index)) else {
            return;
        };
        self.forget_pages_of(&extension.id, cx);
        self.set_enabled_in_chromium(&extension.id, false, cx);
        extensions::set_state_in(&extension.info.dir, &self.key, Some(false));
        let info = extensions::info(&extension.info.dir).unwrap_or(extension.info);
        let info = self.as_here(info);
        self.disabled.push(Disabled {
            id: Some(extension.id),
            info,
        });
        self.refresh_shortcuts(cx);
        self.send_manage_state(cx);
        cx.notify();
    }

    /// Closes what an extension has open and drops what it asked for, for when
    /// it stops running.
    pub(super) fn forget_pages_of(&mut self, extension: &str, cx: &mut Context<Self>) {
        let open = self.popup.as_ref();
        if open.is_some_and(|popup| popup.extension == extension) {
            self.close_popup(cx);
        }
        self.close_windows_of(extension, cx);
        // Asked for by a run of it that is over: turned down, for any part of
        // it still waiting.
        let (held, kept) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|(owner, ..)| owner == extension);
        self.held = kept;
        for (_, call, _) in held {
            self.reply(extension, &call.id, Err(windows::NOT_YET.into()), cx);
        }
        update_menus(&self.key, |menus| menus.remove_all(extension));
        self.active_tabs.remove(extension);
        self.badges.remove_extension(extension);
        self.icons.remove(extension);
        self.tab_icons.retain(|(owner, _), _| owner != extension);
        self.popup_pages.remove_extension(extension);
        self.panel_paths.remove_extension(extension);
        self.panel_enabled.remove_extension(extension);
        self.panel_on_click.remove(extension);
        self.tokens.retain(|(owner, _), _| owner != extension);
        self.later.retain(|later| later.extension != extension);
    }

    pub(super) fn enable(&mut self, key: &str, cx: &mut Context<Self>) {
        let index = self
            .disabled
            .iter()
            .position(|disabled| extensions::folder_key(&disabled.info.dir) == key);
        let Some(index) = index else { return };
        extensions::set_state_in(&self.disabled[index].info.dir, &self.key, Some(true));
        if let Ok(info) = extensions::info(&self.disabled[index].info.dir) {
            self.disabled[index].info = self.as_here(info);
        }
        if let Some(id) = self.disabled[index].id.clone() {
            // Moves over when Chromium says it is done (`on_core_message`).
            self.set_enabled_in_chromium(&id, true, cx);
            return;
        }
        // Off since launch: Chromium has yet to load it, which it does live
        // only in the main profile.
        if !self.is_main() {
            let name = self.disabled[index].info.name.clone();
            self.ask_restart(name, cx);
            self.send_manage_state(cx);
            return;
        }
        let disabled = self.disabled.remove(index);
        let dir = disabled.info.dir.clone();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { gpui_cef::extensions::load(&dir) })
                .await;
            this.update(cx, |this, cx| match loaded {
                Ok(id) => {
                    // An update leaves this behind for one Chromium has as
                    // turned off, and loading alone may not turn it on.
                    this.set_enabled_in_chromium(&id, true, cx);
                    this.add(id, disabled.info, cx);
                }
                Err(error) => {
                    log::error!("could not turn an extension on: {error}");
                    this.disabled.push(disabled);
                    this.offer = Some(Offer::Failed(error));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn set_enabled_in_chromium(&mut self, id: &str, enabled: bool, cx: &App) {
        if !self.core_ready {
            self.pending.push((id.to_string(), enabled));
            return;
        }
        if let Some((core, _)) = &self.core {
            let id = Value::from(id);
            core.read(cx)
                .eval(&format!("window.__orbitSetEnabled?.({id}, {enabled})"));
        }
    }

    pub(super) fn extension(&self, id: &str) -> Option<&Extension> {
        self.extensions.iter().find(|extension| extension.id == id)
    }
}

impl Hub {
    // Installing

    /// Fetches an extension from the store, to offer it: in the strip, or,
    /// `from_page`, in the prompt over the store page that asked.
    pub(super) fn fetch_from_store(&mut self, id: String, from_page: bool, cx: &mut Context<Self>) {
        self.store_request = from_page.then(|| id.clone());
        self.offer = Some(Offer::Fetching);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { extensions::stage_from_store(&id) })
                .await;
            this.update(cx, |this, cx| {
                this.offer = Some(match result {
                    Ok(staged) => Offer::Ready {
                        items: vec![staged],
                        skipped: Vec::new(),
                    },
                    Err(error) => {
                        // The page's button only says to try again.
                        if from_page {
                            this.toast(
                                crate::i18n::tf(
                                    || format!("无法添加：{error}"),
                                    || format!("Could not add that: {error}"),
                                ),
                                cx,
                            );
                        }
                        Offer::Failed(error)
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Orbit's answer to ads, through the same offer as any other extension.
    pub(super) fn install_ublock_lite(&mut self, cx: &mut Context<Self>) {
        if self.has(extensions::UBLOCK_LITE) {
            self.toast(
                crate::i18n::t(
                    "已安装 uBlock Origin Lite",
                    "uBlock Origin Lite is already here",
                )
                .into(),
                cx,
            );
        } else {
            self.fetch_from_store(extensions::UBLOCK_LITE.to_string(), false, cx);
        }
    }

    /// Fetches extensions from the Web Store by id and adds them, with no
    /// offer to accept: the user already picked them, when moving in from
    /// another browser. Those here already are left out. Says how many were
    /// added, once they are, and a sentence for each that could not be.
    pub(super) fn import_from_store(
        &mut self,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Task<(usize, Vec<String>)> {
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.has(id) && !extensions::is_installed(id))
            .collect();
        cx.spawn(async move |this, cx| {
            let (items, mut failed) = cx
                .background_executor()
                .spawn(async move {
                    let (mut items, mut failed) = (Vec::new(), Vec::new());
                    for id in ids {
                        match extensions::stage_from_store(&id) {
                            Ok(staged) => items.push(staged),
                            Err(error) => failed.push(crate::i18n::tf(
                                || format!("无法从 Chrome 应用商店获取扩展程序 {id}：{error}。"),
                                || format!(
                                    "The extension {id} couldn't be fetched from the Chrome Web Store: {error}."
                                ),
                            )),
                        }
                    }
                    (items, failed)
                })
                .await;
            // Counted once they are in: one that fails to load is no more
            // there than one that never came.
            let mut count = 0;
            if !items.is_empty() {
                if let Ok(installing) = this.update(cx, |this, cx| this.install(items, false, cx)) {
                    let (added, mut not_added) = installing.await;
                    count = added;
                    failed.append(&mut not_added);
                }
            }
            (count, failed)
        })
    }

    pub(super) fn stage_folders(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.store_request = None;
        self.offer = Some(Offer::Fetching);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (items, skipped) = cx
                .background_executor()
                .spawn(async move {
                    let (mut items, mut skipped) = (Vec::new(), Vec::new());
                    let all = folders.clone();
                    for folder in folders {
                        match extensions::stage(&folder, None) {
                            Ok(staged) => items.push(staged),
                            Err(error) => {
                                let name = extensions::info(&folder).map_or_else(
                                    |_| crate::i18n::t("一个扩展程序", "One extension").to_string(),
                                    |info| info.name,
                                );
                                let Some(replacement) = extensions::replacement_for(&folder) else {
                                    skipped.push(format!("{name}: {error}"));
                                    continue;
                                };
                                skipped.push(crate::i18n::tf(
                                    || format!("{name}：{error}。可由 {} 替代", replacement.name),
                                    || {
                                        format!(
                                            "{name}: {error}. {} does its job",
                                            replacement.name
                                        )
                                    },
                                ));
                                if !extensions::is_installed(replacement.id)
                                    && !replacement.is_among(&all)
                                {
                                    match extensions::stage_from_store(replacement.id) {
                                        Ok(staged) => items.push(staged),
                                        Err(error) => log::warn!(
                                            "could not get {}: {error}",
                                            replacement.name
                                        ),
                                    }
                                }
                            }
                        }
                    }
                    (items, skipped)
                })
                .await;
            this.update(cx, |this, cx| {
                this.offer = Some(if items.is_empty() {
                    let reason = skipped.first().cloned();
                    Offer::Failed(reason.unwrap_or_else(|| {
                        crate::i18n::t("没有可添加的内容", "nothing to add").into()
                    }))
                } else {
                    Offer::Ready { items, skipped }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn dismiss_offer(&mut self, cx: &mut Context<Self>) {
        self.store_request = None;
        match self.offer.take() {
            Some(Offer::Ready { items, .. }) => items.iter().for_each(extensions::discard),
            Some(Offer::Update { item, .. }) => extensions::discard(&item),
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn accept_offer(&mut self, cx: &mut Context<Self>) {
        match self.offer.take() {
            Some(Offer::Ready { items, .. }) => self.install(items, true, cx).detach(),
            Some(Offer::Update { item, .. }) => self.apply_update(item, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Puts accepted extensions in place and into the running browser. The
    /// task ends once they all have, with how many did and why the others
    /// did not.
    pub(super) fn install(
        &mut self,
        items: Vec<Staged>,
        offer_failures: bool,
        cx: &mut Context<Self>,
    ) -> Task<(usize, Vec<String>)> {
        // Whatever these replace goes away quietly: loading over an extension
        // reloads it, where uninstalling first could cost it its data.
        self.disabled
            .retain(|disabled| !items.iter().any(|item| item.target == disabled.info.dir));
        self.installing.extend(
            items
                .iter()
                .map(|item| extensions::folder_key(&item.target)),
        );
        let (main, key) = (self.is_main(), self.key.clone());
        cx.spawn(async move |this, cx| {
            let (mut added, mut failed) = (0, Vec::new());
            // One at a time: an extension starts running as it loads, and
            // needs its host page right away, however long the others take.
            for item in items {
                let key = key.clone();
                let folder = extensions::folder_key(&item.target);
                let name = item.info.name.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let info = extensions::install_for(&item, &key)?;
                        // Chromium loads live into the main profile only.
                        let id = match main {
                            true => Some(gpui_cef::extensions::load(&info.dir)?),
                            false => None,
                        };
                        Ok::<_, String>((id, info))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if let Some(index) = this.installing.iter().position(|key| *key == folder) {
                        this.installing.remove(index);
                    }
                    // Done with, unless it failed: the store's button says so.
                    if result.is_ok() && this.store_request.as_deref() == Some(folder.as_str()) {
                        this.store_request = None;
                    }
                    let result = result.map(|(id, info)| {
                        // Another profile has it running since launch, so
                        // Chromium has it in this one too, turned off.
                        let id = id.or_else(|| launched_id(&info.dir, cx));
                        (id, this.as_here(info))
                    });
                    match &result {
                        Ok(_) => added += 1,
                        Err(error) => failed.push(crate::i18n::tf(
                            || format!("无法添加 {name}：{}。", error.trim_end_matches('.')),
                            || {
                                format!(
                                    "{name} couldn't be added: {}.",
                                    error.trim_end_matches('.')
                                )
                            },
                        )),
                    }
                    match result {
                        Ok((None, info)) => {
                            this.ask_restart(info.name.clone(), cx);
                            this.disabled.push(Disabled { id: None, info });
                        }
                        Ok((Some(id), info)) => {
                            // Said by whoever asked, as failures are.
                            if offer_failures {
                                this.toast(
                                    crate::i18n::tf(
                                        || format!("已添加 {}", info.name),
                                        || format!("Added {}", info.name),
                                    ),
                                    cx,
                                );
                            }
                            // Beside the address straight away, while
                            // there is room there: else among the bubbles.
                            let key = extensions::folder_key(&info.dir);
                            if !this.pinned.contains(&key) && this.has_room_for_a_pin() {
                                this.toggle_pin(&key, cx);
                            }
                            this.forget_pages_of(&id, cx);
                            // One turned off earlier stays off in Chromium,
                            // however it is loaded again.
                            this.set_enabled_in_chromium(&id, true, cx);
                            this.add(id, info, cx);
                        }
                        Err(error) => {
                            log::error!("could not add an extension: {error}");
                            if this.store_request.as_deref() == Some(folder.as_str()) {
                                this.toast(
                                    crate::i18n::tf(
                                        || format!("无法添加：{error}"),
                                        || format!("Could not add that: {error}"),
                                    ),
                                    cx,
                                );
                            }
                            // Said by whoever asked, when they hear back.
                            if offer_failures {
                                this.offer = Some(Offer::Failed(error));
                            }
                        }
                    }
                    this.send_manage_state(cx);
                    cx.notify();
                })
                .ok();
            }
            (added, failed)
        })
    }

    /// Uninstalls an extension, on or off.
    pub(super) fn remove(&mut self, key: &str, cx: &mut Context<Self>) {
        let is_it = |dir: &Path| extensions::folder_key(dir) == key;
        let enabled = self.extensions.iter().position(|e| is_it(&e.info.dir));
        let disabled = self.disabled.iter().position(|d| is_it(&d.info.dir));
        let (id, info) = match (enabled, disabled) {
            (Some(index), _) => {
                let extension = self.extensions.remove(index);
                (Some(extension.id), extension.info)
            }
            (None, Some(index)) => {
                let disabled = self.disabled.remove(index);
                (disabled.id, disabled.info)
            }
            (None, None) => return,
        };
        if let Some(id) = &id {
            self.forget_pages_of(id, cx);
        }
        let waiting =
            matches!(&self.offer, Some(Offer::Update { item, .. }) if item.target == info.dir);
        if waiting {
            self.dismiss_offer(cx);
        }
        self.needs_restart.retain(|name| *name != info.name);
        self.refresh_shortcuts(cx);
        self.toast(
            crate::i18n::tf(
                || format!("已移除 {}", info.name),
                || format!("Removed {}", info.name),
            ),
            cx,
        );
        // Other spaces keep theirs: here it only stops.
        if extensions::set_state_in(&info.dir, &self.key, None) > 0 {
            if let Some(id) = &id {
                self.set_enabled_in_chromium(id, false, cx);
            }
            self.send_manage_state(cx);
            cx.notify();
            return;
        }
        if let Some(id) = id.as_ref().filter(|_| !self.is_main()) {
            // Unloading reaches the main profile only.
            self.set_enabled_in_chromium(id, false, cx);
        }
        self.pinned.retain(|pin| pin != key);
        extensions::set_pinned(&self.pinned);
        cx.background_executor()
            .spawn(async move {
                if let Some(id) = id {
                    if let Err(error) = gpui_cef::extensions::unload(&id) {
                        log::warn!("could not unload an extension: {error}");
                    }
                }
                extensions::uninstall(&info.dir);
            })
            .detach();
        self.send_manage_state(cx);
        cx.notify();
    }

    /// Notes an extension that starts once Orbit restarts, and offers to.
    pub(super) fn ask_restart(&mut self, name: String, cx: &mut Context<Self>) {
        if !self.needs_restart.contains(&name) {
            self.needs_restart.push(name);
        }
        cx.notify();
    }

    /// The pins that show beside the address: see [`shown_pins`].
    pub(super) fn shown_pins(&self) -> Vec<&String> {
        let here = |key: &str| {
            let is_it = |extension: &Extension| extensions::folder_key(&extension.info.dir) == key;
            self.extensions.iter().any(is_it)
        };
        shown_pins(&self.pinned, here)
    }

    pub(super) fn is_pinned(&self, info: &Info) -> bool {
        let key = extensions::folder_key(&info.dir);
        self.shown_pins().into_iter().any(|pin| *pin == key)
    }

    /// Whether another extension can be pinned beside the address.
    pub(super) fn has_room_for_a_pin(&self) -> bool {
        self.shown_pins().len() < MAX_PINNED
    }

    pub(super) fn set_pin(&mut self, key: &str, pinned: bool, cx: &mut Context<Self>) {
        if pinned
            && !self
                .extensions
                .iter()
                .any(|e| extensions::folder_key(&e.info.dir) == key)
        {
            self.send_manage_state(cx);
            return;
        }
        let currently_pinned = self.shown_pins().into_iter().any(|pin| pin == key);
        if currently_pinned == pinned {
            self.send_manage_state(cx);
            return;
        }
        self.toggle_pin(key, cx);
    }

    pub(super) fn toggle_pin(&mut self, key: &str, cx: &mut Context<Self>) {
        let shown = self.shown_pins().into_iter().any(|pin| pin == key);
        // One kept from before the limit, past it, is not pinned to see:
        // it goes either way, and back on the end if there is room.
        self.pinned.retain(|pin| pin != key);
        if !shown {
            if self.has_room_for_a_pin() {
                self.pinned.push(key.to_string());
            } else {
                let text = crate::i18n::tf(
                    || format!("最多只能固定 {MAX_PINNED} 个扩展程序，请先取消固定一个。"),
                    || format!("Only {MAX_PINNED} extensions can be pinned. Unpin one first."),
                );
                // After this update: gpui holds the window whose press
                // this is out of reach during it.
                let this = cx.entity();
                cx.defer(move |cx| this.update(cx, |hub, cx| hub.toast(text, cx)));
            }
        }
        extensions::set_pinned(&self.pinned);
        self.send_manage_state(cx);
        cx.notify();
    }

    pub(super) fn toast(&self, text: String, cx: &mut App) {
        if let Some((_, handle)) = self.focused_window(cx) {
            handle
                .update(cx, |this, _, cx| this.show_toast(text, cx))
                .ok();
        }
    }
}
