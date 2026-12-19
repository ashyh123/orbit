//! Keeping what is open across quits and crashes, and what to do when a page
//! dies. The file format is in `crate::session`.

use gpui::{
    div, prelude::*, px, rgba, AnyElement, AnyWindowHandle, App, Bounds, Context, DisplayId,
    ElementId, EntityId, Global, Pixels, Task, Window, WindowBounds,
};
use gpui_cef::CrashKind;

use super::{little::LittleWindow, profiles::for_page, shared::SharedSpaces, BrowserWindow, Tab};
use crate::ui::Labelled;
use crate::{
    session::{
        ClosedTab, Placement, Rect, SavedLittle, SavedSplit, SavedTab, SavedWindow, Session,
        SpaceTabs, TabRef, WindowMode,
    },
    style::*,
};

/// How long after a change it reaches the session file: how much a crash can
/// lose, against how often the disk is written.
pub(super) const SAVE_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

/// The windows, as last saved.
#[derive(Default)]
struct Sessions {
    windows: Vec<(EntityId, SavedWindow)>,
    /// The tabs out in little windows.
    little: Vec<(EntityId, SavedLittle)>,
    /// Numbers the saves, for them to reach the disk in order.
    generation: u64,
    /// Quitting: the file has been written for the last time.
    finished: bool,
    /// The last space any window moved to, for a new window to start on.
    last_shown: Option<u64>,
    /// Windows being restored now bring their tabs back without loading
    /// any: the last run did not quit (see `crate::restore`).
    asleep: bool,
    /// Windows set aside by Start Without Restoring, on their way out. They
    /// leave the session without a trace, not as windows closed by hand.
    discarded: Vec<EntityId>,
    /// The windows this launch opened with: what came back from the last
    /// run. Start Without Restoring closes these and no others.
    came_back: Vec<AnyWindowHandle>,
    /// The launch is still opening the links it was started with: the tabs
    /// they become are noted (`WindowSession::launch_tabs`).
    launching: bool,
    /// Formal `--background` launch deferred restoring the saved session until
    /// user activation; while true, session writes must not overwrite disk.
    deferred_restore: bool,
}

impl Global for Sessions {}

impl Sessions {
    fn session(&self, clean_exit: bool) -> Session {
        Session {
            clean_exit,
            windows: self
                .windows
                .iter()
                .map(|(_, saved)| saved.clone())
                .collect(),
            little: self.little.iter().map(|(_, saved)| saved.clone()).collect(),
        }
    }

    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Writes the file off the main thread: a sync can take a while.
    fn save_in_background(cx: &mut App) {
        let sessions = cx.global_mut::<Sessions>();
        if sessions.deferred_restore {
            return;
        }
        let (generation, session) = (sessions.next_generation(), sessions.session(false));
        cx.background_executor()
            .spawn(async move { crate::session::write(generation, &session) })
            .detach();
    }

    /// Takes in a window's state and saves it if it changed.
    fn store(window: EntityId, saved: SavedWindow, cx: &mut App) {
        let sessions = cx.global_mut::<Sessions>();
        if sessions.finished || sessions.discarded.contains(&window) {
            return;
        }
        match sessions.windows.iter_mut().find(|(id, _)| *id == window) {
            Some((_, old)) if *old == saved => return,
            Some((_, old)) => *old = saved,
            None => sessions.windows.push((window, saved)),
        }
        Self::save_in_background(cx);
    }
}

/// Takes in the tab a little window holds, and saves it if it changed.
pub(super) fn store_little(window: EntityId, saved: SavedLittle, cx: &mut App) {
    let sessions = cx.global_mut::<Sessions>();
    if sessions.finished || sessions.discarded.contains(&window) {
        return;
    }
    match sessions.little.iter_mut().find(|(id, _)| *id == window) {
        Some((_, old)) if *old == saved => return,
        Some((_, old)) => *old = saved,
        None => sessions.little.push((window, saved)),
    }
    Sessions::save_in_background(cx);
}

/// A little window is gone, and its tab leaves the session with it. Not
/// while quitting, which closes it without the user having done so: says
/// whether it was let go of.
pub(super) fn forget_little(window: EntityId, cx: &mut App) -> bool {
    let sessions = cx.global_mut::<Sessions>();
    if sessions.finished {
        return false;
    }
    sessions.little.retain(|(id, _)| *id != window);
    Sessions::save_in_background(cx);
    true
}

/// Sets up what windows share. Before any window opens.
pub fn init(cx: &mut App) {
    cx.set_global(Sessions {
        launching: true,
        ..Sessions::default()
    });
    cx.set_global(SharedSpaces::load());
}

/// The space a new window opens on.
pub(super) fn last_shown_space(cx: &App) -> Option<u64> {
    cx.global::<Sessions>().last_shown
}

/// Whether the windows restored from here on bring their tabs back asleep.
/// For the first windows of a launch after a run that did not quit.
pub fn restore_asleep(asleep: bool, cx: &mut App) {
    cx.global_mut::<Sessions>().asleep = asleep;
}

