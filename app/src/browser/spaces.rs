//! Space model, icon palette, space switching, swipe gestures, and space switcher UI.

use super::*;

pub(super) struct SpaceMotion {
    pub(super) space_switch: Option<SpaceSwitch>,
    pub(super) swipe: Option<Swipe>,
    /// A swipe that was let go short of switching, springing back.
    pub(super) swipe_release: Option<SidebarSlide>,
    pub(super) space_switcher_scroll: gpui::ScrollHandle,
}

pub(super) fn space_switcher_overflow_edges(offset_x: f32, max_offset_x: f32) -> (bool, bool) {
    if max_offset_x <= 0. {
        return (false, false);
    }
    (offset_x < -1., offset_x > -max_offset_x + 1.)
}

/// A space, as in Arc: its own pinned tabs and Today, and a name, an icon and
/// a color that tints the window while it shows.
pub(super) struct Space {
    /// The same in every window and across launches.
    pub(super) id: u64,
    pub(super) name: String,
    /// A Tabler icon's name (always ASCII), an emoji, or empty for a plain
    /// dot.
    pub(super) icon: String,
    pub(super) theme: SpaceTheme,
    /// Pinned tabs first, then Today's newest first: the sidebar order, which
    /// is also what Cmd-1 through Cmd-9 count through.
    pub(super) tabs: Vec<Tab>,
    /// Its favorites: pinned tabs shown as a grid of icons above the rest.
    pub(super) favorites: Vec<Tab>,
    /// The tab that showed when the space was left, shown again on return.
    pub(super) last_active: Option<u64>,
    /// The pinned section is folded away, all but the tab showing.
    pub(super) pins_collapsed: bool,
    /// Whether tabs in this space stay warm (exempt from idle sleep/freeze).
    pub(super) keep_warm: bool,
    /// The folders its pinned tabs are in.
    pub(super) folders: Vec<folders::Folder>,
    /// The profile its tabs sign in with. `None` is the main one.
    pub(super) profile: Option<String>,
    /// Runtime agent control attached when an external agent is driving this
    /// space (either created for a task or claimed from the user).
    pub(super) control: Option<agent::SpaceControl>,
    /// True after an agent delivers this space with `present: "notify"` until
    /// the person enters the space.
    pub(super) delivered_unread: bool,
}

impl Space {
    pub(super) fn new(
        id: u64,
        name: impl Into<String>,
        icon: impl Into<String>,
        theme: SpaceTheme,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            icon: icon.into(),
            theme,
            tabs: Vec::new(),
            favorites: Vec::new(),
            last_active: None,
            pins_collapsed: false,
            keep_warm: false,
            folders: Vec::new(),
            profile: None,
            control: None,
            delivered_unread: false,
        }
    }

    pub(super) fn ownership(&self) -> agent::SpaceOwnership {
        match &self.control {
            None => agent::SpaceOwnership::User,
            Some(c) if c.is_delegated_to_user() => agent::SpaceOwnership::AgentDelegatedToUser,
            Some(_) => agent::SpaceOwnership::Agent,
        }
    }

    pub(super) fn is_agent_controlled(&self) -> bool {
        self.control.is_some()
    }

    pub(super) fn is_task_space(&self) -> bool {
        self.control
            .as_ref()
            .is_some_and(|control| control.created_for_task)
    }

    pub(super) fn has_protected_content(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.origin == TabOrigin::User || tab.pinned)
            || !self.favorites.is_empty()
            || !self.folders.is_empty()
    }

    pub(super) fn should_persist(&self) -> bool {
        self.keep_warm
            || !self
                .control
                .as_ref()
                .is_some_and(|c| c.created_for_task && !self.has_protected_content())
    }

    pub(super) fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|tab| tab.pinned).count()
    }

    /// Inserts a pinned tab at the end of the pinned group, or appends an
    /// unpinned Today tab at the bottom of the list (directly above `+`).
    pub(super) fn insert_tab(&mut self, tab: Tab) {
        if tab.pinned {
            let boundary = self.pinned_count();
            self.tabs.insert(boundary, tab);
        } else {
            self.tabs.push(tab);
        }
    }
}

/// The Tabler icons a space can have, offered in the space editor.
pub(super) const SPACE_SYMBOLS: &[&str] = &[
    "home",
    "briefcase",
    "code-circle-2",
    "palette",
    "book",
    "school",
    "flask",
    "chart-bar",
    "pencil",
    "users",
    "device-gamepad-2",
    "music",
    "device-tv",
    "camera",
    "plane",
    "shopping-cart",
    "coffee",
    "heart",
    "plant",
    "paw",
    "ball-football",
    "rocket",
    "bulb",
    "moon",
];

