//! Tab creation, lookup, activation, loading, duplication, closing, pinning,
//! drag-and-drop reordering, and clipboard/context helpers.

use super::closed_tabs::resolve_clear_unpinned_focus;
use super::*;

/// A tab being dragged in the sidebar, and the preview that follows the
/// pointer.
#[derive(Clone)]
pub(super) struct DraggedTab {
    pub(super) id: u64,
    pub(super) title: SharedString,
    pub(super) icon: &'static str,
    pub(super) favicon: Option<Arc<RenderImage>>,
    /// The color of the space it comes from, which it wears.
    pub(super) ground: u32,
    /// Set while the row it is held over offers to split with it: then it
    /// fades, so the row's offer can be read through it.
    pub(super) joining: std::rc::Rc<std::cell::Cell<bool>>,
}

/// The size of the preview that follows the pointer.
pub(super) const DRAGGED_TAB_SIZE: (f32, f32) = (220., 34.);
pub(super) const DRAGGED_TAB_RADIUS: f32 = 10.;

impl Render for DraggedTab {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // A piece of its space, as the sidebar it came out of is.
        div()
            .bg(rgba(self.ground << 8 | 0xff))
            .border_1()
            .border_color(rgba(colors().stroke))
            .shadow(vec![edge_highlight()])
            .when(self.joining.get(), |tab| tab.opacity(0.45))
            .flex()
            .items_center()
            .gap_2()
            .w(px(DRAGGED_TAB_SIZE.0))
            .h(px(DRAGGED_TAB_SIZE.1))
            .px_2()
            .rounded(px(DRAGGED_TAB_RADIUS))
            .text_sm()
            .text_color(rgba(colors().text))
            .child(match &self.favicon {
                Some(favicon) => gpui::img(ImageSource::Render(favicon.clone()))
                    .size(px(16.))
                    .rounded(px(3.))
                    .into_any_element(),
                None => icon(self.icon, rgba(colors().text)).into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.title.clone()),
            )
    }
}

/// Where a dragged tab goes when the pointer is over something in the
/// sidebar. Tabs reorder live while dragging, the way Arc's do.
#[derive(Clone, Copy)]
pub(super) enum DropSlot {
    /// Take this tab's place, and its section.
    Tab(u64),
    /// Take this favorite's place.
    Favorite(u64),
    /// The end of the favorites.
    FavoritesEnd,
    /// The end of this folder, pinning the tab if it was not.
    Folder(u64),
    /// The top of the pinned tabs.
    PinnedStart,
    /// The bottom of the pinned tabs, outside every folder.
    PinnedEnd,
    /// The top of Today.
    TodayStart,
    /// The bottom of Today.
    TodayEnd,
}

impl BrowserWindow {
    /// Adds an unloaded tab in its sidebar position and returns its id.
    pub(super) fn add_tab(
        &mut self,
        url: String,
        title: String,
        icon: &'static str,
        pinned: bool,
    ) -> u64 {
        self.add_tab_in(self.current, url, title, icon, pinned)
    }

    /// The same, in any space: `space` is an index into `spaces`.
    pub(super) fn add_tab_in(
        &mut self,
        space: usize,
        url: String,
        title: String,
        icon: &'static str,
        pinned: bool,
    ) -> u64 {
        let id = self.next_tab_id();
        let space = &mut self.spaces[space];
        let mut tab = Tab::unloaded(id, url, title, pinned);
        tab.icon = icon;
        tab.profile = profiles::for_page(&tab.url, space.profile.as_deref());
        // Pinned tabs go at the end of the pinned group; new unpinned Today
        // tabs append at the bottom (directly above the `+` button).
        space.insert_tab(tab);
        id
    }