/// Notes the windows open now as the ones that came back. Once the launch
/// has opened its first windows, and before anyone can open another.
pub fn note_came_back(cx: &mut App) {
    let windows = cx.windows();
    cx.global_mut::<Sessions>().came_back = windows;
}

/// The links that launched the app have opened: a link that arrives from
/// here on is not one of them.
pub fn launch_links_opened(cx: &mut App) {
    cx.global_mut::<Sessions>().launching = false;
}

/// Marks whether restoring the user's saved session is deferred until they
/// activate the app (used by formal `--background` auto-launches).
pub fn set_deferred_restore(deferred: bool, cx: &mut App) {
    cx.global_mut::<Sessions>().deferred_restore = deferred;
}

/// Clears and returns whether a deferred session restore is still pending.
pub fn take_deferred_restore(cx: &mut App) -> bool {
    if !cx.has_global::<Sessions>() {
        return false;
    }
    std::mem::take(&mut cx.global_mut::<Sessions>().deferred_restore)
}

/// Whether restoring the user's saved session is currently deferred.
pub fn is_deferred_restore(cx: &App) -> bool {
    cx.try_global::<Sessions>()
        .is_some_and(|sessions| sessions.deferred_restore)
}

/// Start Without Restoring: the windows that came back go, the session they
/// came from is set aside (renamed, so it can be put back by hand), and one
/// new window opens, on the links that launched the app if they are still
/// open in the windows that go, where their tabs are now. What the card had
/// to report goes along to the new one.
/// Windows opened since the launch stay, with what is in them: a new
/// window, a private one, an agent's.
fn start_afresh(crash: Option<crate::crash::Notice>, cx: &mut App) {
    // Each window's own, by the id it is kept under in the session: one
    // that has not been saved yet is on its way to being. One closed since
    // is not there to ask.
    let came_back = std::mem::take(&mut cx.global_mut::<Sessions>().came_back);
    // Not from the last run, so they are kept: what the tabs the launch's
    // links became show now, less any that have been closed since.
    let links: Vec<String> = came_back
        .iter()
        .filter_map(|handle| handle.downcast::<BrowserWindow>())
        .filter_map(|window| window.read(cx).ok().map(|window| window.launch_links(cx)))
        .flatten()
        .collect();
    let old: Vec<_> = came_back
        .into_iter()
        .filter_map(|handle| {
            let id = match (
                handle.downcast::<BrowserWindow>(),
                handle.downcast::<LittleWindow>(),
            ) {
                (Some(browser), _) => browser.update(cx, |_, _, cx| cx.entity_id()).ok()?,
                (_, Some(little)) => little.update(cx, |_, _, cx| cx.entity_id()).ok()?,
                _ => return None,
            };
            Some((handle, id))
        })
        .collect();
    {
        let sessions = cx.global_mut::<Sessions>();
        let gone: Vec<_> = old.iter().map(|(_, id)| *id).collect();
        sessions.windows.retain(|(id, _)| !gone.contains(id));
        sessions.little.retain(|(id, _)| !gone.contains(id));
        sessions.discarded.extend(gone);
    }
    match crate::session::set_aside() {
        Some(at) => log::warn!(
            "started without restoring; the session is at {}",
            at.display()
        ),
        None => log::warn!("started without restoring, and there was no session to set aside"),
    }
    // The windows that stay are the session now, in a file of its own.
    let sessions = cx.global::<Sessions>();
    if !sessions.windows.is_empty() || !sessions.little.is_empty() {
        Sessions::save_in_background(cx);
    }
    // First, or closing the last of the old ones would quit.
    let fresh = crate::open_window(super::WindowStart::arrived(links), cx);
    for (handle, _) in old {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    }
    let notice = crash.map(crate::restore::Notice::of_crash);
    if let (Some(window), Some(notice)) = (fresh, notice) {
        window
            .update(cx, |this, _, cx| this.show_crash_notice(notice, cx))
            .ok();
    }
}

/// Saves every window one last time, marked as a clean exit. Nothing after
/// this changes the file: windows closing on the way out are not the user
/// closing them.
pub fn finish_session(cx: &mut App) {
    if cx.global::<Sessions>().finished {
        return;
    }
    if is_deferred_restore(cx) {
        cx.global_mut::<Sessions>().finished = true;
        // The spaces wait a moment before they are written: not past the end.
        crate::prefs::flush_spaces();
        return;
    }
    for handle in cx.windows() {
        if let Some(handle) = handle.downcast::<BrowserWindow>() {
            handle.update(cx, |this, _, cx| this.save_session(cx)).ok();
        } else if let Some(handle) = handle.downcast::<LittleWindow>() {
            handle.update(cx, |this, _, cx| this.save_session(cx)).ok();
        }
    }
    let sessions = cx.global_mut::<Sessions>();
    sessions.finished = true;
    crate::session::write(sessions.next_generation(), &sessions.session(true));
    // The spaces wait a moment before they are written: not past the end.
    crate::prefs::flush_spaces();
}