/// The art a space's icon is drawn with: the filled-in one of the same
/// name, which every one of `SPACE_SYMBOLS` has. Tabler has none for a few
/// of them, and those are filled icons of the same thing under another
/// name: a person for people, headphones for music, a mug for coffee, a
/// seedling for the plant, a trophy for the ball, a flame for the rocket, an
/// area chart for the bars.
pub(super) fn filled_symbol(icon: &str) -> String {
    if SPACE_SYMBOLS.contains(&icon) {
        format!("{icon}-filled")
    } else {
        icon.to_string()
    }
}

/// Whether a space's icon is one of `SPACE_SYMBOLS` rather than an emoji.
pub(super) fn is_symbol(icon: &str) -> bool {
    !icon.is_empty() && icon.is_ascii() && custom_icon(icon).is_none()
}

/// What a space's icon is called when it is an SVG someone uploaded: the
/// file in [`crate::assets::SPACE_ICON_DIR`], shown in greys, or in its own
/// colors with the second prefix.
pub(super) const CUSTOM_ICON: &str = "svg:";
pub(super) const CUSTOM_ICON_IN_COLOR: &str = "svg-color:";

/// An uploaded icon's file, and whether it keeps its colors.
pub(super) fn custom_icon(icon: &str) -> Option<(&str, bool)> {
    let (name, in_color) = match icon.strip_prefix(CUSTOM_ICON_IN_COLOR) {
        Some(name) => (name, true),
        None => (icon.strip_prefix(CUSTOM_ICON)?, false),
    };
    crate::assets::is_space_icon_name(name).then_some((name, in_color))
}

/// The biggest SVG taken as a space icon.
pub(super) const MAX_SPACE_ICON: usize = 512 * 1024;

/// The emoji a space can have, offered in the space editor.
pub(super) const SPACE_ICONS: &[&str] = &[
    "🏠", "💼", "🎨", "📚", "🎮", "🧪", "✈️", "🎵", "💡", "🌱", "⭐", "🔥", "🛒", "🍿", "🚀",
];

/// How many times the badge of a Space an agent handed over pulses before it
/// holds still. It stays unread until the person opens the Space, which may
/// be hours, and a pulse for all of them would keep the window rendering.
pub(super) const DELIVERED_PULSES: f32 = 3.;
pub(super) const SPACE_SWITCH: Duration = Duration::from_millis(280);
/// How far the new space's tabs slide in from.
pub(super) const SPACE_SLIDE_DISTANCE: f32 = 56.;
/// How far a swipe has to go to move to the next space when it is let go.
pub(super) const SWIPE_THRESHOLD: f32 = 64.;
/// How far a swipe moves before it is known to be sideways or up and down.
pub(super) const SWIPE_DECIDE: f32 = 8.;

/// A space switch in progress: the colors it blends from and how far off its
/// tabs start.
pub(super) struct SpaceSwitch {
    pub(super) start: Instant,
    pub(super) from_offset: f32,
    pub(super) from_space: u64,
    pub(super) to_space: u64,
    pub(super) target_asleep: bool,
    pub(super) sync_ms: f64,
    pub(super) preview_ms: f64,
    pub(super) activate_ms: f64,
    pub(super) signpost_id: u64,
    pub(super) pacing: gpui_cef::perf::FramePacingTracker,
}

/// A two-finger swipe over the sidebar, from touch down to lift off.
#[derive(Clone, Copy)]
pub(super) enum Swipe {
    /// Not far enough yet to tell which way it goes.
    Undecided { x: f32, y: f32 },
    /// Sideways: the tabs follow the fingers by this much.
    Sideways(f32),
    /// Up and down, which is not a space switch.
    Vertical,
}

/// Logs how long it has been since the last frame of an animation, for
/// RUST_LOG=perf=debug.
pub(super) fn perf_frame(what: &str) {
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    if !log::log_enabled!(target: "perf", log::Level::Debug) {
        return;
    }
    let now = Instant::now();
    if let Ok(mut last) = LAST.lock() {
        if let Some(gap) = last.map(|last| now - last) {
            log::debug!(target: "perf", "{what} frame after {:.1}ms", gap.as_secs_f32() * 1000.);
        }
        *last = Some(now);
    }
}

/// How far from `start` an animation of `duration` is, eased, or `None` once
/// it is over.
pub(super) fn eased_since(start: Instant, duration: Duration) -> Option<f32> {
    let t = start.elapsed().as_secs_f32() / duration.as_secs_f32();
    (t < 1.).then(|| ease_out_cubic(t))
}

/// Copies an SVG into the space icons folder, named by a hash of it, and
/// says the name.
pub(super) fn save_space_icon(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest as _, Sha256};
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SPACE_ICON {
        return Err("it is bigger than 512 KB".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "it is not an SVG".to_string())?;
    if !text.contains("<svg") {
        return Err("it is not an SVG".into());
    }
    let digest = Sha256::digest(&bytes);
    let hex: String = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = format!("{hex}.svg");
    let dir = crate::prefs::profile_dir()
        .ok_or("no home folder")?
        .join(crate::assets::SPACE_ICON_DIR);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    crate::prefs::write_atomic(&dir.join(&name), &bytes).map_err(|error| error.to_string())?;
    Ok(name)
}