    pub(super) fn next_tab_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }

    pub(super) fn space(&self) -> &Space {
        &self.spaces[self.current]
    }

    /// The current space's tabs.
    pub(super) fn tabs(&self) -> &[Tab] {
        &self.spaces[self.current].tabs
    }

    pub(super) fn tabs_mut(&mut self) -> &mut Vec<Tab> {
        &mut self.spaces[self.current].tabs
    }

    pub(super) fn pinned_count(&self) -> usize {
        self.space().pinned_count()
    }

    /// Where a tab is in the current space.
    pub(super) fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs().iter().position(|tab| tab.id == id)
    }

    /// The space a favorite in `profile` goes to when it comes from somewhere
    /// that has no spaces of its own: the first in that profile, or else the
    /// one showing.
    pub(super) fn favorite_home(&self, profile: Option<&str>) -> usize {
        let profile = profile.unwrap_or_default();
        self.spaces
            .iter()
            .position(|space| space.profile.as_deref().unwrap_or_default() == profile)
            .unwrap_or(self.current)
    }

    /// Where a tab is in the current space's favorites.
    pub(super) fn favorite_index(&self, id: u64) -> Option<usize> {
        self.space().favorites.iter().position(|tab| tab.id == id)
    }

    /// Which space has a tab as a favorite, and where in its favorites.
    pub(super) fn find_favorite(&self, id: u64) -> Option<(usize, usize)> {
        self.spaces.iter().enumerate().find_map(|(space, s)| {
            s.favorites
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (space, index))
        })
    }

    /// Every tab there is, each space's favorites first.
    pub(super) fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.spaces
            .iter()
            .flat_map(|space| space.favorites.iter().chain(&space.tabs))
    }

    /// The tabs that can show without changing space.
    pub(super) fn tabs_in_view(&self) -> impl Iterator<Item = &Tab> {
        self.space().favorites.iter().chain(self.tabs())
    }

    pub(super) fn in_view(&self, id: u64) -> bool {
        self.tabs_in_view().any(|tab| tab.id == id)
    }

    /// Which space a tab is in, and where in its tabs. Favorites are not
    /// among them: see `find_favorite`.
    pub(super) fn find_tab(&self, id: u64) -> Option<(usize, usize)> {
        self.spaces.iter().enumerate().find_map(|(space, s)| {
            s.tabs
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (space, index))
        })
    }

    pub(super) fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.spaces
            .iter_mut()
            .flat_map(|space| space.favorites.iter_mut().chain(&mut space.tabs))
            .find(|tab| tab.id == id)
    }

    pub(crate) fn tab_context_snapshot(
        &self,
        id: u64,
        cx: &App,
    ) -> Option<(u64, String, String, Option<Entity<Webview>>)> {
        let (space_idx, tab) = if let Some((s, i)) = self.find_favorite(id) {
            (s, &self.spaces[s].favorites[i])
        } else if let Some((s, i)) = self.find_tab(id) {
            (s, &self.spaces[s].tabs[i])
        } else {
            return None;
        };
        Some((
            self.spaces[space_idx].id,
            tab.title(cx),
            tab.url(cx),
            tab.webview.clone(),
        ))
    }

    pub(super) fn active_tab(&self) -> Option<&Tab> {
        self.active
            .and_then(|id| self.tabs_in_view().find(|tab| tab.id == id))
    }

    pub(super) fn active_webview(&self) -> Option<Entity<Webview>> {
        self.active_tab().and_then(|tab| tab.webview.clone())
    }

    /// How a page of Orbit's is set up, whatever window it ends up in.
    pub(super) fn page_options(url: &str) -> WebviewOptions {
        WebviewOptions {
            // The page is Chromium's own native view, as in Chrome: scrolling,
            // resizing and input are native. ORBIT_OSR=1 renders off-screen and
            // draws the page with gpui instead.
            windowed: crate::dev::var("ORBIT_OSR").is_err(),
            reserved_shortcuts: crate::actions::browser_shortcuts(),
            // Off-screen only. Zero-copy: CEF renders into an IOSurface that
            // gpui draws directly (our vendored gpui handles BGRA surfaces).
            // ORBIT_CPU_FRAMES=1 copies every frame through the CPU instead.
            accelerated: crate::dev::var("ORBIT_CPU_FRAMES").is_err(),
            // The page is the card: same 12px rounding, no border around it,
            // so no sliver of anything shows at its corners.
            corner_radius: PAGE_RADIUS,
            context_menu: Some(page_ui::context_menu),
            answers_requests: true,
            ..WebviewOptions::url(url)
        }
    }

    pub(super) fn space_should_persist(&self, space_id: u64) -> bool {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .is_none_or(Space::should_persist)
    }

    pub(super) fn tab_controlled_space_id(&self, tab_id: u64) -> Option<u64> {
        let (space_idx, _) = self
            .find_tab(tab_id)
            .or_else(|| self.find_favorite(tab_id))?;
        let space = self.spaces.get(space_idx)?;
        space.is_agent_controlled().then_some(space.id)
    }

    pub(super) fn is_osr_agent_tab(&self, tab_id: u64) -> bool {
        let Some((space_idx, tab_idx)) = self.find_tab(tab_id) else {
            return false;
        };
        let Some(space) = self.spaces.get(space_idx) else {
            return false;
        };
        space.is_agent_controlled()
            && space
                .tabs
                .get(tab_idx)
                .is_some_and(|tab| tab.origin == TabOrigin::Agent)
    }

    /// Logical bounds for a background OSR agent tab before it has been painted
    /// in GPUI, matching the real page area so `outerH > innerH` holds for
    /// stealth checks and screenshots match the real viewport.
    pub(super) fn agent_osr_bounds(&self, window: &Window) -> Bounds<Pixels> {
        let area = self.page_area();
        if f32::from(area.size.width) > 1. && f32::from(area.size.height) > 1. {
            return area;
        }
        let vp = window.viewport_size();
        let sidebar = if self.sidebar.show_sidebar && !self.is_top_tabs() {
            self.sidebar.visible_sidebar_width.max(SIDEBAR_MIN_WIDTH)
        } else {
            0.
        };
        let top = TITLEBAR_HEIGHT + top_tabs::top_tabs_extra_y(self.is_top_tabs());
        let width = (f32::from(vp.width) - sidebar).max(320.);
        let height = (f32::from(vp.height) - top - 56.).max(240.);
        Bounds {
            origin: point(px(sidebar), px(top)),
            size: size(px(width), px(height)),
        }
    }

    /// Logical bounds for a windowed tab before it has been painted in GPUI,
    /// matching the main island page area so the initial viewport leaves room
    /// for sidebar and toolbar chrome instead of starting at full window size.
    pub(super) fn initial_page_bounds(&self, window: &Window) -> Bounds<Pixels> {
        let area = self.page_area();
        if f32::from(area.size.width) > 1. && f32::from(area.size.height) > 1. {
            return area;
        }
        let sidebar_width = if self.sidebar.show_sidebar && !self.is_top_tabs() {
            self.sidebar.visible_sidebar_width.max(SIDEBAR_MIN_WIDTH)
        } else {
            0.
        };
        initial_page_bounds_for(window.viewport_size(), sidebar_width, self.is_top_tabs())
    }

    pub(super) fn build_webview(
        &self,
        tab_id: u64,
        url: &str,
        profile: Option<&str>,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Webview> {
        let agent_tab = self.is_agent() || self.is_osr_agent_tab(tab_id);
        let options = WebviewOptions {
            // An agent's OSR page stays unhidden in CEF so it keeps painting
            // IOSurface frames and running timers in the background without
            // creating a native NSView over the user's active space.
            hidden: if agent_tab { false } else { hidden },
            // An agent's page is drawn by gpui, not in a view of Chromium's
            // own: it goes on drawing while the window or space is behind
            // others, at a size that stays put, so what the agent reads does
            // not depend on what is in front.
            windowed: Self::page_options(url).windowed && !agent_tab,
            engine: if agent_tab {
                gpui_cef::Engine::Chromium
            } else {
                self.engine_at(url)
            },
            ephemeral: self.is_private(),
            ephemeral_store: self.links.private.clone(),
            profile: profile.and_then(profiles::folder),
            context_menu: Some(if self.is_private() {
                page_ui::private_context_menu
            } else {
                page_ui::context_menu
            }),
            initial_bounds: Some(if agent_tab {
                self.agent_osr_bounds(window)
            } else {
                self.initial_page_bounds(window)
            }),
            eager_agent_bridge: agent_tab,
            ..Self::page_options(url)
        };
        let webview = cx.new(|cx| Webview::new(window, cx, options));
        let space_id = self
            .spaces
            .iter()
            .find(|space| {
                space
                    .tabs
                    .iter()
                    .chain(space.favorites.iter())
                    .any(|tab| tab.id == tab_id)
            })
            .map(|space| space.id)
            .unwrap_or_else(|| self.space().id);
        webview
            .read(cx)
            .set_adblock_enabled(self.effective_space_adblock(space_id));
        // Before the page has gone anywhere: CEF asks only once the pump runs.
        if let Some(filter) = self.agent_nav_filter_for_tab(tab_id) {
            webview.read(cx).set_navigation_filter(Some(filter));
        }
        Self::watch_webview(tab_id, &webview, window, cx);
        webview
    }

    /// Hooks a tab up to its page, new or adopted.
    pub(super) fn watch_webview(
        tab_id: u64,
        webview: &Entity<Webview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Repaint the chrome when the title, URL, load state, or icon changes,
        // and remember the icon on the tab.
        cx.observe(webview, move |this, webview, cx| {
            let (page_favicon, page_version) = {
                let view = webview.read(cx);
                (view.favicon(), view.favicon_version())
            };
            if let Some(tab) = this.tab_mut(tab_id) {
                let (changed, old) = sync_tab_favicon(
                    &mut tab.favicon,
                    &mut tab.favicon_version,
                    page_favicon,
                    page_version,
                );
                if let Some(old) = old {
                    drop_image_deferred(old, cx);
                }
                // A pinned site's icon is kept for the next launch.
                if changed && tab.pinned {
                    this.save_spaces(cx);
                }
            }
            cx.notify()
        })
        .detach();
        // A streaming site's page is WebKit's, and any other Chromium's: the
        // tab changes engine as it goes from one to the other.
        cx.observe_in(webview, window, move |this, webview, window, cx| {
            this.follow_engine(tab_id, &webview, window, cx)
        })
        .detach();
        Self::watch_calls(tab_id, webview, cx);
        Self::watch_page(tab_id, webview, window, cx);
        Self::watch_sharing(tab_id, webview, window, cx);
        Self::watch_split_focus(tab_id, webview, window, cx);
    }

    /// Marks a tab as hidden in the background, starting its monotonic
    /// inactive clock if not already running.
    pub(super) fn mark_tab_hidden(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.inactive_since.get_or_insert_with(Instant::now);
        }
    }

    /// Marks a tab as actively shown, clearing its inactive clock and any
    /// pending idle/pressure probe.
    pub(super) fn mark_tab_active(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.last_used = crate::session::unix_now();
            tab.inactive_since = None;
        }
        self.idle.clear_pending_probe(id);
    }

    /// Marks a background tab as explicitly woken, resetting its idle clocks so
    /// it stays loaded for a full interval.
    pub(super) fn mark_tab_woken(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.last_used = crate::session::unix_now();
            tab.inactive_since = Some(Instant::now());
        }
        self.idle.clear_pending_probe(id);
    }

    /// Shows a tab, loading it first if it has never been opened. A tab in
    /// another space switches to that space.
    pub(super) fn activate(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_context_menus();
        if self.favorite_index(id).is_none() {
            let found = self.find_tab(id).or_else(|| self.find_favorite(id));
            let Some((space, _)) = found else {
                return;
            };
            if space != self.current {
                self.enter_space(space, Some(id), window, cx);
                return;
            }
        }
        if !self.profile_ready_for(id, window, cx) {
            return;
        }
        self.scroll_active_top_tab.set(true);
        // Whatever was asked for last is what shows.
        self.waiting_for_profile = None;
        let prev_shown = if self.active != Some(id) && !self.tabs_together(self.active, id) {
            self.visible_pane_ids()
        } else {
            Vec::new()
        };
        if self.active != Some(id) {
            self.close_find(window, cx);
            self.close_space_editor(window, cx);
            // Later: the hubs reach back into this window.
            cx.defer(extensions::close_popups);
            if !self.tabs_together(self.active, id) {
                self.float_videos_showing(cx);
                if let Some(previous) = self.active_webview() {
                    let keep_osr_visible = self.spaces[self.current].is_agent_controlled()
                        && !previous.read(cx).is_windowed();
                    if !keep_osr_visible {
                        previous.read(cx).set_hidden(true);
                    }
                }
            }
        }

        let is_unloaded_ntp = self.tab_mut(id).is_some_and(|tab| {
            tab.webview.is_none() && tab.resume_url.is_none() && is_new_tab_url(&tab.url)
        });
        let focus_target = if is_unloaded_ntp {
            if let Some(tab) = self.tab_mut(id) {
                tab.last_used = crate::session::unix_now();
            }
            self.ensure_ntp_search_input_for(ntp::NtpDraftKey::Tab(id), cx);
            self.ntp
                .ensure_draft(ntp::NtpDraftKey::Tab(id), cx)
                .search_focus
                .clone()
        } else {
            let Some(webview) = self.load_tab(id, self.spaces_overview, window, cx) else {
                return;
            };
            // A dead page stays hidden behind the recovery card.
            let crashed = self.tab_mut(id).is_some_and(|tab| {
                tab.last_used = crate::session::unix_now();
                tab.crashed.is_some()
            });
            webview
                .read(cx)
                .set_hidden(webview_should_be_hidden(crashed, self.spaces_overview));
            webview.focus_handle(cx)
        };
        // What the person shows is not the agent's target: only the agent's
        // own calls move `control.active_tab`.
        self.active = Some(id);
        for prev_id in prev_shown {
            if !self.shows_tab(prev_id) {
                self.mark_tab_hidden(prev_id);
            }
        }
        for shown_id in self.visible_pane_ids() {
            self.mark_tab_active(shown_id);
        }
        // A tab has been chosen in this run: the one that came back asleep
        // is no longer what to show next time.
        self.session.a_tab_was_shown();
        self.land_videos_showing(cx);
        self.page_ui.audio.tab_shown(id);
        self.recent.retain(|recent| *recent != id);
        self.recent.insert(0, id);
        if self.command_bar.is_none() && !self.spaces_overview {
            window.focus(&focus_target, cx);
        }
        self.sync_current_takeover_overlay(window, cx);
        cx.notify();
    }

    /// A tab's page, loaded if it has never been opened.
    pub(super) fn load_tab(
        &mut self,
        id: u64,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Webview>> {
        let tab = self.tab_mut(id)?;
        if let Some(webview) = &tab.webview {
            return Some(webview.clone());
        }
        // A tab put to sleep picks up where it was.
        let url = tab.resume_url.take().unwrap_or_else(|| tab.url.clone());
        if is_new_tab_url(&url) {
            return None;
        }
        let profile = tab.profile.clone();
        let webview = self.build_webview(id, &url, profile.as_deref(), hidden, window, cx);
        if let Some(tab) = self.tab_mut(id) {
            tab.webview = Some(webview.clone());
            tab.favicon_version = 0;
        }
        Some(webview)
    }

    pub(super) fn open_tab(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.add_tab(url, String::new(), "world", false);
        self.activate(id, window, cx);
    }

    /// Opens a fresh New Tab Page tab, dismissing open overlays and focusing
    /// the NTP search box.
    pub(super) fn open_new_tab_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_bar(cx);
        self.close_spaces_overview(window, cx);
        let id = self.add_tab(NEW_TAB_URL.to_string(), String::new(), "world", false);
        self.activate(id, window, cx);
    }

    /// Navigates the active tab in place when it is an unloaded NTP tab,
    /// returning `true` if handled.
    pub(super) fn navigate_active_new_tab(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active_id) = self.active else {
            return false;
        };
        let is_favorite = self.favorite_index(active_id).is_some();
        let handled = self
            .tab_mut(active_id)
            .is_some_and(|tab| apply_new_tab_navigation(tab, url, is_favorite));
        if !handled {
            return false;
        }
        self.ntp.remove_tab(active_id);
        self.activate(active_id, window, cx);
        true
    }

    /// Opens what a tab shows in a new Today tab right after it, or at the
    /// bottom of Today for a pinned tab or favorite, and switches to it. Its
    /// back and forward history stays behind.
    pub(super) fn duplicate_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.all_tabs().find(|tab| tab.id == id) else {
            return;
        };
        let (url, title, icon) = (tab.url(cx), tab.title(cx), tab.icon);
        let (favicon, profile) = (tab.favicon.clone(), tab.profile.clone());
        let space = self.find_tab(id).map_or(self.current, |(space, _)| space);
        let new_id = self.next_tab_id();
        let mut copy = Tab::unloaded(new_id, url, title, false);
        copy.icon = icon;
        copy.favicon = favicon;
        copy.profile = profile;
        let tabs = &mut self.spaces[space].tabs;
        let at = tabs
            .iter()
            .position(|tab| tab.id == id && !tab.pinned)
            .map_or(tabs.len(), |index| index + 1);
        tabs.insert(at, copy);
        self.activate(new_id, window, cx);
    }

    /// Cmd-W. An unpinned tab goes away (Cmd-Shift-T brings it back); a pinned
    /// tab or favorite stays in the sidebar but unloads and returns to its
    /// pinned URL.
    pub(super) fn close_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_page_to_close(id, window, cx) {
            return;
        }
        self.close_tab_without_asking(id, window, cx);
    }

    /// `close_tab` once the page has had its say, or for an agent's close,
    /// which cannot wait on one: the same unload-or-remove, Cmd-Shift-T and
    /// Cmd-Z as Cmd-W.
    pub(super) fn close_tab_without_asking(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_context_menus();
        crate::agent::pinned_context::unpin(id, cx);
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        if !tab.pinned {
            self.remove_tab(id, window, cx);
            return;
        }
        if let Some(webview) = tab.webview.take() {
            webview.read(cx).set_hidden(true);
        }
        tab.resume_url = None;
        tab.crashed = None;
        self.ntp.remove_tab(id);
        self.page_ui.requests.clear_closing(id);
        // Its other half would load it right back.
        if self.links.splits.has_tab(id) {
            self.remove_from_split(id, Some(window), cx);
        } else {
            self.links.splits.leave(id);
        }
        self.leave_tab(id, window, cx);
    }

    /// Removes a tab after asking its page's `beforeunload` handler first.
    pub(super) fn remove_tab_asking(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ask_page_to_close_with(id, page_requests::CloseKind::Remove, window, cx) {
            return;
        }
        self.remove_tab(id, window, cx);
    }

    /// Takes a tab out of the sidebar for good, pinned or not. Cmd-Shift-T
    /// brings it back, as a Today tab.
    pub(super) fn remove_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_context_menus();
        self.page_ui.requests.clear_closing(id);
        self.ntp.remove_tab(id);
        crate::agent::pinned_context::unpin(id, cx);
        if self.links.splits.has_tab(id) {
            self.remove_from_split(id, Some(window), cx);
        }
        let (tab, space, favorite, index) = if let Some((space, index)) = self.find_favorite(id) {
            (
                self.spaces[space].favorites.remove(index),
                space,
                true,
                index,
            )
        } else if let Some((space, index)) = self.find_tab(id) {
            (self.spaces[space].tabs.remove(index), space, false, index)
        } else {
            return;
        };
        if let Some(webview) = tab.webview.as_ref() {
            webview.read(cx).set_hidden(true);
        }
        let url = tab.url(cx);
        let close_id = self.push_closed(url, tab.label(cx));
        self.leave_tab(id, window, cx);
        let pinned = tab.pinned;
        let closed = ClosedTab {
            close_id,
            tab: tab.without_its_page(cx),
            space: self.spaces[space].id,
            favorite,
            index,
        };
        self.remember_closed(UndoBatchKind::CloseTab, vec![closed], cx);
        if pinned {
            self.save_spaces(cx);
            self.show_toast(
                t("已移除。按 ⌘Z 可撤销。", "Removed. ⌘Z brings it back."),
                cx,
            );
        }
        self.sync_current_takeover_overlay(window, cx);
    }

    /// Cleans up per-tab runtime state (pinned agent context, splits, MRU,
    /// floating PiP, tab lock, DevTools session, and hidden webview) when a
    /// tab's page is discarded outside the interactive `close_tab` flow.
    pub(super) fn teardown_tab_page(&mut self, tab: &Tab, cx: &mut Context<Self>) {
        let id = tab.id;
        self.ntp.remove_tab(id);
        crate::agent::pinned_context::unpin(id, cx);
        self.links.splits.leave(id);
        self.recent.retain(|recent| *recent != id);
        self.floated.remove(&id);
        crate::agent::tools::evict_tab_lock(id);
        if let Some(webview) = tab.webview.as_ref() {
            if let Some(target) = webview.read(cx).target_id() {
                crate::agent::page::Page::evict(&target);
            }
            webview.read(cx).set_hidden(true);
        }
    }

    /// Moves on from a tab that was just unloaded or removed.
    pub(super) fn leave_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.recent.retain(|recent| *recent != id);
        // Its page, and any video floating from it, went with it.
        self.floated.remove(&id);
        if self.active == Some(id) {
            self.active = None;
            self.close_find(window, cx);
            self.activate_most_recent(window, cx);
        }
        cx.notify();
    }

    pub(super) fn most_recent_tab_in_view(&self) -> Option<u64> {
        self.recent.iter().copied().find(|id| {
            self.tabs_in_view()
                .any(|tab| tab.id == *id && (tab.webview.is_some() || !tab.pinned))
        })
    }

    /// After the active tab goes away, fall back to the last tab used in this
    /// space that is still loaded, or is a Today tab that only slept or was
    /// restored. With none left the window shows its empty state.
    pub(super) fn activate_most_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.most_recent_tab_in_view() {
            Some(id) => self.activate(id, window, cx),
            None => window.focus(&self.root_focus, cx),
        }
    }

    pub(super) fn activate_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.sidebar_order().get(index).copied() {
            self.activate(id, window, cx);
        }
    }

    /// Cmd-Opt-Down and Cmd-Opt-Up: the next or previous tab in sidebar order.
    pub(super) fn cycle_tabs(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.sidebar_order();
        if order.is_empty() {
            return;
        }
        let len = order.len() as isize;
        // With no tab active, start just outside the list so the first step
        // lands on the first tab going down, or the last going up.
        let shown = self.active.and_then(|id| {
            let partner = self.links.splits.partner(id);
            order
                .iter()
                .position(|tab| *tab == id || Some(*tab) == partner)
        });
        let current = match shown {
            Some(index) => index as isize,
            None if step > 0 => -1,
            None => 0,
        };
        let next = (current + step).rem_euclid(len) as usize;
        self.activate_index(next, window, cx);
    }

    /// Puts a tab of the current space, or one of its favorites, at `to` in
    /// its favorites.
    pub(super) fn move_to_favorites(&mut self, id: u64, to: usize, cx: &mut Context<Self>) {
        let tab = if let Some(from) = self.favorite_index(id) {
            self.spaces[self.current].favorites.remove(from)
        } else if let Some(from) = self.index_of(id) {
            let mut tab = self.tabs_mut().remove(from);
            if !tab.pinned {
                // Closing a favorite takes it back to where it was added.
                tab.url = tab.url(cx);
                tab.title = tab.title(cx);
            }
            tab.pinned = true;
            tab.folder = None;
            tab
        } else {
            return;
        };
        let favorites = &mut self.spaces[self.current].favorites;
        favorites.insert(to.min(favorites.len()), tab);
        cx.notify();
    }

    /// Turns a favorite into a pin of the current space, at the end of its
    /// pins. Says whether `id` was a favorite.
    pub(super) fn unfavorite(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.favorite_index(id) else {
            return false;
        };
        let mut tab = self.spaces[self.current].favorites.remove(index);
        let profile = self.space().profile.clone();
        if self.change_tab_profile(&mut tab, profile, cx) {
            self.show_toast(
                t(
                    "将在当前空间的配置文件中重新加载。",
                    "It reloads in this Space's profile.",
                ),
                cx,
            );
        }
        let boundary = self.pinned_count();
        self.tabs_mut().insert(boundary, tab);
        cx.notify();
        true
    }

    /// Moves a tab to `slot`, pinning, unpinning or favoriting it to match
    /// where it lands. Pinned tabs always stay ahead of Today's.
    pub(super) fn move_tab(&mut self, id: u64, slot: DropSlot, cx: &mut Context<Self>) {
        match slot {
            DropSlot::Favorite(target) if target == id => return,
            DropSlot::Favorite(target) => {
                if let Some(to) = self.favorite_index(target) {
                    self.move_to_favorites(id, to, cx);
                }
                return;
            }
            DropSlot::FavoritesEnd => {
                self.move_to_favorites(id, usize::MAX, cx);
                return;
            }
            DropSlot::Folder(folder) => {
                self.move_tab_into_folder(id, folder, cx);
                return;
            }
            _ => {}
        }
        self.unfavorite(id, cx);
        let Some(from) = self.index_of(id) else {
            return;
        };
        let was_pinned = self.tabs()[from].pinned;
        // Pinned tabs other than the one moving.
        let other_pinned = self.pinned_count().saturating_sub(was_pinned as usize);
        // Where the tab ends up, as an index into the list once it is moved.
        let (to, pinned) = match slot {
            DropSlot::Favorite(_) | DropSlot::FavoritesEnd | DropSlot::Folder(_) => return,
            DropSlot::Tab(target) if target == id => return,
            DropSlot::Tab(target) => match self.index_of(target) {
                // Taking the target's index lands before it when moving up and
                // after it when moving down: either way, in its place.
                Some(to) => (to, self.tabs()[to].pinned),
                None => return,
            },
            DropSlot::PinnedStart => (0, true),
            DropSlot::PinnedEnd => (other_pinned, true),
            DropSlot::TodayStart => (other_pinned, false),
            DropSlot::TodayEnd => (self.tabs().len() - 1, false),
        };
        let to = if pinned {
            to.min(other_pinned)
        } else {
            to.max(other_pinned)
        };
        // On another tab it joins that tab's folder; anywhere else, none.
        let folder = match slot {
            DropSlot::Tab(target) => self.folder_of(target),
            _ => None,
        };
        if to == from && pinned == was_pinned && folder == self.tabs()[from].folder {
            return;
        }
        let mut tab = self.tabs_mut().remove(from);
        if pinned && !was_pinned {
            // Closing a pinned tab takes it back to where it was pinned.
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        }
        log::debug!(target: "tabs", "move tab {id} from {from} to {to}, pinned {was_pinned} -> {pinned}");
        tab.pinned = pinned;
        tab.folder = folder;
        let tabs = self.tabs_mut();
        tabs.insert(to.min(tabs.len()), tab);
        self.settle_pins();
        cx.notify();
    }

    /// While a tab is dragged over `slot`, move it there.
    pub(super) fn drag_tab_over(&mut self, dragged: u64, slot: DropSlot, cx: &mut Context<Self>) {
        if self.dragging_tab != Some(dragged) {
            self.dragging_tab = Some(dragged);
            cx.notify();
        }
        self.move_tab(dragged, slot, cx);
    }

    pub(super) fn end_tab_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging_tab.take().is_some() {
            // The drag may have pinned, unpinned, favorited, or reordered.
            self.save_spaces(cx);
            cx.notify();
        }
    }

    /// Keeps the spaces and their pinned tabs for the next launch, and tells
    /// the other windows. The other windows hear now; the file is written a
    /// moment later off the main thread, once for a burst of changes (see
    /// `prefs::queue_spaces`), and on the way out (`finish_session`).
    pub(super) fn save_spaces(&self, cx: &mut Context<Self>) {
        if self.is_private() || self.is_agent() {
            return;
        }
        let spaces = self.saved_spaces(cx);
        let saved_current = self
            .spaces
            .iter()
            .take(self.current)
            .filter(|space| space.should_persist())
            .count()
            .min(spaces.len().saturating_sub(1));
        if crate::prefs::queue_spaces(spaces.clone(), saved_current) {
            let executor = cx.background_executor().clone();
            cx.background_executor()
                .spawn(async move {
                    executor.timer(session::SAVE_DELAY).await;
                    crate::prefs::flush_spaces();
                })
                .detach();
        }
        Self::publish_spaces(spaces, cx);
    }

    /// Saves the spaces now, for an import to know whether it can stay.
    pub(super) fn write_spaces(&self, cx: &mut Context<Self>) -> Result<(), String> {
        let spaces = self.saved_spaces(cx);
        let saved_current = self
            .spaces
            .iter()
            .take(self.current)
            .filter(|space| space.should_persist())
            .count()
            .min(spaces.len().saturating_sub(1));
        crate::prefs::set_spaces(&spaces, saved_current)?;
        Self::publish_spaces(spaces, cx);
        Ok(())
    }

    pub(super) fn saved_spaces(&self, app: &App) -> Vec<crate::prefs::SavedSpace> {
        let saved_pin = |tab: &Tab| crate::prefs::SavedPin {
            // A pinned tab's own URL is where it was pinned, which is where
            // it goes back to; not wherever it has browsed since.
            url: tab.url.clone(),
            title: tab.title(app),
            name: tab.name.clone(),
            favicon: tab.favicon.clone(),
            folder: tab.folder,
            profile: tab.profile.clone(),
        };
        self.spaces
            .iter()
            .filter(|space| space.should_persist())
            .map(|space| crate::prefs::SavedSpace {
                id: space.id,
                name: space.name.clone(),
                icon: space.icon.clone(),
                theme: space.theme.clone(),
                pins: space
                    .tabs
                    .iter()
                    .filter(|tab| tab.pinned)
                    .map(saved_pin)
                    .collect(),
                favorites: space.favorites.iter().map(saved_pin).collect(),
                folders: space.saved_folders(),
                pins_collapsed: space.pins_collapsed,
                keep_warm: space.keep_warm,
                profile: space.profile.clone(),
            })
            .collect()
    }

    /// A thin place to drop a tab on the edge between two rows, `top` from
    /// where it stands in the list. It has no height in the list, and takes
    /// back the gap a child of the list is given.
    pub(super) fn edge_drop_zone(slot: DropSlot, top: f32, cx: &mut Context<Self>) -> Div {
        let zone = div().absolute().top(px(top)).left_0().w_full().h(px(10.));
        div()
            .relative()
            .flex_shrink_0()
            .h(px(0.))
            .mb(px(-2.))
            .child(Self::tab_drop_zone(zone, slot, cx))
    }

    /// Makes an element in the sidebar a place tabs can be dragged to.
    pub(super) fn tab_drop_zone<E: InteractiveElement>(
        element: E,
        slot: DropSlot,
        cx: &mut Context<Self>,
    ) -> E {
        element
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                    let (at, row) = (event.event.position, event.bounds);
                    if !row.contains(&at) {
                        if let DropSlot::Tab(target) = slot {
                            this.drag_tab_off_row(target, cx);
                        }
                        return;
                    }
                    let dragged = event.drag(cx).id;
                    // A tab takes another's place once it is most of the
                    // way across its row. Resting on the middle of it, it
                    // is there to split with it.
                    if let DropSlot::Tab(target) = slot {
                        let down = (at.y - row.top()) / row.size.height;
                        let across = (at.x - row.left()) / row.size.width;
                        if !this.drag_tab_onto_row(dragged, target, down, across, cx) {
                            return;
                        }
                    }
                    this.drag_tab_over(dragged, slot, cx);
                }),
            )
            .on_drop(cx.listener(|this, _: &DraggedTab, window, cx| {
                this.drop_tab_on_row(window, cx);
                this.end_tab_drag(cx);
            }))
            .on_drop(
                cx.listener(move |this, dragged: &folders::DraggedFolder, _, cx| {
                    this.drop_folder(dragged.id(), slot, cx)
                }),
            )
    }

    /// Pins or unpins a tab of the current space. A favorite becomes a pin.
    pub(super) fn toggle_pin(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.unfavorite(id, cx) {
            self.save_spaces(cx);
            self.show_toast(t("已移至固定标签页", "Moved to Pinned"), cx);
            return;
        }
        let Some(index) = self.index_of(id) else {
            return;
        };
        let mut tab = self.tabs_mut().remove(index);
        tab.pinned = !tab.pinned;
        tab.folder = None;
        if tab.pinned {
            // Closing a pinned tab takes it back to where it was pinned.
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        }
        let pinned = tab.pinned;
        let boundary = self.pinned_count();
        self.tabs_mut().insert(boundary, tab);
        self.save_spaces(cx);
        self.show_toast(
            if pinned {
                t("已固定", "Pinned")
            } else {
                t("已取消固定", "Unpinned")
            },
            cx,
        );
    }

    pub(super) fn add_to_favorites(&mut self, id: u64, cx: &mut Context<Self>) {
        self.move_to_favorites(id, usize::MAX, cx);
        self.save_spaces(cx);
        self.show_toast(t("已添加到收藏夹", "Added to Favorites"), cx);
    }

    /// Returns the IDs of unpinned tabs in the current space that are not
    /// currently shown and match the active sidebar filter (individually, not
    /// via a split partner).
    pub(super) fn clearable_today_tab_ids(&self, cx: &App) -> HashSet<u64> {
        let query = self.sidebar.sidebar_filter.trim().to_lowercase();
        self.space()
            .tabs
            .iter()
            .filter(|tab| !tab.pinned && !self.shows_tab(tab.id))
            .filter(|tab| tab_matches_query(&tab.label(cx), &tab.url(cx), &query))
            .map(|tab| tab.id)
            .collect()
    }

    /// Closes the unpinned tabs of this space that are not currently shown and
    /// match the active sidebar filter.
    pub(super) fn clear_unpinned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.clearable_today_tab_ids(cx);
        if !ids.is_empty() {
            self.check_clear_unpinned(
                self.space().id,
                ids,
                self.active,
                LeaveChecks::default(),
                window,
                cx,
            );
        }
    }

    // Keep the original candidates and focus, but recheck their current pages.
    // A tab loaded or edited while a prompt was up may now have a draft.
    fn check_clear_unpinned(
        &mut self,
        space: u64,
        ids: HashSet<u64>,
        origin_active: Option<u64>,
        mut checks: LeaveChecks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.spaces.iter().find(|s| s.id == space) else {
            return;
        };
        let pages = checks.pending(
            source
                .tabs
                .iter()
                .filter(|tab| !tab.pinned && ids.contains(&tab.id)),
        );
        match self.ask_batch_pages_to_leave(pages, &mut checks, window, cx) {
            leaving::BatchLeave::Immediate => {
                self.clear_unpinned_now(space, &ids, origin_active, window, cx);
            }
            leaving::BatchLeave::Wait(rx) => {
                cx.spawn_in(window, async move |this, cx| {
                    if rx.await == Ok(true) {
                        this.update_in(cx, |this, window, cx| {
                            this.check_clear_unpinned(
                                space,
                                ids,
                                origin_active,
                                checks,
                                window,
                                cx,
                            );
                        })
                        .ok();
                    }
                })
                .detach();
            }
            leaving::BatchLeave::Busy => {}
        }
    }

    pub(super) fn clear_unpinned_now(
        &mut self,
        space: u64,
        candidate_ids: &HashSet<u64>,
        origin_active: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space_idx) = self.spaces.iter().position(|s| s.id == space) else {
            return;
        };
        let mut cleared = 0;
        let mut index = 0;
        let mut removed_active = false;
        let mut undo = Vec::new();
        while index < self.spaces[space_idx].tabs.len() {
            let (pinned, id) = {
                let tab = &self.spaces[space_idx].tabs[index];
                (tab.pinned, tab.id)
            };
            if pinned || !candidate_ids.contains(&id) {
                index += 1;
                continue;
            }
            if self.active == Some(id) {
                removed_active = true;
                self.active = None;
            }
            if self.links.splits.has_tab(id) {
                self.remove_from_split(id, Some(window), cx);
            }
            self.recent.retain(|&r| r != id);
            if self.spaces[space_idx].last_active == Some(id) {
                self.spaces[space_idx].last_active = None;
            }
            let tab = self.spaces[space_idx].tabs.remove(index);
            let url = tab.url(cx);
            let title = tab.label(cx);
            let close_id = self.push_closed(url, title);
            self.teardown_tab_page(&tab, cx);
            if let Some(favicon) = tab.favicon.clone() {
                drop_image_deferred(favicon, cx);
            }
            undo.push(ClosedTab {
                close_id,
                tab: tab.without_its_page(cx),
                space,
                favorite: false,
                // Where it was before any of them went.
                index: index + cleared,
            });
            cleared += 1;
        }
        self.remember_closed(UndoBatchKind::ClearUnpinned, undo, cx);
        if removed_active && self.spaces.get(self.current).map(|s| s.id) == Some(space) {
            let remaining_ids: Vec<u64> = self.spaces[space_idx]
                .favorites
                .iter()
                .chain(&self.spaces[space_idx].tabs)
                .map(|tab| tab.id)
                .collect();
            if let Some(target) = resolve_clear_unpinned_focus(origin_active, &remaining_ids) {
                self.activate(target, window, cx);
            }
        }
        if cleared > 0 {
            self.show_toast(
                tf(
                    || format!("已清除 {cleared} 个标签页。按 ⌘Z 可恢复。"),
                    || {
                        format!(
                            "Cleared {cleared} tab{}. ⌘Z brings {} back.",
                            if cleared == 1 { "" } else { "s" },
                            if cleared == 1 { "it" } else { "them" }
                        )
                    },
                ),
                cx,
            );
        }
        cx.notify();
    }

    /// Copy, paste and friends go to the page. In the browser's own fields
    /// the field takes them itself; what reaches here (undo) does nothing.
    pub(super) fn edit(
        &mut self,
        command: EditCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_a_field(window) {
            return;
        }
        if let Some(webview) = self.active_webview() {
            webview.read(cx).edit(command);
        }
    }

    pub(super) fn copy_url(&mut self, markdown: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        // Only the copy loses its trackers; the page keeps its address.
        let url = crate::url::strip_tracking(&tab.url(cx));
        let text = if markdown {
            // Brackets in a title would end the link text early.
            let title = tab.title(cx).replace('[', "(").replace(']', ")");
            format!("[{title}]({url})")
        } else {
            url
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast(
            if markdown {
                t("已复制为 Markdown", "Copied as Markdown")
            } else {
                t("已复制网址", "Copied URL")
            },
            cx,
        );
    }

    pub(super) fn copy_page_as_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let tab_title = tab.title(cx);
        let tab_url = tab.url(cx);
        let Some(webview) = tab.webview.clone() else {
            self.show_toast(t("请先打开网页", "Open a web page first"), cx);
            return;
        };
        let (target_id, ffi, wv_url) = {
            let wv = webview.read(cx);
            (wv.target_id(), wv.devtools_ffi(), wv.url())
        };
        let Some(target_id) = target_id else {
            self.show_toast(t("页面尚未就绪", "Page is not ready yet"), cx);
            return;
        };
        let effective_url = if wv_url.is_empty() { tab_url } else { wv_url };
        let expr = crate::markdown::build_extract_expression(true);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let page = crate::agent::page::Page::attach_with_ffi(&target_id, ffi)
                        .map_err(|_| ())?;
                    page.eval(&expr, Duration::from_secs(5)).map_err(|_| ())
                })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(payload) => {
                    let md = crate::markdown::extract_payload_to_markdown(
                        &payload,
                        &tab_title,
                        &effective_url,
                        true,
                    );
                    let bytes = md.len();
                    cx.write_to_clipboard(ClipboardItem::new_string(md));
                    let msg = if bytes < 1024 {
                        tf(
                            || format!("已复制 Markdown（{bytes} B）"),
                            || format!("Copied Markdown ({bytes} B)"),
                        )
                    } else {
                        tf(
                            || format!("已复制 Markdown（{:.1} KB）", bytes as f64 / 1024.0),
                            || format!("Copied Markdown ({:.1} KB)", bytes as f64 / 1024.0),
                        )
                    };
                    this.show_toast(msg, cx);
                }
                Err(()) => this.show_toast(
                    t(
                        "无法将页面复制为 Markdown",
                        "Could not copy page as Markdown",
                    ),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn toggle_pin_context_for_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let tab_id = tab.id;
        self.toggle_pin_context_for_tab(tab_id, window, cx);
    }

    pub(super) fn toggle_pin_context_for_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((title, url, space_id)) = self.spaces.iter().find_map(|space| {
            space
                .favorites
                .iter()
                .chain(space.tabs.iter())
                .find(|tab| tab.id == tab_id)
                .map(|tab| (tab.title(cx), tab.url(cx), space.id))
        }) else {
            return;
        };
        let Some(win_handle) = window.window_handle().downcast::<BrowserWindow>() else {
            return;
        };
        let pinned =
            crate::agent::pinned_context::toggle_pin(tab_id, win_handle, space_id, title, url, cx);
        self.show_toast(
            if pinned {
                t("已为 Agent 固定（MCP）", "Pinned for Agents (MCP)")
            } else {
                t("已取消为 Agent 固定（MCP）", "Unpinned from Agents (MCP)")
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn render_pinned_context_indicator(tab: &Tab, cx: &App) -> Option<AnyElement> {
        crate::agent::pinned_context::is_pinned(tab.id, cx).then(|| {
            div()
                .flex_shrink_0()
                .px(px(5.))
                .py(px(1.))
                .rounded_full()
                .bg(rgba(colors().glass_active))
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .child("MCP")
                .into_any_element()
        })
    }

    /// Opens the clipboard's text in this tab: as an address if it is one,
    /// otherwise as a search, the way the command bar does on Enter.
    pub(super) fn paste_and_go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let engine = crate::settings::current().engine();
        let Some(mut url) = crate::url::normalize_url(&text, &engine) else {
            return;
        };
        // Any page can put text on the clipboard, and a javascript: address
        // would run in whatever site this tab shows, so it is searched for.
        if crate::url::is_script_url(&url) {
            url = engine.url(text.trim());
        }
        match (own_page(&url), self.active_webview()) {
            (Some(name), _) => self.open_own_page(name, window, cx),
            (None, Some(webview)) => {
                self.clear_active_crash(cx);
                webview.read(cx).load_url(&url);
                self.focus_page(window, cx);
            }
            (None, None) => self.open_tab(url, window, cx),
        }
        cx.notify();
    }
}