fn rect(bounds: Bounds<Pixels>) -> Rect {
    Rect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    }
}

/// Where `window` is now.
pub(super) fn placement_of(window: &Window, cx: &App) -> Placement {
    let display = window.display(cx).map(|display| display.id());
    placement(window.window_bounds(), display)
}

fn placement(bounds: WindowBounds, display: Option<DisplayId>) -> Placement {
    let (mode, bounds) = match bounds {
        WindowBounds::Windowed(bounds) => (WindowMode::Windowed, bounds),
        WindowBounds::Maximized(bounds) => (WindowMode::Maximized, bounds),
        WindowBounds::Fullscreen(bounds) => (WindowMode::Fullscreen, bounds),
    };
    Placement {
        bounds: rect(bounds),
        mode,
        display: display.map(u64::from),
    }
}

/// Where a saved window goes, unless its display is gone or the window could
/// not be reached there.
pub fn restored_place(saved: &SavedWindow, cx: &App) -> Option<(WindowBounds, DisplayId)> {
    place_for(saved.placement?, cx)
}

/// Where a window that was at `placement` goes, with the same exceptions.
pub(super) fn place_for(placement: Placement, cx: &App) -> Option<(WindowBounds, DisplayId)> {
    let display = cx.find_display(DisplayId::new(placement.display?))?;
    let saved = placement.bounds;
    if !crate::session::reachable(&saved, &rect(display.visible_bounds())) {
        return None;
    }
    let bounds = Bounds::new(
        gpui::point(px(saved.x), px(saved.y)),
        gpui::size(px(saved.width), px(saved.height)),
    );
    let bounds = match placement.mode {
        WindowMode::Windowed => WindowBounds::Windowed(bounds),
        WindowMode::Maximized => WindowBounds::Maximized(bounds),
        WindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
    };
    Some((bounds, display.id()))
}

/// One window's part in the session.
#[derive(Default)]
pub(super) struct WindowSession {
    placement: Option<Placement>,
    /// The save that is on its way.
    pending: Option<Task<()>>,
    /// The tab that was showing, brought back asleep and not shown: still
    /// the one to show next time, until another is.
    asleep_active: Option<u64>,
    /// The tabs that the links the app was launched with became here.
    launch_tabs: Vec<u64>,
}

impl WindowSession {
    /// A tab was shown, so the one that came back asleep is no longer the
    /// one to show next time: not even once no tab is showing again.
    pub(super) fn a_tab_was_shown(&mut self) {
        self.asleep_active = None;
    }
}

fn crash_message(kind: CrashKind) -> &'static str {
    match kind {
        CrashKind::Crashed => "This page crashed.",
        CrashKind::Killed => "This page was stopped.",
        CrashKind::OutOfMemory => "This page ran out of memory.",
        CrashKind::LaunchFailed => "This page could not start.",
    }
}

impl BrowserWindow {
    /// Notes `tabs` as opened for links from outside, if those are the
    /// links that launched the app.
    pub(super) fn note_launch_tabs(&mut self, tabs: Vec<u64>, cx: &App) {
        if cx.global::<Sessions>().launching {
            self.session.launch_tabs.extend(tabs);
        }
    }

    /// What the tabs opened for the links that launched the app show now,
    /// those of them still open.
    fn launch_links(&self, cx: &App) -> Vec<String> {
        let launched = &self.session.launch_tabs;
        let tabs = self.all_tabs().filter(|tab| launched.contains(&tab.id));
        tabs.map(|tab| tab.url(cx)).collect()
    }