pub(super) fn delete_space_confirm_detail(tabs: usize, favorites: usize) -> String {
    match (tabs, favorites) {
        (0, 0) => t("其中没有标签页。", "It has no tabs.").to_string(),
        (1, 0) => t(
            "其中的标签页将被关闭。按 ⌘⇧T 可重新打开。",
            "Its tab will be closed. ⌘⇧T reopens it.",
        )
        .to_string(),
        (tab_count, 0) => tf(
            || format!("其中的 {tab_count} 个标签页将被关闭。按 ⌘⇧T 可重新打开。"),
            || format!("Its {tab_count} tabs will be closed. ⌘⇧T reopens them."),
        ),
        (0, 1) => t(
            "其中的收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。",
            "Its favorite tab will be closed. ⌘⇧T reopens it.",
        )
        .to_string(),
        (0, fav_count) => tf(
            || format!("其中的 {fav_count} 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"),
            || format!("Its {fav_count} favorite tabs will be closed. ⌘⇧T reopens them."),
        ),
        (tab_count, fav_count) => {
            let tab_noun = if tab_count == 1 { "tab" } else { "tabs" };
            let fav_noun = if fav_count == 1 {
                "favorite tab"
            } else {
                "favorite tabs"
            };
            tf(
                || {
                    format!("其中的 {tab_count} 个标签页和 {fav_count} 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。")
                },
                || {
                    format!("Its {tab_count} {tab_noun} and {fav_count} {fav_noun} will be closed. ⌘⇧T reopens them.")
                },
            )
        }
    }
}

impl BrowserWindow {
    // Spaces

    /// Finishes the in-progress space switch transition, closing its signpost,
    /// recording JSONL telemetry, and logging frame-pacing hitch metrics.
    pub(super) fn finish_space_switch(&mut self, interrupted: bool) {
        let Some(switch) = self.space_motion.space_switch.take() else {
            return;
        };
        if switch.from_space == switch.to_space {
            return;
        }
        let summary = switch.pacing.summary(Instant::now());
        gpui_cef::perf::signpost_end(
            switch.signpost_id,
            "space_switch",
            &format!(
                "frames={} max_gap={:.1}ms hitches16={}",
                summary.frame_count, summary.max_frame_gap_ms, summary.hitch_16ms
            ),
        );
        if gpui_cef::perf::jsonl_enabled() {
            gpui_cef::perf::record_event(
                "space_switch",
                serde_json::json!({
                    "from_space": switch.from_space,
                    "to_space": switch.to_space,
                    "target_asleep": switch.target_asleep,
                    "interrupted": interrupted,
                    "sync_ms": switch.sync_ms,
                    "preview_ms": switch.preview_ms,
                    "activate_ms": switch.activate_ms,
                    "duration_ms": summary.duration_ms,
                    "frame_count": summary.frame_count,
                    "max_frame_gap_ms": summary.max_frame_gap_ms,
                    "hitch_16ms": summary.hitch_16ms,
                    "hitch_8ms": summary.hitch_8ms,
                    "total_hitch_16ms": summary.total_hitch_16ms,
                }),
            );
        }
        if !interrupted
            && summary.max_frame_gap_ms > 33.3
            && gpui_cef::perf::stall_warnings_enabled()
        {
            log::warn!(
                target: "perf",
                "space switch hitch: max_gap={:.1}ms hitches_16ms={} frames={} sync={:.1}ms (preview={:.1}ms activate={:.1}ms asleep={})",
                summary.max_frame_gap_ms,
                summary.hitch_16ms,
                summary.frame_count,
                switch.sync_ms,
                switch.preview_ms,
                switch.activate_ms,
                switch.target_asleep,
            );
        } else {
            log::debug!(
                target: "perf",
                "space switch: max_gap={:.1}ms hitches_16ms={} frames={} sync={:.1}ms (preview={:.1}ms activate={:.1}ms asleep={} interrupted={})",
                summary.max_frame_gap_ms,
                summary.hitch_16ms,
                summary.frame_count,
                switch.sync_ms,
                switch.preview_ms,
                switch.activate_ms,
                switch.target_asleep,
                interrupted,
            );
        }
    }

    /// Shows another space, and in it `tab` or else the tab it showed last.
    /// The window's color blends into the new space's and its tabs slide in
    /// from the side it is on.
    pub(super) fn enter_space_at(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.spaces_overview {
            self.close_spaces_overview(window, cx);
        }
        self.enter_space(index, None, window, cx);
    }