/// Computes the initial inset page bounds inside the main browser island
/// before GPUI's first layout pass paints the webview.
pub(super) fn initial_page_bounds_for(
    viewport: gpui::Size<Pixels>,
    sidebar_width: f32,
    top_tabs: bool,
) -> Bounds<Pixels> {
    let docked = if !top_tabs && sidebar_width > 0. {
        1.
    } else {
        0.
    };
    let page_left = if top_tabs {
        MAIN_ISLAND_INSET
    } else {
        main_island_left(sidebar_width, docked, true)
    };
    let top_inset = if top_tabs {
        top_tabs::top_tabs_extra_y(true)
    } else {
        MAIN_ISLAND_INSET
    };
    let border = 1.;
    let origin_x = page_left + border;
    let origin_y = top_inset + border + TITLEBAR_HEIGHT;
    let right_inset = MAIN_ISLAND_INSET + border;
    let bottom_inset = MAIN_ISLAND_INSET + border;
    let width = (f32::from(viewport.width) - origin_x - right_inset).max(320.);
    let height = (f32::from(viewport.height) - origin_y - bottom_inset).max(240.);
    Bounds {
        origin: point(px(origin_x), px(origin_y)),
        size: size(px(width), px(height)),
    }
}

/// Returns `true` when `query` is empty or matches `label` or `url`
/// case-insensitively.
pub(super) fn tab_matches_query(label: &str, url: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || label.to_lowercase().contains(&query) || url.to_lowercase().contains(&query)
}