    /// Follows everything the session holds: the window's size and place,
    /// and through the window's own notifications its tabs and their pages.
    pub(super) fn watch_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = |window: &Window, cx: &App| Some(placement_of(window, cx));
        self.session.placement = here(window, cx);
        cx.observe_window_bounds(window, move |this, window, cx| {
            this.session.placement = here(window, cx);
            this.save_session_soon(cx);
        })
        .detach();
        cx.observe_self(Self::save_session_soon).detach();
        let id = cx.entity_id();
        cx.on_release(move |this, cx| this.leave_session(id, cx))
            .detach();
    }

    /// Saves in a moment. Changes come in bursts while a page loads, and a
    /// save already on its way picks them all up.
    fn save_session_soon(&mut self, cx: &mut Context<Self>) {
        if self.session.pending.is_some() {
            return;
        }
        self.session.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| {
                this.session.pending = None;
                this.save_session(cx);
            })
            .ok();
        }));
    }

    fn save_session(&self, cx: &mut Context<Self>) {
        // A private window leaves nothing behind, and an agent's is not one
        // to come back to.
        if self.is_private() || self.is_agent() {
            return;
        }
        Sessions::store(cx.entity_id(), self.saved_window(cx), cx);
    }

    /// The window is closing. The last one out quits the app, and what it had
    /// comes back next time. Any other was closed for good, so its session
    /// goes, and its Today tabs go to the archive rather than vanish.
    fn leave_session(&mut self, id: EntityId, cx: &mut App) {
        let sessions = cx.global::<Sessions>();
        let discarded = sessions.discarded.contains(&id);
        if sessions.finished || discarded || self.is_private() || self.is_agent() {
            return;
        }
        if !sessions.windows.iter().any(|(other, _)| *other != id) {
            Sessions::store(id, self.saved_window(cx), cx);
            return;
        }
        let tabs = self
            .spaces
            .iter()
            .filter(|space| space.should_persist())
            .flat_map(|space| &space.tabs);
        let today = tabs.filter(|tab| !tab.pinned);
        let today: Vec<_> = today.map(|tab| (tab.url(cx), tab.title(cx))).collect();
        crate::archive::add(today, crate::session::unix_now());
        cx.global_mut::<Sessions>()
            .windows
            .retain(|(other, _)| *other != id);
        Sessions::save_in_background(cx);
    }

    /// Remembers the space showing for the next new window. Each window's own
    /// is in the session. Switching spaces is too frequent to wait on a disk.
    pub(super) fn note_shown_space(&self, cx: &mut Context<Self>) {
        if self.is_private() || self.is_agent() || !self.space().should_persist() {
            return;
        }
        cx.global_mut::<Sessions>().last_shown = Some(self.space().id);
    }

    fn tab_ref(&self, id: u64) -> Option<TabRef> {
        if let Some((space, index)) = self.find_favorite(id) {
            return Some(favorite_tab_ref(&self.spaces[space].favorites, index));
        }
        let (space, index) = self.find_tab(id)?;
        let space = &self.spaces[space];
        let tab = &space.tabs[index];
        Some(if tab.pinned {
            pin_tab_ref(&space.tabs, index)
        } else {
            TabRef::Today(index - space.pinned_count())
        })
    }

    fn saved_window(&self, cx: &App) -> SavedWindow {
        let saved_tab = |tab: &Tab| SavedTab {
            url: tab.url(cx),
            title: tab.title(cx),
            name: tab.name.clone(),
            last_used: tab.last_used,
            profile: Some(tab.profile.clone()),
        };
        let in_ephemeral_space = !self.space().should_persist();
        let current_space = if in_ephemeral_space {
            self.last_user_space
                .filter(|id| {
                    self.spaces
                        .iter()
                        .any(|space| space.id == *id && space.should_persist())
                })
                .or_else(|| {
                    self.spaces
                        .iter()
                        .find(|space| space.should_persist())
                        .map(|space| space.id)
                })
        } else {
            Some(self.space().id)
        };
        SavedWindow {
            placement: self.session.placement,
            current_space,
            active: if in_ephemeral_space {
                None
            } else {
                self.active
                    .or(self.session.asleep_active)
                    .and_then(|id| self.tab_ref(id))
            },
            spaces: self
                .spaces
                .iter()
                .filter(|space| space.should_persist())
                .map(|space| SpaceTabs {
                    space: space.id,
                    today: space.tabs[space.pinned_count()..]
                        .iter()
                        .map(saved_tab)
                        .collect(),
                    last_active: space.last_active.and_then(|id| self.tab_ref(id)),
                    splits: self.saved_splits(space),
                })
                .collect(),
            closed: self
                .closed_history
                .entries()
                .iter()
                .map(|entry| ClosedTab {
                    url: entry.url.clone(),
                    title: entry.title.clone(),
                })
                .collect(),
        }
    }

    /// The tabs of `space` that show together.
    fn saved_splits(&self, space: &super::Space) -> Vec<SavedSplit> {
        let here = |id: u64| {
            space
                .favorites
                .iter()
                .chain(&space.tabs)
                .any(|tab| tab.id == id)
        };
        let layout_kind = self.links.splits.layout_kind_for(space.id);
        let multi = layout_kind.slots() >= 3;
        let space_extra = self.links.splits.extra_panes_for(space.id);
        let pairs = self.links.splits.pairs().iter();
        pairs
            .filter(|pair| here(pair.left) && here(pair.right))
            .filter_map(|pair| {
                let extra: Vec<TabRef> = if multi {
                    space_extra
                        .iter()
                        .copied()
                        .filter(|id| here(*id) && *id != pair.left && *id != pair.right)
                        .filter_map(|id| self.tab_ref(id))
                        .collect()
                } else {
                    Vec::new()
                };
                let layout = (multi && !extra.is_empty()).then(|| layout_kind.as_str().to_string());
                Some(SavedSplit {
                    left: self.tab_ref(pair.left)?,
                    right: self.tab_ref(pair.right)?,
                    share: pair.share,
                    row_is_right: pair.host == pair.right,
                    layout,
                    extra,
                })
            })
            .collect()
    }

    /// Finds a saved reference among the tabs of space `space`, whose restored
    /// Today tabs start at `first_today`.
    fn find_restored(&self, saved: &TabRef, space: usize, first_today: usize) -> Option<u64> {
        let space = &self.spaces[space];
        find_restored_in_space(saved, &space.tabs, &space.favorites, first_today)
    }

    /// Puts back what a window had: its Today tabs and closed tabs, the space
    /// and tab it was showing. Only the tab showing loads, and after a run
    /// that did not quit, not even that: it waits, with the rest, to be
    /// clicked. Today tabs of a space that has gone since join the one
    /// showing rather than be lost. Says whether there was anything to put
    /// back.
    pub(super) fn restore_tabs(
        &mut self,
        saved: &SavedWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let space_index = |this: &Self, id: u64| this.spaces.iter().position(|s| s.id == id);
        if let Some(current) = saved.current_space.and_then(|id| space_index(self, id)) {
            self.current = current;
        }
        self.closed_history.restore(
            saved
                .closed
                .iter()
                .map(|tab| (tab.url.clone(), tab.title.clone())),
        );
        if !saved.has_tabs() {
            return false;
        }
        let mut active = None;
        for list in &saved.spaces {
            let home = space_index(self, list.space);
            let space = home.unwrap_or(self.current);
            let space_profile = self.spaces[space].profile.clone();
            let first_today = self.spaces[space].tabs.len();
            for tab in &list.today {
                let id = self.next_tab_id();
                let mut restored = Tab::unloaded(id, tab.url.clone(), tab.title.clone(), false);
                restored.last_used = tab.last_used;
                restored.name = tab.name.clone();
                // Joining another space, a tab goes by that space.
                restored.profile = tab
                    .profile
                    .clone()
                    .filter(|_| home.is_some())
                    .unwrap_or_else(|| for_page(&tab.url, space_profile.as_deref()));
                self.spaces[space].tabs.push(restored);
                self.recent.push(id);
            }
            let space_id = self.spaces[space].id;
            for split in &list.splits {
                let left = self.find_restored(&split.left, space, first_today);
                let right = self.find_restored(&split.right, space, first_today);
                if let Some((left, right)) = left.zip(right) {
                    self.links.splits.restore(super::split::Pair {
                        share: split.share,
                        host: if split.row_is_right { right } else { left },
                        ..super::split::Pair::new(left, right)
                    });
                    if let Some(layout_str) = split.layout.as_deref() {
                        let kind = super::split::LayoutKind::parse(layout_str);
                        if kind.slots() >= 3 {
                            let extra: Vec<u64> = split
                                .extra
                                .iter()
                                .filter_map(|tab| self.find_restored(tab, space, first_today))
                                .filter(|id| *id != left && *id != right)
                                .collect();
                            if !extra.is_empty() {
                                self.links.splits.restore_layout_for(space_id, kind, extra);
                            }
                        }
                    }
                }
            }
            let last_active = list.last_active.as_ref();
            self.spaces[space].last_active =
                last_active.and_then(|tab| self.find_restored(tab, space, first_today));
            if Some(list.space) == saved.current_space {
                let showing = saved.active.as_ref();
                active = showing.and_then(|tab| self.find_restored(tab, space, first_today));
            }
        }
        // With what was showing gone, the next best thing.
        let active = active
            .or_else(|| {
                let shown = saved.active.as_ref()?;
                self.find_restored(shown, self.current, self.tabs().len())
            })
            .or_else(|| self.tabs().iter().find(|tab| !tab.pinned).map(|tab| tab.id));
        if cx.global::<Sessions>().asleep {
            self.session.asleep_active = active;
            if let Some(id) = active {
                self.recent.retain(|recent| *recent != id);
                self.recent.insert(0, id);
            }
            // With no page to take them, shortcuts go to the window.
            window.focus(&self.root_focus, cx);
            cx.notify();
        } else if let Some(id) = active {
            self.activate(id, window, cx);
        }
        true
    }

    /// Shows the tab that was showing when it came back asleep, for the
    /// smoke test, which cannot click one.
    pub(super) fn wake_asleep_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.session.asleep_active.take() {
            self.activate(id, window, cx);
        }
    }

    // When a page dies

    /// A dead page stays frozen on screen until reloaded. Its native view
    /// would cover anything drawn over it, so it is hidden and the recovery
    /// card takes its place.
    pub(super) fn on_page_crashed(&mut self, tab_id: u64, kind: CrashKind, cx: &mut Context<Self>) {
        let showing = self.active == Some(tab_id);
        let Some(tab) = self.tab_mut(tab_id) else {
            return;
        };
        tab.crashed = Some(kind);
        if let Some(webview) = tab.webview.as_ref().filter(|_| showing) {
            webview.read(cx).set_hidden(true);
        }
        cx.notify();
        if self.holds_welcome(tab_id) {
            self.welcome_crashed(tab_id, cx);
        }
    }

    /// Takes a tab out of its crashed state, on its way to loading something.
    fn clear_crash(&mut self, id: u64, cx: &mut Context<Self>) {
        let showing = self.active == Some(id);
        let Some(tab) = self.tab_mut(id).filter(|tab| tab.crashed.is_some()) else {
            return;
        };
        tab.crashed = None;
        if let Some(webview) = tab.webview.as_ref().filter(|_| showing) {
            webview.read(cx).set_hidden(false);
        }
        cx.notify();
    }

    pub(super) fn clear_active_crash(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active {
            self.clear_crash(id, cx);
        }
    }

    pub(super) fn reload_crashed(&mut self, id: u64, cx: &mut Context<Self>) {
        self.clear_crash(id, cx);
        let page = self.tab_mut(id).and_then(|tab| tab.webview.clone());
        if let Some(webview) = page {
            webview.read(cx).reload();
        }
    }

    /// What shows in place of the active page if it died.
    pub(super) fn render_crash_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.active_tab()?;
        let (id, kind) = (tab.id, tab.crashed?);
        let card = div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .rounded(px(12.))
            .border_1()
            .border_color(rgba(colors().stroke))
            .child(icon("alert-triangle", rgba(colors().text_dim)))
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(colors().text))
                    .child(crash_message(kind)),
            )
            .child(
                strip_button("crash-reload", "Reload", true)
                    .on_click(cx.listener(move |this, _, _, cx| this.reload_crashed(id, cx))),
            );
        Some(card.into_any_element())
    }

    /// On the row of a tab whose page died: a warning, and a way to reload it
    /// without going there.
    pub(super) fn render_crash_mark(
        &self,
        tab: &Tab,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        tab.crashed?;
        let id = tab.id;
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .child(icon("alert-triangle", rgba(colors().danger)))
                .child(
                    self.icon_button(
                        ElementId::NamedInteger("reload-crashed".into(), id),
                        "refresh",
                        true,
                        cx,
                        move |this, _, cx| this.reload_crashed(id, cx),
                    )
                    .labelled("Reload Crashed Tab"),
                )
                .into_any_element(),
        )
    }

    // When Orbit itself died

    /// Says what happened to the last run, until it is dismissed.
    pub fn show_crash_notice(&mut self, notice: crate::restore::Notice, cx: &mut Context<Self>) {
        self.crash_notice = Some(notice);
        cx.notify();
    }

    /// A card over the page, until it is dismissed: what became of the tabs,
    /// and a report to send if there is one. It asks before sending
    /// anything: Send sends the summary shown on it to PostHog (see
    /// `telemetry`). A build that cannot send, or a report that could not be
    /// read, offers a mail with the report attached instead.
    pub(super) fn render_crash_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.crash_notice.as_ref()?;
        let report = notice
            .crash
            .as_ref()
            .map(|crash| Self::render_crash_report(crash, cx));
        let (report_detail, report_button, can_send) = match report {
            Some((detail, button, can_send)) => (Some(detail), Some(button), can_send),
            None => (None, None, false),
        };
        let dismiss_label = match (
            can_send,
            report_button.is_some() || notice.offer_fresh_start,
        ) {
            (true, _) => "Don't Send",
            (false, true) => "Not Now",
            (false, false) => "OK",
        };
        let dismiss = strip_button("crash-notice-dismiss", dismiss_label, false)
            .on_click(cx.listener(|this, _, _, cx| {
                this.crash_notice = None;
                cx.notify();
            }))
            .into_any_element();
        let fresh_start = notice.offer_fresh_start.then(|| {
            let crash = notice.crash.clone();
            strip_button("crash-notice-fresh", "Start Without Restoring", false)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.crash_notice = None;
                    let crash = crash.clone();
                    // Not from inside this window's own update: it closes.
                    cx.defer(move |cx| start_afresh(crash, cx));
                }))
                .into_any_element()
        });
        let detail = [notice.about_tabs(), report_detail]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let buttons = [Some(dismiss), fresh_start, report_button]
            .into_iter()
            .flatten()
            .collect();
        Some(
            super::notice::card(
                "crash-notice",
                "alert-triangle",
                super::notice::text(notice.heading(), Some(detail).filter(|d| !d.is_empty())),
                buttons,
            )
            .into_any_element(),
        )
    }

    /// What the card says about a report, its button, and whether that
    /// button sends it rather than offer a mail.
    fn render_crash_report(
        notice: &crate::crash::Notice,
        cx: &mut Context<Self>,
    ) -> (String, AnyElement, bool) {
        let log = notice.log.clone();
        let summary = notice
            .summary
            .clone()
            .filter(|_| crate::telemetry::available());
        let can_send = summary.is_some();
        let (detail, send) = match summary {
            Some(summary) => (
                // True to `crash::Summary` and `telemetry::base_properties`.
                // Should it not go, the mail that opens instead is for the
                // person to read before sending, as below.
                format!(
                    "Send a crash report so we can fix it? It says where in {name}'s code it \
                     crashed ({}) and which versions of {name} and macOS you have, and nothing \
                     about what you were browsing.",
                    summary.headline(),
                    name = crate::brand::SHORT_NAME,
                ),
                strip_button("crash-notice-send", "Send", true)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let log = log.clone();
                        crate::telemetry::send_crash_report(
                            summary.clone(),
                            cx,
                            move |sent, cx| {
                                // It was meant to go: offer the mail rather than lose it.
                                if !sent {
                                    crate::crash_report::compose(Some(&log), cx);
                                }
                            },
                        );
                        this.crash_notice = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            ),
            None => (
                "Report it by mail so we can fix it? The mail has the crash report attached, \
                 for you to read before sending."
                    .to_string(),
                strip_button("crash-notice-report", "Report…", true)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        crate::crash_report::compose(Some(&log), cx);
                        this.crash_notice = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            ),
        };
        (detail, send, can_send)
    }
}