    pub(super) fn enter_space(
        &mut self,
        index: usize,
        tab: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        log::debug!(target: "input", "enter space {index} from {}, peeking {}", self.current, self.sidebar.peeking);
        self.dismiss_context_menus();
        if index >= self.spaces.len() {
            return;
        }
        if index == self.current {
            self.spaces[index].delivered_unread = false;
            if let Some(id) = tab {
                self.activate(id, window, cx);
            }
            return;
        }
        if self.space_motion.space_switch.is_some() {
            self.finish_space_switch(true);
        }
        let enter_start = Instant::now();
        let enter_span = gpui_cef::perf::SignpostSpan::begin("enter_space");
        let switch_signpost_id = gpui_cef::perf::signpost_id();
        gpui_cef::perf::signpost_begin(switch_signpost_id, "space_switch");
        self.close_find(window, cx);
        self.close_space_editor(window, cx);
        self.reset_sidebar_filter(window, cx);
        let direction = if index > self.current { 1. } else { -1. };
        self.spaces[self.current].last_active = self.active;
        self.float_videos_showing(cx);
        self.previews.overview_opening = false;
        let leaving_space_id = self.spaces[self.current].id;
        let leaving_is_agent_controlled = self.spaces[self.current].is_agent_controlled();
        if !leaving_is_agent_controlled {
            self.last_user_space = Some(leaving_space_id);
        }
        let preview_ms = self.capture_active_space_preview(leaving_space_id, false, cx);
        // Never hide an active agent-controlled space's OSR webview when
        // switching away: it has no native NSView to cover the user's space
        // and must keep painting IOSurface frames and running timers.
        if let Some(webview) = self.active_webview() {
            let keep_osr_visible = leaving_is_agent_controlled && !webview.read(cx).is_windowed();
            if !keep_osr_visible {
                webview.read(cx).set_hidden(true);
            }
        }
        for shown_id in self.visible_pane_ids() {
            self.mark_tab_hidden(shown_id);
        }
        self.active = None;
        self.current = index;
        self.space_motion
            .space_switcher_scroll
            .scroll_to_item(self.current);
        self.scroll_active_top_tab.set(true);
        let target_space_id = self.spaces[index].id;
        self.spaces[index].delivered_unread = false;
        self.space_motion.swipe = None;
        self.space_motion.swipe_release = None;
        // `last_active` is the later of what the person last showed here and
        // what the agent last worked on; the agent's target alone may be a
        // tab the person has since moved away from.
        let next = tab
            .or(self.space().last_active)
            .or_else(|| {
                self.space()
                    .control
                    .as_ref()
                    .and_then(|control| control.active_tab)
            })
            .filter(|id| self.in_view(*id))
            .or_else(|| self.most_recent_tab_in_view());
        // Starting a page that is asleep or was never opened holds the app up
        // for a few frames, right where the slide moves fastest. Such a page
        // has nothing to show yet anyway, so it waits for the slide to end.
        // App Tabs are native GPUI panes and never create a CEF webview.
        let asleep = next.is_some_and(|id| {
            self.all_tabs()
                .any(|tab| tab.id == id && tab.webview.is_none())
        });
        let target_asleep = next.is_some() && asleep;
        let activate_start = Instant::now();
        let mut activated_sync = false;
        match next {
            Some(id) if asleep => {
                let space = self.space().id;
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(SPACE_SWITCH).await;
                    this.update_in(cx, |this, window, cx| {
                        // Unless something else was opened, the space left, or overview opened.
                        if this.active.is_none()
                            && this.space().id == space
                            && !this.spaces_overview
                        {
                            this.activate(id, window, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Some(id) => {
                self.activate(id, window, cx);
                activated_sync = true;
            }
            None => window.focus(&self.root_focus, cx),
        }
        let activate_ms = activate_start.elapsed().as_secs_f64() * 1000.0;
        self.space_motion.space_switch = Some(SpaceSwitch {
            start: enter_start,
            from_offset: direction * SPACE_SLIDE_DISTANCE,
            from_space: leaving_space_id,
            to_space: target_space_id,
            target_asleep,
            sync_ms: 0.0,
            preview_ms,
            activate_ms,
            signpost_id: switch_signpost_id,
            pacing: gpui_cef::perf::FramePacingTracker::new(enter_start),
        });
        self.note_shown_space(cx);
        if !activated_sync {
            self.sync_current_takeover_overlay(window, cx);
            cx.notify();
        }
        let sync_ms = enter_start.elapsed().as_secs_f64() * 1000.0;
        if let Some(sw) = self.space_motion.space_switch.as_mut() {
            sw.sync_ms = sync_ms;
        }
        enter_span.finish(&format!("sync={sync_ms:.1}ms"));
    }

    /// Cmd-Opt-Right and Cmd-Opt-Left. Like Arc, it stops at either end.
    pub(super) fn step_space(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.current as isize + step;
        if next >= 0 && (next as usize) < self.spaces.len() {
            if self.spaces_overview {
                self.close_spaces_overview(window, cx);
            }
            self.enter_space(next as usize, None, window, cx);
        }
    }

    /// Asks about a new space, in the middle of the window: its name, icon,
    /// color and profile. Nothing is made until that is answered.
    pub(super) fn new_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not while this window is handling the key or click that asked.
        let takes_keyboard = !crate::launch_in_background();
        cx.defer_in(window, move |this, window, cx| {
            this.open_space_dialog(false, takes_keyboard, window, cx)
        });
    }

    /// Asks before deleting a space, saying what goes with it. The last
    /// persisted space cannot go; an ephemeral task space closes immediately.
    pub(super) fn confirm_delete_space(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.spaces.get(index) else {
            return;
        };
        if !space.should_persist() {
            let id = space.id;
            self.finish_agent_space(id, agent::Keep::None, true, window, cx);
            return;
        }
        let persisted_count = self.spaces.iter().filter(|s| s.should_persist()).count();
        if persisted_count <= 1 {
            self.show_toast(
                t("无法删除最后一个空间", "The last space can't be deleted"),
                cx,
            );
            return;
        }
        let id = space.id;
        let message = tf(
            || format!("确定要删除“{}”吗？", space.name),
            || format!("Delete “{}”?", space.name),
        );
        let detail = delete_space_confirm_detail(space.tabs.len(), space.favorites.len());
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &message,
            Some(&detail),
            &[t("删除空间", "Delete Space"), t("取消", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.delete_space(id, window, cx))
                    .ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// Deletes a space and its tabs, which can be reopened like any closed
    /// tab. Deleting the space showing moves to its neighbor first.
    pub(super) fn delete_space(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_space_after_asking(id, LeaveChecks::default(), window, cx);
    }

    fn delete_space_after_asking(
        &mut self,
        id: u64,
        mut checks: LeaveChecks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.spaces.iter().position(|space| space.id == id) else {
            return;
        };
        if !self.spaces[index].should_persist() {
            self.finish_agent_space(id, agent::Keep::None, true, window, cx);
            return;
        }
        if self.spaces.iter().filter(|s| s.should_persist()).count() <= 1 {
            return;
        }
        let space = &self.spaces[index];
        let pages = checks.pending(space.favorites.iter().chain(&space.tabs));
        match self.ask_batch_pages_to_leave(pages, &mut checks, window, cx) {
            leaving::BatchLeave::Immediate => {
                self.delete_space_now(id, window, cx);
            }
            leaving::BatchLeave::Wait(rx) => {
                cx.spawn_in(window, async move |this, cx| {
                    if rx.await == Ok(true) {
                        this.update_in(cx, |this, window, cx| {
                            this.delete_space_after_asking(id, checks, window, cx);
                        })
                        .ok();
                    }
                })
                .detach();
            }
            leaving::BatchLeave::Busy => {}
        }
    }

    pub(super) fn delete_space_now(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.spaces.iter().position(|space| space.id == id) else {
            return;
        };
        if !self.spaces[index].should_persist() {
            self.finish_agent_space(id, agent::Keep::None, true, window, cx);
            return;
        }
        if self.spaces.iter().filter(|s| s.should_persist()).count() <= 1 {
            return;
        }
        if self.spaces[index].control.is_some() {
            self.finish_agent_space(id, agent::Keep::All, true, window, cx);
        }
        let Some(index) = self.spaces.iter().position(|space| space.id == id) else {
            return;
        };
        if index == self.current {
            let neighbor = if index > 0 { index - 1 } else { 1 };
            self.enter_space(neighbor, None, window, cx);
        }
        let mut removed = self.spaces.remove(index);
        self.remove_space_preview(removed.id, cx);
        self.space_adblock.remove(&removed.id);
        self.ntp.remove_space(removed.id);
        if self.current > index {
            self.current -= 1;
            self.space_motion
                .space_switcher_scroll
                .scroll_to_item(self.current);
        }
        for tab in removed.tabs.drain(..) {
            let url = tab.url(cx);
            let title = tab.label(cx);
            self.push_closed(url, title);
            self.teardown_tab_page(&tab, cx);
            if let Some(old) = tab.favicon {
                drop_image_deferred(old, cx);
            }
        }
        for tab in removed.favorites.drain(..) {
            self.push_closed(tab.url(cx), tab.label(cx));
            self.teardown_tab_page(&tab, cx);
            if let Some(old) = tab.favicon {
                drop_image_deferred(old, cx);
            }
        }
        self.save_spaces(cx);
        self.show_toast(
            tf(
                || format!("已删除 {}", removed.name),
                || format!("Deleted {}", removed.name),
            ),
            cx,
        );
    }

    /// Moves a tab into another space, keeping it pinned or not: at the end
    /// of that space's pins, or at the bottom of its Today. Outside any folder,
    /// and in the other space's profile: it does not ask first, the toast
    /// says when that reloads the page.
    pub(super) fn move_tab_to_space(
        &mut self,
        id: u64,
        target: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A favorite dropped on a space becomes one of its pins.
        if self.unfavorite(id, cx) {
            self.save_spaces(cx);
        }
        let Some((space, _)) = self.find_tab(id) else {
            return;
        };
        if space == target || target >= self.spaces.len() {
            return;
        }
        if self.links.splits.has_tab(id) {
            self.remove_from_split(id, Some(window), cx);
        }
        let Some((space, index)) = self.find_tab(id) else {
            return;
        };
        let mut tab = self.spaces[space].tabs.remove(index);
        if let Some(webview) = tab.webview.as_ref() {
            webview.read(cx).set_hidden(true);
        }
        tab.folder = None;
        let profile = self.spaces[target].profile.clone();
        let reloads = self.change_tab_profile(&mut tab, profile, cx);
        self.spaces[target].insert_tab(tab);
        if self.active == Some(id) {
            self.active = None;
            self.close_find(window, cx);
        }
        // The window follows the tab to its new space, as in Arc.
        self.enter_space(target, Some(id), window, cx);
        self.save_spaces(cx);
        let name = self.spaces[target].name.clone();
        self.show_toast(
            if reloads {
                tf(
                    || format!("已移至 {name}。将在该空间的配置文件中重新加载。"),
                    || format!("Moved to {name}. It reloads in that Space's profile."),
                )
            } else {
                tf(|| format!("已移至 {name}"), || format!("Moved to {name}"))
            },
            cx,
        );
    }

    /// Picks a whole new theme, blending into it without sliding the tabs.
    pub(super) fn set_space_theme(&mut self, theme: SpaceTheme, cx: &mut Context<Self>) {
        if self.space().theme == theme {
            return;
        }
        if self.space_motion.space_switch.is_some() {
            self.finish_space_switch(true);
        }
        let now = Instant::now();
        let space_id = self.spaces[self.current].id;
        self.spaces[self.current].theme = theme;
        self.space_motion.space_switch = Some(SpaceSwitch {
            start: now,
            from_offset: 0.,
            from_space: space_id,
            to_space: space_id,
            target_asleep: false,
            sync_ms: 0.0,
            preview_ms: 0.0,
            activate_ms: 0.0,
            signpost_id: 0,
            pacing: gpui_cef::perf::FramePacingTracker::new(now),
        });
        self.save_spaces(cx);
        cx.notify();
    }

    /// The window's background.
    pub(super) fn render_backdrop(&self, window: &Window) -> Div {
        space_backdrop(&self.space().theme, window.viewport_size())
    }

    /// How far sideways the space's tabs are drawn: following a swipe,
    /// springing back from one, or sliding in after a switch.
    pub(super) fn space_offset(&self) -> f32 {
        if let Some(Swipe::Sideways(offset)) = self.space_motion.swipe {
            return self.rubber_band(offset);
        }
        if let Some(release) = &self.space_motion.swipe_release {
            if let Some(t) = eased_since(release.start, SPACE_SWITCH) {
                return release.from * (1. - t);
            }
        }
        if let Some(switch) = &self.space_motion.space_switch {
            if let Some(t) = eased_since(switch.start, SPACE_SWITCH) {
                return switch.from_offset * (1. - t);
            }
        }
        0.
    }

    /// A swipe toward a space that is not there only gives a little.
    pub(super) fn rubber_band(&self, offset: f32) -> f32 {
        let has_neighbor = if offset < 0. {
            self.current + 1 < self.spaces.len()
        } else {
            self.current > 0
        };
        let offset = if has_neighbor { offset } else { offset * 0.25 };
        offset.clamp(
            -self.sidebar.visible_sidebar_width,
            self.sidebar.visible_sidebar_width,
        )
    }

    /// A two-finger swipe over the sidebar moves between spaces, the tabs
    /// following the fingers until they lift. Scroll wheels have no touch
    /// phases, so they never start one; and the momentum events that come
    /// after the fingers lift are ignored, as nothing is being swiped then.
    pub(super) fn on_sidebar_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(px(16.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        log::debug!(target: "input", "sidebar scroll {:?} {dx:.1},{dy:.1}", event.touch_phase);
        match event.touch_phase {
            TouchPhase::Started => {
                // A swipe whose end was never heard is over all the same.
                if let Some(Swipe::Sideways(offset)) = self.space_motion.swipe.take() {
                    self.finish_swipe(self.rubber_band(offset), window, cx);
                }
                self.space_motion.swipe = Some(Swipe::Undecided { x: 0., y: 0. });
            }
            TouchPhase::Moved => match self.space_motion.swipe {
                Some(Swipe::Undecided { x, y }) => {
                    let (x, y) = (x + dx, y + dy);
                    self.space_motion.swipe = Some(if x.abs().max(y.abs()) < SWIPE_DECIDE {
                        Swipe::Undecided { x, y }
                    } else if x.abs() > y.abs() {
                        self.space_motion.swipe_release = None;
                        Swipe::Sideways(x)
                    } else {
                        Swipe::Vertical
                    });
                    cx.notify();
                }
                Some(Swipe::Sideways(offset)) => {
                    self.space_motion.swipe = Some(Swipe::Sideways(offset + dx));
                    cx.notify();
                }
                _ => {}
            },
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(Swipe::Sideways(offset)) = self.space_motion.swipe.take() {
                    self.finish_swipe(self.rubber_band(offset), window, cx);
                }
            }
        }
        if matches!(self.space_motion.swipe, Some(Swipe::Sideways(_))) {
            cx.stop_propagation();
        }
    }

    /// Fingers swept left go to the next space, right to the previous one;
    /// a short swipe springs back.
    pub(super) fn finish_swipe(
        &mut self,
        offset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = if offset <= -SWIPE_THRESHOLD {
            Some(self.current + 1)
        } else if offset >= SWIPE_THRESHOLD {
            self.current.checked_sub(1)
        } else {
            None
        };
        match target.filter(|target| *target < self.spaces.len()) {
            Some(target) => self.enter_space(target, None, window, cx),
            None => {
                self.space_motion.swipe_release = Some(SidebarSlide {
                    start: Instant::now(),
                    from: offset,
                });
                cx.notify();
            }
        }
    }

    /// Opens the dialog the current space is changed in.
    pub(super) fn open_space_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not while this window is handling the key or click that asked.
        cx.defer_in(window, |this, window, cx| {
            this.open_space_dialog(true, true, window, cx)
        });
    }

    /// Puts the dialog away, if it is open: the space it was about is no
    /// longer the one showing.
    pub(super) fn close_space_editor(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.close_space_dialog(cx);
    }

    // The sidebar's width

    /// Compact bottom Space Switcher strip with live Agent & Unread badges.
    pub(super) fn render_space_switcher_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.is_private()
            || (self.spaces.len() <= 1 && !self.spaces.iter().any(|s| s.control.is_some()))
        {
            return None;
        }
        let pills = self.spaces.iter().enumerate().map(|(index, space)| {
            let is_active = index == self.current;
            let has_agent = space.control.is_some();
            let needs_attention = space
                .control
                .as_ref()
                .is_some_and(|c| c.mark.hub_summary().4);
            let badge =
                agent_pip::space_badge_color(has_agent, needs_attention, space.delivered_unread);
            let label: SharedString = if space.name.trim().is_empty() {
                tf(
                    || format!("空间 {}", index + 1),
                    || format!("Space {}", index + 1),
                )
                .into()
            } else {
                space.name.clone().into()
            };

            div()
                .id(("sidebar-space-pill", space.id))
                .aria_selected(is_active)
                .role(Role::Button)
                .aria_label(label)
                .relative()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(px(7.))
                .cursor_pointer()
                .when(is_active, |pill| {
                    pill.bg(rgba(colors().glass_active))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                })
                .when(!is_active, |pill| {
                    pill.hover(|style| style.bg(rgba(colors().glass_hover)))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.enter_space(index, None, window, cx);
                }))
                .child(Self::render_space_icon(
                    space,
                    is_active || has_agent || space.delivered_unread,
                ))
                .when_some(badge, |pill, badge_color| {
                    let dot = div()
                        .absolute()
                        .top(px(2.))
                        .right(px(2.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(rgba(badge_color));
                    if has_agent || needs_attention {
                        pill.child(
                            dot.with_animation(
                                ("sidebar-space-badge", space.id),
                                Animation::new(Duration::from_millis(1600))
                                    .repeat()
                                    .with_easing(gpui::ease_in_out)
                                    .with_max_fps(PULSE_FPS),
                                |dot, delta| {
                                    let pulse = 1. - (2. * delta - 1.).abs();
                                    dot.opacity(0.4 + 0.6 * pulse)
                                },
                            ),
                        )
                    } else if space.delivered_unread {
                        // Dims and comes back a few times, then stays lit.
                        pill.child(
                            dot.with_animation(
                                ("sidebar-space-badge-delivered", space.id),
                                Animation::new(Duration::from_millis(
                                    (1600. * DELIVERED_PULSES) as u64,
                                ))
                                .with_max_fps(PULSE_FPS),
                                |dot, delta| {
                                    let cycle =
                                        gpui::ease_in_out((delta * DELIVERED_PULSES).fract());
                                    let dip = 1. - (2. * cycle - 1.).abs();
                                    dot.opacity(1. - 0.6 * dip)
                                },
                            ),
                        )
                    } else {
                        pill.child(dot)
                    }
                })
        });

        let max_offset_x = f32::from(self.space_motion.space_switcher_scroll.max_offset().x);
        let offset_x = f32::from(self.space_motion.space_switcher_scroll.offset().x);
        let (show_left_overflow, show_right_overflow) =
            space_switcher_overflow_edges(offset_x, max_offset_x);

        Some(
            div()
                .id("sidebar-space-switcher")
                .role(Role::Group)
                .aria_label(t("空间", "Spaces"))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .mt(px(4.))
                .pt(px(6.))
                .border_t_1()
                .border_color(rgba(colors().stroke))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .child(
                            div()
                                .id("sidebar-space-strip-scroll")
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(3.))
                                .overflow_x_scroll()
                                .track_scroll(&self.space_motion.space_switcher_scroll)
                                .children(pills),
                        )
                        .when(show_left_overflow, |wrap| {
                            wrap.child(
                                div()
                                    .id("sidebar-space-strip-overflow-left")
                                    .absolute()
                                    .left_0()
                                    .top(px(2.))
                                    .bottom(px(2.))
                                    .w(px(6.))
                                    .rounded_l(px(6.))
                                    .bg(rgba(colors().stroke)),
                            )
                        })
                        .when(show_right_overflow, |wrap| {
                            wrap.child(
                                div()
                                    .id("sidebar-space-strip-overflow-right")
                                    .absolute()
                                    .right_0()
                                    .top(px(2.))
                                    .bottom(px(2.))
                                    .w(px(6.))
                                    .rounded_r(px(6.))
                                    .bg(rgba(colors().stroke)),
                            )
                        }),
                )
                .child(
                    div()
                        .id("sidebar-space-add")
                        .role(Role::Button)
                        .aria_label(t("新建空间", "New Space"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_hover)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_space_dialog(false, true, window, cx);
                        }))
                        .child(icon("plus", rgba(colors().text_dim))),
                )
                .into_any_element(),
        )
    }

    /// A space's icon or emoji, or a dot in its color when it has neither.
    pub(super) fn render_space_icon(space: &Space, bright: bool) -> AnyElement {
        let color = if bright {
            rgb(space.theme.accent())
        } else {
            rgba(colors().text_faint)
        };
        // An uploaded logo keeps its light and dark parts, in greys unless
        // asked for in color: drawn as one color like the built-in icons,
        // its details would merge.
        if let Some((name, in_color)) = custom_icon(&space.icon) {
            return gpui::img(SharedString::from(format!(
                "{}/{name}",
                crate::assets::SPACE_ICON_DIR
            )))
            .size(px(16.))
            .flex_shrink_0()
            .grayscale(!in_color)
            .opacity(if bright { 1. } else { 0.5 })
            .into_any_element();
        }
        // Filled in, as Arc's are: in outline a space's icon reads as an
        // empty frame beside the tabs' own icons.
        if is_symbol(&space.icon) {
            return icon(&filled_symbol(&space.icon), color).into_any_element();
        }
        if space.icon.is_empty() {
            let dot = color;
            return div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .size(px(16.))
                .child(div().size(px(7.)).rounded_full().bg(dot))
                .into_any_element();
        }
        div()
            .flex()
            .flex_shrink_0()
            .justify_center()
            .w(px(16.))
            .text_size(px(13.))
            .opacity(if bright { 1. } else { 0.5 })
            .child(SharedString::from(space.icon.clone()))
            .into_any_element()
    }

    pub(super) fn effective_space_adblock(&self, space_id: u64) -> bool {
        self.space_adblock
            .get(&space_id)
            .copied()
            .unwrap_or_else(|| crate::settings::current().adblock)
    }

    pub(crate) fn space_adblock_state(&self, space_id: u64, cx: &App) -> (bool, u64) {
        let enabled = self.effective_space_adblock(space_id);
        let blocked = self
            .spaces
            .iter()
            .find(|space| space.id == space_id)
            .map(|space| {
                space
                    .tabs
                    .iter()
                    .chain(space.favorites.iter())
                    .filter_map(|tab| tab.webview.as_ref())
                    .map(|webview| webview.read(cx).adblock_blocked_count())
                    .sum()
            })
            .unwrap_or(0);
        (enabled, blocked)
    }

    pub(crate) fn set_space_adblock(
        &mut self,
        space_id: u64,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.space_adblock.insert(space_id, enabled);
        if let Some(space) = self.spaces.iter().find(|space| space.id == space_id) {
            for tab in space.tabs.iter().chain(space.favorites.iter()) {
                if let Some(webview) = tab.webview.as_ref() {
                    webview.read(cx).set_adblock_enabled(enabled);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_global_adblock(&self, cx: &App) {
        let global_enabled = crate::settings::current().adblock;
        for space in &self.spaces {
            if self.space_adblock.contains_key(&space.id) {
                continue;
            }
            for tab in space.tabs.iter().chain(space.favorites.iter()) {
                if let Some(webview) = tab.webview.as_ref() {
                    webview.read(cx).set_adblock_enabled(global_enabled);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_warm_task_space_persists() {
        let mut space = Space::new(1, "Warm Task", "", crate::style::theme_preset(0));
        space.control = Some(agent::SpaceControl::for_test(true));
        assert!(!space.should_persist());

        space.keep_warm = true;
        assert!(space.should_persist());

        space.keep_warm = false;
        space.control = None;
        assert!(space.should_persist());
    }
}