/// Pure helper computing which unpinned, non-shown tabs are eligible for
/// "Clear Today's Tabs" under the active sidebar filter.
#[cfg(test)]
fn clearable_tab_ids<'a>(
    tabs: impl IntoIterator<Item = (u64, bool, bool, &'a str, &'a str)>,
    query: &str,
) -> HashSet<u64> {
    tabs.into_iter()
        .filter(|(_, pinned, shown, _, _)| !*pinned && !*shown)
        .filter(|(_, _, _, label, url)| tab_matches_query(label, url, query))
        .map(|(id, _, _, _, _)| id)
        .collect()
}

/// Syncs a tab's cached favicon from its webview only when the webview's
/// `favicon_version` has advanced beyond `tab_version`.
pub(super) fn sync_tab_favicon(
    tab_favicon: &mut Option<Arc<RenderImage>>,
    tab_version: &mut u64,
    page_favicon: Option<Arc<RenderImage>>,
    page_version: u64,
) -> (bool, Option<Arc<RenderImage>>) {
    if page_version <= *tab_version {
        return (false, None);
    }
    *tab_version = page_version;
    match page_favicon {
        Some(icon) => {
            if tab_favicon
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &icon))
            {
                (false, None)
            } else {
                let old = tab_favicon.replace(icon);
                (true, old)
            }
        }
        None => {
            let old = tab_favicon.take();
            (old.is_some(), old)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_page_bounds_insets_sidebar_mode() {
        let viewport = size(px(1280.), px(803.));
        let bounds = initial_page_bounds_for(viewport, 220., false);

        assert!(f32::from(bounds.origin.x) >= 220. + 1.);
        assert_eq!(
            f32::from(bounds.origin.y),
            MAIN_ISLAND_INSET + 1. + TITLEBAR_HEIGHT
        );
        assert!(f32::from(bounds.size.width) < 1280.);
        assert!(f32::from(bounds.size.height) < 803.);
        assert_eq!(
            f32::from(bounds.size.width),
            1280. - f32::from(bounds.origin.x) - (MAIN_ISLAND_INSET + 1.)
        );
        assert_eq!(
            f32::from(bounds.size.height),
            803. - f32::from(bounds.origin.y) - (MAIN_ISLAND_INSET + 1.)
        );
    }

    #[test]
    fn initial_page_bounds_insets_collapsed_sidebar_mode() {
        let viewport = size(px(1280.), px(803.));
        let bounds = initial_page_bounds_for(viewport, 0., false);

        assert_eq!(f32::from(bounds.origin.x), MAIN_ISLAND_INSET + 1.);
        assert_eq!(
            f32::from(bounds.origin.y),
            MAIN_ISLAND_INSET + 1. + TITLEBAR_HEIGHT
        );
        assert_eq!(
            f32::from(bounds.size.width),
            1280. - 2. * (MAIN_ISLAND_INSET + 1.)
        );
        assert!(f32::from(bounds.size.height) < 803.);
    }

    #[test]
    fn initial_page_bounds_insets_top_tabs_mode() {
        let viewport = size(px(1280.), px(803.));
        let bounds = initial_page_bounds_for(viewport, 220., true);

        assert_eq!(f32::from(bounds.origin.x), MAIN_ISLAND_INSET + 1.);
        assert_eq!(
            f32::from(bounds.origin.y),
            top_tabs::top_tabs_extra_y(true) + 1. + TITLEBAR_HEIGHT
        );
        assert!(f32::from(bounds.size.width) < 1280.);
        assert!(f32::from(bounds.size.height) < 803.);
        assert_eq!(
            f32::from(bounds.size.height),
            803. - (top_tabs::top_tabs_extra_y(true) + 1. + TITLEBAR_HEIGHT)
                - (MAIN_ISLAND_INSET + 1.)
        );
    }

    fn test_favicon() -> Arc<RenderImage> {
        let pixels = image::RgbaImage::new(2, 2);
        Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
    }

    #[test]
    fn sync_tab_favicon_preserves_cached_icon_at_version_zero() {
        let cached = test_favicon();
        let mut tab_favicon = Some(cached.clone());
        let mut tab_version = 0;

        let (changed, old) = sync_tab_favicon(&mut tab_favicon, &mut tab_version, None, 0);
        assert!(!changed);
        assert!(old.is_none());
        assert!(tab_favicon
            .as_ref()
            .is_some_and(|img| Arc::ptr_eq(img, &cached)));
        assert_eq!(tab_version, 0);
    }

    #[test]
    fn sync_tab_favicon_updates_and_clears_when_version_advances() {
        let cached = test_favicon();
        let next = test_favicon();
        let mut tab_favicon = Some(cached.clone());
        let mut tab_version = 0;

        // Replace cached icon with new icon at version 1.
        let (changed, old) =
            sync_tab_favicon(&mut tab_favicon, &mut tab_version, Some(next.clone()), 1);
        assert!(changed);
        assert!(old.as_ref().is_some_and(|img| Arc::ptr_eq(img, &cached)));
        assert!(tab_favicon
            .as_ref()
            .is_some_and(|img| Arc::ptr_eq(img, &next)));
        assert_eq!(tab_version, 1);

        // Clear icon back to None at version 2 (cross-origin nav to no-favicon site).
        let (changed, old) = sync_tab_favicon(&mut tab_favicon, &mut tab_version, None, 2);
        assert!(changed);
        assert!(old.as_ref().is_some_and(|img| Arc::ptr_eq(img, &next)));
        assert!(tab_favicon.is_none());
        assert_eq!(tab_version, 2);
    }

    #[test]
    fn tab_matches_query_is_case_insensitive_and_trimmed() {
        assert!(tab_matches_query(
            "Zed Source",
            "https://zed.dev",
            "  source "
        ));
        assert!(tab_matches_query("Zed", "https://ZED.dev/docs", "zed.dev"));
        assert!(!tab_matches_query("Example", "https://example.com", "rust"));
        assert!(tab_matches_query("Anything", "https://a.com", "   "));
    }

    #[test]
    fn clearable_tab_ids_excludes_shown_pinned_and_unmatched_tabs() {
        // (id, pinned, shown, label, url)
        let tabs = [
            (1, true, false, "Pinned Match", "https://pin.example"),
            (2, false, true, "Active Split A", "https://a.example"),
            (3, false, true, "Active Split B", "https://b.example"),
            (4, false, false, "Background Match", "https://match.example"),
            (5, false, false, "Background Other", "https://other.example"),
        ];

        // Two split tabs only (plus a pinned tab): nothing clearable.
        assert!(clearable_tab_ids(tabs[..3].iter().copied(), "").is_empty());

        // No filter: only unpinned, non-shown tabs (4 and 5).
        assert_eq!(clearable_tab_ids(tabs, ""), HashSet::from([4, 5]));

        // Filter matching only tab 4: tab 5 is preserved.
        assert_eq!(clearable_tab_ids(tabs, "match"), HashSet::from([4]));

        // Filter matching only active tab 2: nothing clearable.
        assert!(clearable_tab_ids(tabs, "Split A").is_empty());
    }
}