impl BrowserWindow {
    /// Asks about usage counts on a card, as onboarding does on its page.
    pub fn ask_about_usage_counts(&mut self, cx: &mut Context<Self>) {
        self.usage_question = true;
        cx.notify();
    }

    /// The question onboarding asks, on a card. Nothing is sent until it
    /// is answered; closing the window leaves it for the next launch. Both
    /// answers look the same, so neither is the one to press.
    pub(super) fn render_usage_question(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.usage_question {
            return None;
        }
        let answer = |id: &'static str, label: &'static str, agreed: bool| {
            strip_button(id, label, false)
                .on_click(cx.listener(move |this, _, _, cx| {
                    crate::telemetry::answer(agreed, cx);
                    this.usage_question = false;
                    cx.notify();
                }))
                .into_any_element()
        };
        Some(
            super::notice::card(
                "usage-question",
                "chart-bar",
                super::notice::text(
                    crate::i18n::t(
                        concat!(
                            "是否帮助统计 ",
                            crate::brand::short_name!(),
                            " 的使用人数？"
                        ),
                        concat!("Help us count ", crate::brand::short_name!(), "'s users?"),
                    ),
                    Some(crate::telemetry::question().to_string()),
                ),
                vec![
                    answer(
                        "usage-question-no",
                        crate::i18n::t("暂不需要", "No Thanks"),
                        false,
                    ),
                    answer(
                        "usage-question-yes",
                        crate::i18n::t("愿意参与", "Count Me In"),
                        true,
                    ),
                ],
            )
            .into_any_element(),
        )
    }
}

fn favorite_tab_ref(favorites: &[Tab], index: usize) -> TabRef {
    let url = favorites[index].url.clone();
    let occurrence = favorites[..index]
        .iter()
        .filter(|tab| tab.url == url)
        .count();
    if occurrence == 0 {
        TabRef::Favorite(url)
    } else {
        TabRef::FavoriteAt(url, occurrence)
    }
}

fn pin_tab_ref(tabs: &[Tab], index: usize) -> TabRef {
    let url = tabs[index].url.clone();
    let occurrence = tabs[..index]
        .iter()
        .filter(|tab| tab.pinned && tab.url == url)
        .count();
    if occurrence == 0 {
        TabRef::Pin(url)
    } else {
        TabRef::PinAt(url, occurrence)
    }
}

fn find_restored_in_space(
    saved: &TabRef,
    tabs: &[Tab],
    favorites: &[Tab],
    first_today: usize,
) -> Option<u64> {
    match saved {
        TabRef::Today(index) => tabs.get(first_today.checked_add(*index)?),
        TabRef::Pin(url) => tabs.iter().find(|tab| tab.pinned && tab.url == *url),
        TabRef::PinAt(url, occurrence) => tabs
            .iter()
            .filter(|tab| tab.pinned && tab.url == *url)
            .nth(*occurrence),
        TabRef::Favorite(url) => favorites.iter().find(|tab| tab.url == *url),
        TabRef::FavoriteAt(url, occurrence) => favorites
            .iter()
            .filter(|tab| tab.url == *url)
            .nth(*occurrence),
    }
    .map(|tab| tab.id)
}

/// A button in a strip or on a card, filled if it is the one to press.
fn strip_button(id: &'static str, label: &'static str, primary: bool) -> gpui::Stateful<gpui::Div> {
    super::notice::button(id, label, primary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_of_dying_says_something_different() {
        let messages = [
            CrashKind::Crashed,
            CrashKind::Killed,
            CrashKind::OutOfMemory,
            CrashKind::LaunchFailed,
        ]
        .map(crash_message);
        let distinct: std::collections::HashSet<_> = messages.iter().collect();
        assert_eq!(distinct.len(), messages.len());
    }

    #[test]
    fn window_modes_keep_their_bounds() {
        let bounds = Bounds::new(
            gpui::point(px(-100.), px(20.)),
            gpui::size(px(1000.), px(700.)),
        );
        let saved = placement(WindowBounds::Fullscreen(bounds), Some(DisplayId::new(4)));
        assert_eq!(saved.mode, WindowMode::Fullscreen);
        assert_eq!(saved.display, Some(4));
        assert_eq!(saved.bounds.x, -100.);
        assert_eq!(saved.bounds.height, 700.);
    }

    #[test]
    fn duplicate_pinned_urls_preserve_split_and_active_second_pin() {
        let tabs = vec![
            Tab::unloaded(10, "https://dup.test/".into(), "Pin 1".into(), true),
            Tab::unloaded(11, "https://other.test/".into(), "Other".into(), true),
            Tab::unloaded(12, "https://dup.test/".into(), "Pin 2".into(), true),
        ];
        let favorites = Vec::new();
        let left_ref = pin_tab_ref(&tabs, 0);
        let right_ref = pin_tab_ref(&tabs, 2);
        let active_ref = pin_tab_ref(&tabs, 2);
        assert_eq!(left_ref, TabRef::Pin("https://dup.test/".into()));
        assert_eq!(right_ref, TabRef::PinAt("https://dup.test/".into(), 1));

        let saved_split = SavedSplit {
            left: left_ref,
            right: right_ref,
            share: 0.35,
            row_is_right: true,
            layout: None,
            extra: Vec::new(),
        };
        let encoded_split = serde_json::to_value(&saved_split).unwrap();
        let decoded_split: SavedSplit = serde_json::from_value(encoded_split).unwrap();
        let encoded_active = serde_json::to_value(&active_ref).unwrap();
        let decoded_active: TabRef = serde_json::from_value(encoded_active).unwrap();

        // Simulate restore with fresh tab IDs.
        let restored_tabs = vec![
            Tab::unloaded(20, "https://dup.test/".into(), "Pin 1".into(), true),
            Tab::unloaded(21, "https://other.test/".into(), "Other".into(), true),
            Tab::unloaded(22, "https://dup.test/".into(), "Pin 2".into(), true),
        ];
        let left_id =
            find_restored_in_space(&decoded_split.left, &restored_tabs, &favorites, 3).unwrap();
        let right_id =
            find_restored_in_space(&decoded_split.right, &restored_tabs, &favorites, 3).unwrap();
        let active_id =
            find_restored_in_space(&decoded_active, &restored_tabs, &favorites, 3).unwrap();

        assert_eq!(left_id, 20);
        assert_eq!(right_id, 22);
        assert_eq!(active_id, 22);

        let mut splits = super::super::split::Splits::default();
        splits.restore(super::super::split::Pair {
            share: decoded_split.share,
            host: if decoded_split.row_is_right {
                right_id
            } else {
                left_id
            },
            ..super::super::split::Pair::new(left_id, right_id)
        });
        let pair = splits.pair(active_id).expect("split must be preserved");
        assert_eq!(pair.left, 20);
        assert_eq!(pair.right, 22);
        assert_eq!(pair.host, 22);
        assert!((pair.share - 0.35).abs() < f32::EPSILON);
    }

    #[test]
    fn duplicate_favorite_urls_preserve_split_and_active_second_favorite() {
        let tabs = Vec::new();
        let favorites = vec![
            Tab::unloaded(30, "https://fav.test/".into(), "Fav 1".into(), false),
            Tab::unloaded(31, "https://other.test/".into(), "Other".into(), false),
            Tab::unloaded(32, "https://fav.test/".into(), "Fav 2".into(), false),
        ];
        let left_ref = favorite_tab_ref(&favorites, 0);
        let right_ref = favorite_tab_ref(&favorites, 2);
        let active_ref = favorite_tab_ref(&favorites, 2);
        assert_eq!(left_ref, TabRef::Favorite("https://fav.test/".into()));
        assert_eq!(right_ref, TabRef::FavoriteAt("https://fav.test/".into(), 1));

        let saved_split = SavedSplit {
            left: left_ref,
            right: right_ref,
            share: 0.65,
            row_is_right: false,
            layout: None,
            extra: Vec::new(),
        };
        let encoded_split = serde_json::to_value(&saved_split).unwrap();
        let decoded_split: SavedSplit = serde_json::from_value(encoded_split).unwrap();
        let encoded_active = serde_json::to_value(&active_ref).unwrap();
        let decoded_active: TabRef = serde_json::from_value(encoded_active).unwrap();

        let restored_favorites = vec![
            Tab::unloaded(40, "https://fav.test/".into(), "Fav 1".into(), false),
            Tab::unloaded(41, "https://other.test/".into(), "Other".into(), false),
            Tab::unloaded(42, "https://fav.test/".into(), "Fav 2".into(), false),
        ];
        let left_id =
            find_restored_in_space(&decoded_split.left, &tabs, &restored_favorites, 0).unwrap();
        let right_id =
            find_restored_in_space(&decoded_split.right, &tabs, &restored_favorites, 0).unwrap();
        let active_id =
            find_restored_in_space(&decoded_active, &tabs, &restored_favorites, 0).unwrap();

        assert_eq!(left_id, 40);
        assert_eq!(right_id, 42);
        assert_eq!(active_id, 42);

        let mut splits = super::super::split::Splits::default();
        splits.restore(super::super::split::Pair {
            share: decoded_split.share,
            host: if decoded_split.row_is_right {
                right_id
            } else {
                left_id
            },
            ..super::super::split::Pair::new(left_id, right_id)
        });
        let pair = splits.pair(active_id).expect("split must be preserved");
        assert_eq!(pair.left, 40);
        assert_eq!(pair.right, 42);
        assert_eq!(pair.host, 40);
        assert!((pair.share - 0.65).abs() < f32::EPSILON);
    }
}
