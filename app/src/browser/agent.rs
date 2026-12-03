//! An agent's window: an ordinary browser window that belongs to an agent
//! outside Orbit (see `crate::agent` and `docs/agents.md`).
//!
//! It has one space of its own, Agents, with a profile of its own, so the
//! agent is signed in nowhere. It is not kept for the next launch, links
//! from other apps never land in it, and its pages are drawn by gpui, so
//! they go on drawing behind other windows.
//!
//! This is what the agent's tools do to the window. Reading a page and
//! acting in it is `crate::agent::page`, over DevTools.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    div, point, prelude::*, px, rgba, size, svg, Animation, AnimationExt, AnyElement, App,
    BoxShadow, Context, Entity, FontWeight, KeyDownEvent, MouseButton, Role, SharedString,
    Transformation, Window,
};
use gpui_cef::{NavigationFilter, Webview};
use orbit_agent::scope::DomainAllowlist;

pub(crate) use super::profiles::AgentProfileMode;
use super::{profiles, BrowserWindow, Space, SpaceTheme, Tab, TabOrigin, ThemeColor};
use crate::style::{
    colors, glass, icon, rail_bg, window_drag_handle, TITLEBAR_HEIGHT, TRAFFIC_LIGHTS_WIDTH,
};

/// Style A ambient aura endpoints while the agent is actively driving the page.
pub(super) const AGENT_AURORA_A: u32 = 0x7b9cffff;
const AGENT_AURORA_B: u32 = 0x34d399ff;
/// Warm amber indicator when the agent explicitly hands off to the person.
pub(super) const AGENT_WAIT: u32 = 0xf59e0bff;
/// How big the agent's arrow is drawn, and where in that its tip is: the
/// drawing is 24 across with its tip at (5, 4).
const ARROW: f32 = 26.;
const ARROW_TIP: (f32, f32) = (5. * ARROW / 24., 4. * ARROW / 24.);

/// The colors agents' arrows come in, bright enough to show on a light page
/// and on a dark one behind their white edge.
const ARROW_COLORS: [u32; 6] = [
    0x7c5cffff, 0xff4d8dff, 0x12b886ff, 0xff922bff, 0x339af0ff, 0xe64980ff,
];

/// The next of them: one after another, round and round.
fn next_arrow_color() -> u32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    ARROW_COLORS[NEXT.fetch_add(1, Ordering::Relaxed) % ARROW_COLORS.len()]
}

/// Linearly blends two `0xRRGGBBAA` colors by `t` in `0.0..=1.0`.
fn blend_rgba(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let mix = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0., 255.) as u32
    };
    (mix(24) << 24) | (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

/// Replaces the alpha byte of a `0xRRGGBBAA` color.
pub(super) fn with_alpha(color: u32, alpha: u8) -> u32 {
    (color & 0xffff_ff00) | u32::from(alpha)
}

/// Eases out a little past the end and settles back, so the arrow arrives
/// as something thrown and caught, not as something on a rail.
fn ease_out_back(along: f32) -> f32 {
    const OVER: f32 = 1.4;
    let back = along - 1.;
    1. + (OVER + 1.) * back.powi(3) + OVER * back.powi(2)
}

/// How long the cursor takes to get to what it is about to click. The click
/// is sent as it arrives (`crate::agent::tools`).
pub(crate) const GLIDE: Duration = Duration::from_millis(420);
/// How long the ring it leaves there takes to spread and go.
const RIPPLE: Duration = Duration::from_millis(420);

/// What an agent's window knows of its agent.
pub(super) struct AgentMark {
    /// Who the agent says it is. Its own word: shown, never trusted.
    name: SharedString,
    /// Brief handoff message when the agent asks the person to intervene.
    doing: SharedString,
    state: AgentState,
    /// True when the agent explicitly handed off for user intervention
    /// (as opposed to the user manually pressing Esc / Take over).
    needs_user: bool,
    /// What the agent has asked the person, if it is waiting on an answer.
    asking: Option<Asking>,
    /// The color of its arrow: each agent's window has its own, so two at
    /// work are told apart at a glance.
    color: u32,
    cursor: Option<Cursor>,
    /// Whether this agent is borrowing an existing human window rather than
    /// owning a dedicated agent window.
    borrowed: bool,
    /// Native macOS CoreAnimation HUD overlay when active over a windowed page.
    overlay: Option<gpui_cef::TakeOverOverlay>,
    /// Whether the agent is the one driving its pages now: `Working`, with a
    /// connection. Shared with its tabs' navigation filters, which let the
    /// person go anywhere while they have taken over.
    driving: Rc<Cell<bool>>,
}

impl AgentMark {
    fn new(name: String, borrowed: bool, color: u32) -> Self {
        Self {
            name: name.into(),
            doing: SharedString::default(),
            state: AgentState::Working,
            needs_user: false,
            asking: None,
            color,
            cursor: None,
            borrowed,
            overlay: None,
            driving: Rc::new(Cell::new(true)),
        }
    }

    /// Changes its state, and with it whether it is driving.
    fn set_state(&mut self, state: AgentState) {
        self.state = state;
        self.driving.set(state == AgentState::Working);
    }

    fn is_dedicated(&self) -> bool {
        !self.borrowed
    }

    fn is_borrowed(&self) -> bool {
        self.borrowed
    }
}

/// Which of the person's spaces an ephemeral Agent Space is currently bound to
/// via `switch_space` (using that space's profile & sign-ins).
#[derive(Clone)]
pub(super) struct BoundSpace {
    pub(super) id: u64,
    pub(super) name: String,
}

/// Runtime ownership of a `Space`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpaceOwnership {
    User,
    Agent,
    AgentDelegatedToUser,
}

impl SpaceOwnership {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::AgentDelegatedToUser => "agent_delegated_to_user",
        }
    }
}

/// Which agent-opened tabs to keep when finishing an agent-controlled space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Keep {
    None,
    All,
    Tabs(HashSet<u64>),
}

/// Result of finishing agent control over a space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FinishOutcome {
    pub destroyed: bool,
    pub closed_tabs: Vec<u64>,
    pub kept_tabs: Vec<u64>,
}

/// Runtime control state attached to any `Space` currently driven by an
/// external agent (either created for a task or claimed from the user).
pub(super) struct SpaceControl {
    pub(super) connection: u64,
    /// When a tool call of its last started or ended in this space
    /// (`crate::agent::tools::note_call`). A `Working` agent quiet for long
    /// enough leaves the space to go cold (`super::idle`).
    pub(super) last_call: Instant,
    pub(super) created_for_task: bool,
    pub(super) mark: AgentMark,
    /// The agent's own active tab inside this space, independent of the
    /// window's currently viewed `self.active`.
    pub(super) active_tab: Option<u64>,
    /// Logical user space currently entered via `switch_space` (`None` = default).
    pub(super) bound_space: Option<BoundSpace>,
    /// Tabs stashed per logical space (`None` = default, `Some(user_space_id)` =
    /// user space) so `switch_space` isolates cookies and tabs while keeping a
    /// single visual Space in the window.
    pub(super) stashed_tabs: HashMap<Option<u64>, (Vec<Tab>, Option<u64>)>,
    /// Profile isolation mode for this agent space.
    pub(super) profile_mode: AgentProfileMode,
    /// In-memory CEF request context when `profile_mode == AgentProfileMode::Ephemeral`.
    pub(super) ephemeral_store: Option<gpui_cef::EphemeralStore>,
    /// Temporary profile directory on disk when `profile_mode == AgentProfileMode::CloneSpace(_)`.
    /// Cleaned up automatically when `SpaceControl` is dropped.
    pub(super) temp_profile_dir: Option<PathBuf>,
    /// Default profile name restored when switching back from a bound user space.
    pub(super) default_profile: Option<String>,
    /// The `allowed_domains` the agent declared, and the filter that holds
    /// its tabs here to them: see [`BrowserWindow::agent_hold_to_domains`].
    pub(super) allowed_domains: Option<(DomainAllowlist, NavigationFilter)>,
}

impl Drop for SpaceControl {
    fn drop(&mut self) {
        if let Some(dir) = self.temp_profile_dir.take() {
            if let Err(err) = std::fs::remove_dir_all(&dir) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    log::warn!(
                        "failed to clean up temp agent profile {}: {err}",
                        dir.display()
                    );
                }
            }
        }
    }
}

/// Resolves an optional profile argument passed to `create_task_space` into
/// `(AgentProfileMode, Option<String>)`.
fn resolve_task_profile_arg(profile: Option<String>) -> (AgentProfileMode, Option<String>) {
    match profile.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => (AgentProfileMode::Persistent, None),
        Some(raw)
            if raw.eq_ignore_ascii_case("ephemeral") || raw.eq_ignore_ascii_case("isolated") =>
        {
            (AgentProfileMode::Ephemeral, None)
        }
        Some(raw)
            if raw.eq_ignore_ascii_case("persistent") || raw.eq_ignore_ascii_case("agents") =>
        {
            (AgentProfileMode::Persistent, Some(profiles::AGENTS.into()))
        }
        Some(raw) if raw.eq_ignore_ascii_case("main") || raw.eq_ignore_ascii_case("default") => {
            (AgentProfileMode::Persistent, None)
        }
        Some(raw) => (AgentProfileMode::Persistent, Some(raw.to_string())),
    }
}

/// Resolves (and upgrades from Main if needed) the profile used when an agent
/// enters the isolated Agents space (`switch_space("Agents")`).
/// Returns `(profile, upgraded_from_main)`.
fn resolve_agents_space_profile(control: &mut SpaceControl) -> (Option<String>, bool) {
    let upgraded =
        control.profile_mode == AgentProfileMode::Persistent && control.default_profile.is_none();
    if upgraded {
        control.default_profile = Some(profiles::AGENTS.into());
    }
    (control.default_profile.clone(), upgraded)
}

/// Ends what the agent side holds on `tab`'s page: its per-tab call lock and
/// its DevTools session. A page that stays open (`stays_open`), now the
/// person's, also gets its file chooser back; one about to close does not
/// need the round trip.
fn release_agent_hold(tab: &Tab, stays_open: bool, cx: &App) {
    crate::agent::tools::evict_tab_lock(tab.id);
    let Some(target) = tab
        .webview
        .as_ref()
        .and_then(|webview| webview.read(cx).target_id())
    else {
        return;
    };
    if stays_open {
        crate::agent::page::Page::detach_and_evict(&target);
    } else {
        crate::agent::page::Page::evict(&target);
    }
}

/// Whether a space already runs as `wanted` asks, so applying it would change
/// nothing but throw away its cookie store or re-copy its cloned profile.
/// `Persistent` here means the shared Agents profile, which is what
/// `agent_set_space_profile_mode` gives it.
fn profile_mode_in_place(
    current: &AgentProfileMode,
    default_profile: Option<&str>,
    wanted: &AgentProfileMode,
) -> bool {
    current == wanted
        && (*wanted != AgentProfileMode::Persistent || default_profile == Some(profiles::AGENTS))
}

impl SpaceControl {
    pub(super) fn is_delegated_to_user(&self) -> bool {
        self.mark.state == AgentState::TakenOver
    }

    pub(super) fn needs_attention(&self) -> bool {
        self.mark.needs_user || self.mark.asking.is_some()
    }

    /// The agent as the idle-tab watcher sees it. `calling`: a call of its
    /// is under way right now.
    pub(super) fn idle_use(&self, calling: bool) -> super::idle::AgentUse {
        use super::idle::AgentUse;
        match self.mark.state {
            AgentState::TakenOver => AgentUse::TakenOver,
            AgentState::Finished => AgentUse::Finished,
            AgentState::Working => AgentUse::Working {
                quiet_for: self.last_call.elapsed(),
                calling,
            },
        }
    }
}

/// The agent wants into one of the person's spaces that asks first.
struct Asking {
    /// Which space, by id, to take the question back if the space closes.
    space_id: u64,
    /// The space's name, and why the agent wants in, in its own words.
    space: SharedString,
    reason: SharedString,
    answer: Option<futures::channel::oneshot::Sender<Grant>>,
    /// When the card came up. Until it has been up a moment, a press on a
    /// button that lets the agent in is taken for one meant for whatever
    /// was there before, and does nothing (`meeting::allow_is_ready`).
    seen: Instant,
}

/// What the person says to an agent that wants into a space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant {
    Once,
    Always,
    No,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AgentState {
    /// Connected, and free to act.
    Working,
    /// The person has taken the window over, with the button or Esc, and is
    /// using it. Every call is told so until they hand it back.
    TakenOver,
    /// It has disconnected. The window stays, to be looked at.
    Finished,
}

/// The agent's cursor over its page, in the page's own points.
#[derive(Clone, Copy)]
struct Cursor {
    from: (f32, f32),
    to: (f32, f32),
    /// Counts its moves, so each is an animation of its own.
    moves: u64,
    /// Whether it clicks where it lands, and so leaves a ring there.
    clicks: bool,
}

/// A tab as an agent is told of it.
pub struct AgentTab {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub loading: bool,
    pub showing: bool,
}

/// Where an agent asked a tab to go.
pub enum Go<'a> {
    To(&'a str),
    Back,
    Forward,
    Reload,
}

/// Result of checking whether a live space in a window can be claimed by an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SpaceClaimCheck {
    Claimable { id: u64, name: String },
    Busy { name: String },
    NotFound,
}

impl SpaceClaimCheck {
    /// Converts into `Ok(Some((id, name)))` when claimable, `Err(name)` when busy,
    /// or `Ok(None)` when not found.
    pub(crate) fn into_claim_result(self) -> Result<Option<(u64, String)>, String> {
        match self {
            Self::Claimable { id, name } => Ok(Some((id, name))),
            Self::Busy { name } => Err(name),
            Self::NotFound => Ok(None),
        }
    }
}

/// Checks whether any non-task space in `spaces` matches `wanted` (by numeric ID
/// or trimmed case-insensitive name) and is claimable by `caller_connection`.
pub(super) fn check_switch_space_candidate<'a>(
    spaces: impl IntoIterator<Item = (u64, &'a str, bool, Option<u64>)>,
    wanted: &str,
    caller_connection: u64,
) -> SpaceClaimCheck {
    let filter = wanted.trim();
    if filter.is_empty() {
        return SpaceClaimCheck::NotFound;
    }
    let parsed_id = filter.parse::<u64>().ok();
    let mut busy_name: Option<String> = None;
    for (id, name, created_for_task, owner_connection) in spaces {
        if created_for_task {
            continue;
        }
        if parsed_id != Some(id) && !name.trim().eq_ignore_ascii_case(filter) {
            continue;
        }
        if space_is_claimable_by(owner_connection, Some(caller_connection)) {
            return SpaceClaimCheck::Claimable {
                id,
                name: name.to_string(),
            };
        }
        if busy_name.is_none() {
            busy_name = Some(name.to_string());
        }
    }
    match busy_name {
        Some(name) => SpaceClaimCheck::Busy { name },
        None => SpaceClaimCheck::NotFound,
    }
}

/// Only unnamed ephemeral task spaces should be auto-named from a URL host.
pub(super) fn should_auto_name_space(created_for_task: bool, current_name: &str) -> bool {
    created_for_task && current_name.trim().is_empty()
}

/// Whether a space is persisted to disk (never in private or agent-only windows).
pub(super) fn space_is_persisted(is_private: bool, is_agent: bool, should_persist: bool) -> bool {
    !is_private && !is_agent && should_persist
}

/// Whether a space with `owner_connection` can be claimed by `caller_connection`.
pub(super) fn space_is_claimable_by(
    owner_connection: Option<u64>,
    caller_connection: Option<u64>,
) -> bool {
    owner_connection.is_none() || owner_connection == caller_connection
}

/// Whether `tab_id` is present in `tabs`.
pub(super) fn space_contains_tab(tabs: impl IntoIterator<Item = u64>, tab_id: u64) -> bool {
    tabs.into_iter().any(|id| id == tab_id)
}

/// How a newly delivered agent Space should be presented to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeliverPresent {
    #[default]
    Notify,
    Switch,
    Silent,
}

/// Delivery options when finishing an agent-controlled Space without destroying it.
#[derive(Debug, Clone, Default)]
pub struct DeliverOptions {
    pub name: Option<String>,
    pub present: DeliverPresent,
}

impl BrowserWindow {
    /// Whether this is a dedicated agent window (not a borrowed human window).
    pub(crate) fn is_agent(&self) -> bool {
        self.links
            .agent
            .as_ref()
            .is_some_and(AgentMark::is_dedicated)
    }

    /// Whether an agent is attached to this window (dedicated or borrowed).
    pub(crate) fn has_agent(&self) -> bool {
        self.links.agent.is_some()
    }

    /// Whether an agent is currently borrowing this human window.
    pub(crate) fn is_borrowed_by_agent(&self) -> bool {
        self.links
            .agent
            .as_ref()
            .is_some_and(AgentMark::is_borrowed)
    }

    /// Whether this window has a non-task space matching `wanted` (by numeric ID
    /// or trimmed case-insensitive name) and whether `caller_connection` can claim it.
    pub(crate) fn check_switch_space_target(
        &self,
        wanted: &str,
        caller_connection: u64,
    ) -> SpaceClaimCheck {
        if self.is_opening() || self.is_agent() || self.is_borrowed_by_agent() {
            return SpaceClaimCheck::NotFound;
        }
        check_switch_space_candidate(
            self.spaces.iter().map(|space| {
                (
                    space.id,
                    space.name.as_str(),
                    space.control.as_ref().is_some_and(|c| c.created_for_task),
                    space.control.as_ref().map(|c| c.connection),
                )
            }),
            wanted,
            caller_connection,
        )
    }

    /// Whether this window has a claimable space matching `space_filter` (by
    /// space ID or case-insensitive name), or an uncontrolled default space
    /// when `space_filter` is `None`.
    pub(crate) fn can_claim_space(
        &self,
        space_filter: Option<&str>,
        caller_connection: Option<u64>,
    ) -> Option<(u64, String)> {
        if self.is_opening() || self.is_agent() || self.is_borrowed_by_agent() {
            return None;
        }
        let is_claimable = |space: &Space| {
            space_is_claimable_by(
                space.control.as_ref().map(|c| c.connection),
                caller_connection,
            )
        };
        if let Some(filter) = space_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let parsed_id = filter.parse::<u64>().ok();
            return self
                .spaces
                .iter()
                .find(|space| {
                    is_claimable(space)
                        && (parsed_id == Some(space.id) || space.name.eq_ignore_ascii_case(filter))
                })
                .map(|space| (space.id, space.name.clone()));
        }
        if let Some(current) = self.spaces.get(self.current) {
            if is_claimable(current) {
                return Some((current.id, current.name.clone()));
            }
        }
        if let Some(last_id) = self.last_user_space {
            if let Some(space) = self
                .spaces
                .iter()
                .find(|space| space.id == last_id && is_claimable(space))
            {
                return Some((space.id, space.name.clone()));
            }
        }
        self.spaces
            .iter()
            .find(|space| is_claimable(space))
            .map(|space| (space.id, space.name.clone()))
    }

    /// Whether `space_id` contains `tab_id` (in favorites or regular tabs),
    /// regardless of whether the space is currently agent-controlled.
    pub(crate) fn space_has_tab(&self, space_id: u64, tab_id: u64) -> bool {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .is_some_and(|space| {
                space_contains_tab(
                    space.favorites.iter().chain(&space.tabs).map(|t| t.id),
                    tab_id,
                )
            })
    }

    /// The active `AgentMark` for the currently viewed space (either this
    /// space's `SpaceControl` or the window-level fallback `links.agent`).
    pub(super) fn active_space_agent(&self) -> Option<&AgentMark> {
        self.spaces
            .get(self.current)
            .and_then(|space| space.control.as_ref().map(|control| &control.mark))
            .or(self.links.agent.as_ref())
    }

    fn active_space_agent_mut(&mut self) -> Option<&mut AgentMark> {
        if self
            .spaces
            .get(self.current)
            .is_some_and(|space| space.control.is_some())
        {
            return self.spaces[self.current]
                .control
                .as_mut()
                .map(|control| &mut control.mark);
        }
        self.links.agent.as_mut()
    }

    /// Whether the currently viewed space has an attached agent.
    pub(super) fn current_space_has_agent(&self) -> bool {
        self.active_space_agent().is_some()
    }

    /// Subtle aurora (or amber if any controlled space needs user attention)
    /// indicator color for the top toolbar's Spaces Overview button.
    pub(super) fn toolbar_agent_indicator(&self) -> Option<u32> {
        let mut any = false;
        let mut needs_attention = false;
        for space in &self.spaces {
            if let Some(control) = space.control.as_ref() {
                any = true;
                if control.needs_attention() {
                    needs_attention = true;
                }
            }
        }
        if !any {
            return None;
        }
        Some(if needs_attention {
            AGENT_WAIT
        } else {
            AGENT_AURORA_A
        })
    }

    /// Whether a space with `space_id` exists in this window and is currently
    /// controlled by an agent.
    pub(crate) fn has_controlled_space(&self, space_id: u64) -> bool {
        self.space_index_of(space_id).is_some()
    }

    /// An agent's call on `space_id` started or ended.
    pub(crate) fn note_agent_call(&mut self, space_id: u64) {
        if let Some(idx) = self.space_index_of(space_id) {
            if let Some(control) = self.spaces[idx].control.as_mut() {
                control.last_call = Instant::now();
            }
        }
    }

    /// Whether `tab_id` was opened by an agent (`TabOrigin::Agent`).
    #[allow(dead_code)]
    pub(crate) fn is_agent_owned_tab(&self, space_id: Option<u64>, tab_id: u64) -> bool {
        match space_id {
            Some(sid) => self
                .spaces
                .iter()
                .find(|space| space.id == sid)
                .and_then(|space| space.tabs.iter().find(|tab| tab.id == tab_id))
                .is_some_and(|tab| tab.origin == TabOrigin::Agent),
            None => self
                .all_tabs()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| tab.origin == TabOrigin::Agent),
        }
    }

    /// Marks `tab_id` as opened by an agent (`TabOrigin::Agent`).
    pub(crate) fn mark_tab_agent_origin(&mut self, tab_id: u64) {
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.origin = TabOrigin::Agent;
        }
    }

    /// Summary of all spaces in this window: `(id, name, ownership, tab_count, created_for_task)`.
    pub(crate) fn all_spaces_info(&self) -> Vec<(u64, String, SpaceOwnership, usize, bool)> {
        self.spaces
            .iter()
            .map(|space| {
                let created_for_task = space
                    .control
                    .as_ref()
                    .is_some_and(|control| control.created_for_task);
                (
                    space.id,
                    space.name.clone(),
                    space.ownership(),
                    space.tabs.len() + space.favorites.len(),
                    created_for_task,
                )
            })
            .collect()
    }

    fn space_index_of(&self, space_id: u64) -> Option<usize> {
        self.spaces
            .iter()
            .position(|space| space.id == space_id && space.is_agent_controlled())
    }

    fn agent_mark_for(&self, space_id: Option<u64>) -> Option<&AgentMark> {
        match space_id {
            Some(id) => self
                .space_index_of(id)
                .and_then(|idx| self.spaces[idx].control.as_ref().map(|c| &c.mark)),
            None => self.links.agent.as_ref(),
        }
    }

    fn agent_mark_for_mut(&mut self, space_id: Option<u64>) -> Option<&mut AgentMark> {
        match space_id {
            Some(id) => {
                let idx = self.space_index_of(id)?;
                self.spaces[idx].control.as_mut().map(|c| &mut c.mark)
            }
            None => self.links.agent.as_mut(),
        }
    }

    /// Any pending space-access prompt in this window, across all controlled
    /// Spaces and `links.agent`. Returns `(owning_space_id, mark, asking)`.
    fn any_agent_asking(&self) -> Option<(Option<u64>, &AgentMark, &Asking)> {
        if let Some(mark) = self.links.agent.as_ref() {
            if let Some(asking) = mark.asking.as_ref() {
                return Some((None, mark, asking));
            }
        }
        for space in &self.spaces {
            if let Some(control) = space.control.as_ref() {
                if let Some(asking) = control.mark.asking.as_ref() {
                    return Some((Some(space.id), &control.mark, asking));
                }
            }
        }
        None
    }

    /// Creates a new task `Space` inside this `BrowserWindow` without switching
    /// the user's currently viewed Space. Defaults to `AgentProfileMode::Ephemeral`
    /// (fresh per-space `EphemeralStore` so sessions never leak cookies/storage)
    /// unless `"persistent"` / `"agents"` / `"isolated"` / `"main"` or a named
    /// profile is requested; uses natural naming without any `"Agent · "` prefix.
    pub(crate) fn create_task_space(
        &mut self,
        connection: u64,
        agent_name: String,
        space_name: Option<String>,
        profile: Option<String>,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = crate::prefs::new_space_id();
        let display_name = space_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let (profile_mode, resolved_profile) = resolve_task_profile_arg(profile);
        let ephemeral_store = match profile_mode {
            AgentProfileMode::Ephemeral => gpui_cef::EphemeralStore::new(),
            AgentProfileMode::Persistent | AgentProfileMode::CloneSpace(_) => None,
        };
        let mark = AgentMark::new(agent_name, false, next_arrow_color());
        self.spaces.push(Space {
            id,
            name: display_name,
            icon: "rocket".into(),
            theme: SpaceTheme {
                colors: vec![ThemeColor {
                    hue: 0.,
                    saturation: 0.,
                }],
                intensity: 0.,
                grain: false,
            },
            tabs: Vec::new(),
            favorites: Vec::new(),
            last_active: None,
            pins_collapsed: false,
            folders: Vec::new(),
            profile: resolved_profile.clone(),
            control: Some(SpaceControl {
                connection,
                last_call: Instant::now(),
                created_for_task: true,
                mark,
                active_tab: None,
                bound_space: None,
                stashed_tabs: HashMap::new(),
                profile_mode,
                ephemeral_store,
                temp_profile_dir: None,
                default_profile: resolved_profile,
                allowed_domains: None,
            }),
            delivered_unread: false,
        });
        cx.notify();
        id
    }

    /// Returns the per-space `EphemeralStore` for `tab_id` when it belongs to
    /// an ephemeral agent space that is not currently bound to a user space.
    pub(super) fn agent_ephemeral_store_for_tab(
        &self,
        tab_id: u64,
    ) -> Option<gpui_cef::EphemeralStore> {
        let (space_idx, _) = self.find_tab(tab_id)?;
        let control = self.spaces.get(space_idx)?.control.as_ref()?;
        if control.bound_space.is_none() && control.profile_mode == AgentProfileMode::Ephemeral {
            control.ephemeral_store.clone()
        } else {
            None
        }
    }

    /// Reconfigures the profile isolation mode (`Ephemeral`, `Persistent`, or
    /// `CloneSpace(source_space_id)`) of an agent-controlled space.
    pub(crate) fn agent_set_space_profile_mode(
        &mut self,
        space_id: u64,
        mode: AgentProfileMode,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(idx) = self.space_index_of(space_id) else {
            return Err(format!("Agent space {space_id} not found"));
        };
        if !self.spaces[idx]
            .control
            .as_ref()
            .is_some_and(|c| c.created_for_task)
        {
            return Err("Cannot change profile_mode on an existing user space.".to_string());
        }
        // `open` passes the mode on every call: applying it again would give
        // new tabs a fresh cookie store (splitting the space's sign-ins) or
        // copy the source profile all over again.
        if self.spaces[idx].control.as_ref().is_some_and(|control| {
            profile_mode_in_place(
                &control.profile_mode,
                control.default_profile.as_deref(),
                &mode,
            )
        }) {
            return Ok(());
        }

        let (ephemeral_store, default_profile, temp_profile_dir) = match &mode {
            AgentProfileMode::Ephemeral => (gpui_cef::EphemeralStore::new(), None, None),
            AgentProfileMode::Persistent => (None, Some(profiles::AGENTS.into()), None),
            AgentProfileMode::CloneSpace(source_space_id) => {
                let source_profile = self
                    .spaces
                    .iter()
                    .find(|s| s.id == *source_space_id)
                    .map(|s| s.profile.clone())
                    .or_else(|| {
                        crate::prefs::spaces()
                            .0
                            .into_iter()
                            .find(|s| s.id == *source_space_id)
                            .map(|s| s.profile)
                    })
                    .ok_or_else(|| format!("Source space {source_space_id} not found"))?;
                let source_dir = match source_profile.as_deref() {
                    Some(name) => profiles::folder(name),
                    None => crate::prefs::profile_dir(),
                }
                .ok_or_else(|| "Profile directory unavailable".to_string())?;
                let clone_name = profiles::new_clone_profile_name(space_id);
                let dest_dir = profiles::folder(&clone_name)
                    .ok_or_else(|| "Profile directory unavailable".to_string())?;
                profiles::copy_profile_session_files(&source_dir, &dest_dir)
                    .map_err(|err| format!("Failed to clone profile: {err}"))?;
                (None, Some(clone_name), Some(dest_dir))
            }
        };

        let bound_to_user = self.spaces[idx]
            .control
            .as_ref()
            .is_some_and(|c| c.bound_space.is_some());
        if let Some(control) = self.spaces[idx].control.as_mut() {
            if let Some(old_dir) = control.temp_profile_dir.take() {
                std::fs::remove_dir_all(&old_dir).ok();
            }
            control.profile_mode = mode;
            control.ephemeral_store = ephemeral_store;
            control.temp_profile_dir = temp_profile_dir;
            control.default_profile = default_profile.clone();
        }
        if !bound_to_user {
            self.spaces[idx].profile = default_profile;
        }
        cx.notify();
        Ok(())
    }

    /// Detaches the active agent connection from a persistent task space while
    /// keeping the Space and all of its tabs alive for later reclaim.
    pub(crate) fn agent_detach_task_space(&mut self, space_id: u64, cx: &mut Context<Self>) {
        let Some(idx) = self.space_index_of(space_id) else {
            return;
        };
        if let Some(control) = self.spaces[idx].control.as_mut() {
            control.connection = 0;
            control.mark.cursor = None;
            control.mark.driving.set(false);
            if let Some(answer) = control
                .mark
                .asking
                .take()
                .and_then(|mut asking| asking.answer.take())
            {
                answer.send(Grant::No).ok();
            }
            cx.notify();
        }
    }

    /// Reclaims an existing agent-controlled task space for a new connection,
    /// preserving any explicit user pause (`TakenOver`).
    pub(crate) fn agent_reclaim_task_space(
        &mut self,
        space_id: u64,
        new_connection: u64,
        agent_name: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(idx) = self.space_index_of(space_id) else {
            return false;
        };
        let Some(control) = self.spaces[idx].control.as_mut() else {
            return false;
        };
        control.connection = new_connection;
        control.mark.name = agent_name.into();
        if control.mark.state != AgentState::TakenOver {
            control.mark.set_state(AgentState::Working);
        }
        cx.notify();
        true
    }

    /// Returns the IDs of all active tabs in the agent's space (for fast
    /// before/after popup diffing).
    pub(crate) fn agent_tab_ids(&self, space_id: Option<u64>) -> Vec<u64> {
        match space_id {
            Some(sid) => self
                .space_index_of(sid)
                .map(|idx| {
                    let space = &self.spaces[idx];
                    space
                        .favorites
                        .iter()
                        .chain(&space.tabs)
                        .map(|t| t.id)
                        .collect()
                })
                .unwrap_or_default(),
            None => self.tabs().iter().map(|t| t.id).collect(),
        }
    }

    /// Claims an existing user space for an agent connection (attaching
    /// `SpaceControl` with `created_for_task: false` and `mark.borrowed = true`).
    pub(crate) fn claim_space(
        &mut self,
        space_id: u64,
        connection: u64,
        agent_name: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(idx) = self.spaces.iter().position(|space| space.id == space_id) else {
            return false;
        };
        if let Some(existing) = self.spaces[idx].control.as_ref() {
            if existing.connection != connection {
                return false;
            }
        }
        let active_tab = if self.space().id == space_id {
            self.active
        } else {
            self.spaces[idx].last_active
        };
        let color = self.spaces[idx]
            .control
            .as_ref()
            .map(|c| c.mark.color)
            .unwrap_or_else(next_arrow_color);
        let default_profile = self.spaces[idx].profile.clone();
        self.spaces[idx].control = Some(SpaceControl {
            connection,
            last_call: Instant::now(),
            created_for_task: false,
            mark: AgentMark::new(agent_name, true, color),
            active_tab,
            bound_space: None,
            stashed_tabs: HashMap::new(),
            profile_mode: AgentProfileMode::Persistent,
            ephemeral_store: None,
            temp_profile_dir: None,
            default_profile,
            allowed_domains: None,
        });
        cx.notify();
        true
    }

    /// Prompts the user inline to allow `agent_name` to claim `space_id`.
    /// Attaches a pending `SpaceControl` in `TakenOver` state with `asking: Some(...)`;
    /// if declined via `agent_is_told_for`, `space.control` is cleared back to `None`.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn ask_claim_space(
        &mut self,
        space_id: u64,
        connection: u64,
        agent_name: String,
        space_name: String,
        reason: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<Grant>> {
        let idx = self.spaces.iter().position(|space| space.id == space_id)?;
        if self.spaces[idx].control.is_some() {
            return None;
        }
        if !crate::settings::current().agents_quiet {
            crate::window_chrome::show_in_front_quietly(window, cx);
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        let active_tab = if self.space().id == space_id {
            self.active
        } else {
            self.spaces[idx].last_active
        };
        let default_profile = self.spaces[idx].profile.clone();
        self.spaces[idx].control = Some(SpaceControl {
            connection,
            last_call: Instant::now(),
            created_for_task: false,
            mark: AgentMark {
                state: AgentState::TakenOver,
                asking: Some(Asking {
                    space_id,
                    space: space_name.into(),
                    reason: reason.into(),
                    answer: Some(tx),
                    seen: Instant::now(),
                }),
                driving: Rc::new(Cell::new(false)),
                ..AgentMark::new(agent_name, true, next_arrow_color())
            },
            active_tab,
            bound_space: None,
            stashed_tabs: HashMap::new(),
            profile_mode: AgentProfileMode::Persistent,
            ephemeral_store: None,
            temp_profile_dir: None,
            default_profile,
            allowed_domains: None,
        });
        cx.notify();
        Some(rx)
    }

    /// Finishes agent control over `space_id` with default delivery options.
    pub(crate) fn finish_agent_space(
        &mut self,
        space_id: u64,
        keep: Keep,
        notify_agent_closed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FinishOutcome {
        self.finish_agent_space_with_options(
            space_id,
            keep,
            DeliverOptions::default(),
            notify_agent_closed,
            window,
            cx,
        )
    }

    /// Finishes agent control over `space_id`.
    /// - Closes and CDP-evicts unkept `TabOrigin::Agent` tabs + stashed tabs.
    /// - Never closes `TabOrigin::User` tabs, pinned tabs, or favorites.
    /// - Promotes kept `TabOrigin::Agent` tabs to `TabOrigin::User`.
    /// - Destroys the space only when `created_for_task && space.tabs.is_empty() && space.favorites.is_empty()`.
    /// - Otherwise clears `space.control = None`, applies optional delivery `name`/`present`, and persists via `save_spaces`.
    pub(crate) fn finish_agent_space_with_options(
        &mut self,
        space_id: u64,
        keep: Keep,
        deliver: DeliverOptions,
        notify_agent_closed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FinishOutcome {
        let Some(idx) = self.space_index_of(space_id) else {
            return FinishOutcome {
                destroyed: false,
                closed_tabs: Vec::new(),
                kept_tabs: Vec::new(),
            };
        };

        let mut control = self.spaces[idx]
            .control
            .take()
            .expect("space_index_of checked control.is_some()");
        let connection = control.connection;
        let created_for_task = control.created_for_task;
        // No agent drives what stays: its pages go wherever the person goes.
        control.mark.driving.set(false);

        if let Some(mut overlay) = control.mark.overlay.take() {
            overlay.detach();
        }
        if let Some(answer) = control
            .mark
            .asking
            .take()
            .and_then(|mut asking| asking.answer.take())
        {
            answer.send(Grant::No).ok();
        }

        let mut tabs_to_drop: Vec<Tab> = Vec::new();
        let mut closed_tabs: Vec<u64> = Vec::new();
        let mut kept_tabs: Vec<u64> = Vec::new();

        for (_, (mut stashed, _)) in control.stashed_tabs.drain() {
            for tab in stashed.drain(..) {
                closed_tabs.push(tab.id);
                tabs_to_drop.push(tab);
            }
        }

        let existing_tabs = std::mem::take(&mut self.spaces[idx].tabs);
        let mut surviving_tabs = Vec::with_capacity(existing_tabs.len());
        for mut tab in existing_tabs {
            let protected = tab.origin == TabOrigin::User || tab.pinned;
            let keep_agent_tab = match &keep {
                Keep::None => false,
                Keep::All => true,
                Keep::Tabs(ids) => ids.contains(&tab.id),
            };
            if protected || keep_agent_tab {
                tab.origin = TabOrigin::User;
                kept_tabs.push(tab.id);
                surviving_tabs.push(tab);
            } else {
                closed_tabs.push(tab.id);
                tabs_to_drop.push(tab);
            }
        }
        self.spaces[idx].tabs = surviving_tabs;

        // What stays is the person's now: the agent lets go of its pages too.
        let space = &self.spaces[idx];
        for tab in space.tabs.iter().chain(&space.favorites) {
            release_agent_hold(tab, true, cx);
            if let Some(webview) = &tab.webview {
                webview.read(cx).set_navigation_filter(None);
            }
        }
        self.discard_agent_tabs(tabs_to_drop, cx);

        let should_destroy = created_for_task
            && self.spaces[idx].tabs.is_empty()
            && self.spaces[idx].favorites.is_empty()
            && self.spaces[idx].folders.is_empty();

        if should_destroy {
            if idx == self.current {
                let target = self
                    .last_user_space
                    .and_then(|last| {
                        self.spaces.iter().position(|space| {
                            space.id == last && space.id != space_id && !space.is_agent_controlled()
                        })
                    })
                    .or_else(|| {
                        self.spaces
                            .iter()
                            .position(|space| space.id != space_id && !space.is_agent_controlled())
                    })
                    .or_else(|| {
                        (self.spaces.len() > 1).then_some(if idx > 0 { idx - 1 } else { 1 })
                    });
                if let Some(target) = target {
                    self.enter_space(target, None, window, cx);
                } else {
                    self.active = None;
                }
            }
            if let Some(remove_idx) = self.spaces.iter().position(|space| space.id == space_id) {
                self.spaces.remove(remove_idx);
                if self.current > remove_idx {
                    self.current -= 1;
                } else if self.current >= self.spaces.len() && !self.spaces.is_empty() {
                    self.current = self.spaces.len() - 1;
                }
            }
            self.remove_space_preview(space_id, cx);
            if notify_agent_closed {
                cx.defer(move |cx| crate::agent::on_agent_space_closed(connection, cx));
            }
            cx.notify();
            return FinishOutcome {
                destroyed: true,
                closed_tabs,
                kept_tabs,
            };
        }

        if self.spaces[idx]
            .profile
            .as_deref()
            .is_some_and(profiles::is_agent_clone)
        {
            self.spaces[idx].profile = None;
        }
        if created_for_task {
            if let Some(custom_name) = deliver
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.spaces[idx].name = custom_name.to_string();
            }
        }
        if should_auto_name_space(created_for_task, &self.spaces[idx].name) {
            let fallback = self.spaces[idx]
                .tabs
                .first()
                .map(|tab| crate::url::display_host(&tab.url(cx)))
                .filter(|host| !host.is_empty())
                .unwrap_or_else(|| format!("Space {}", idx + 1));
            self.spaces[idx].name = fallback;
        }
        if let Some(last_active) = self.spaces[idx].last_active {
            let still_present = self.spaces[idx]
                .tabs
                .iter()
                .chain(&self.spaces[idx].favorites)
                .any(|tab| tab.id == last_active);
            if !still_present {
                self.spaces[idx].last_active = self.spaces[idx].tabs.last().map(|t| t.id);
            }
        }
        if self.current == idx && self.active.is_none() {
            self.close_find(window, cx);
            if let Some(next) = self.spaces[idx].last_active {
                self.activate(next, window, cx);
            }
        }
        if created_for_task {
            match deliver.present {
                DeliverPresent::Notify => {
                    if self.current != idx {
                        self.spaces[idx].delivered_unread = true;
                    }
                }
                DeliverPresent::Switch => {
                    self.spaces[idx].delivered_unread = false;
                    self.enter_space(idx, None, window, cx);
                    crate::window_chrome::show_in_front_quietly(window, cx);
                }
                DeliverPresent::Silent => {
                    self.spaces[idx].delivered_unread = false;
                }
            }
        }
        self.save_spaces(cx);
        if notify_agent_closed {
            cx.defer(move |cx| crate::agent::on_agent_space_closed(connection, cx));
        }
        cx.notify();
        FinishOutcome {
            destroyed: false,
            closed_tabs,
            kept_tabs,
        }
    }

    /// Status `(has_agent, is_paused)` for `space_id` (`Some` = controlled
    /// Space; `None` = window-level fallback agent window).
    /// Returns `None` if the controlled Space no longer exists.
    pub(crate) fn agent_status_for(&self, space_id: Option<u64>) -> Option<(bool, bool)> {
        match space_id {
            Some(id) => {
                let idx = self.space_index_of(id)?;
                let mark = &self.spaces[idx].control.as_ref()?.mark;
                Some((true, mark.state == AgentState::TakenOver))
            }
            None => Some((
                self.has_agent(),
                self.links
                    .agent
                    .as_ref()
                    .is_some_and(|agent| agent.state == AgentState::TakenOver),
            )),
        }
    }

    /// Returns the ID of the currently viewed space in this window.
    pub(crate) fn current_space_id(&self) -> u64 {
        self.space().id
    }

    /// Whether this window is a normal user window (not opening or dedicated agent).
    pub(crate) fn is_normal_human_window(&self) -> bool {
        !self.is_opening() && !self.is_agent()
    }

    /// Whether the active tab's webview in this window is rendered natively
    /// (windowed NSView) rather than offscreen (OSR).
    pub(crate) fn agent_window_is_windowed(&self, cx: &Context<Self>) -> bool {
        match self.active_webview() {
            Some(webview) => webview.read(cx).is_windowed(),
            None => !self.is_agent(),
        }
    }

    /// Nothing of the person's shows in an agent's window: one space, with
    /// no pins and no favorites, in a color of its own.
    pub(super) fn become_agents(&mut self, name: String) {
        // No sidebar: the window is the agent's, and the strip over its
        // page says all there is to say.
        self.show_sidebar = false;
        self.links.agent = Some(AgentMark::new(name, false, next_arrow_color()));
        self.spaces = vec![Space {
            id: crate::prefs::new_space_id(),
            name: "Agents".into(),
            icon: "rocket".into(),
            // No color of its own: the plainest a space can be.
            theme: SpaceTheme {
                colors: vec![ThemeColor {
                    hue: 0.,
                    saturation: 0.,
                }],
                intensity: 0.,
                grain: false,
            },
            tabs: Vec::new(),
            favorites: Vec::new(),
            last_active: None,
            pins_collapsed: false,
            folders: Vec::new(),
            profile: Some(profiles::AGENTS.into()),
            control: None,
            delivered_unread: false,
        }];
        self.current = 0;
    }

    /// Opens `url` for the agent, in a new tab or in the one showing, and
    /// says which tab that is.
    pub(crate) fn agent_open(
        &mut self,
        space_id: Option<u64>,
        url: &str,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let Some(sid) = space_id else {
            if let (false, Some(id)) = (new_tab, self.active) {
                self.agent_go(None, id, Go::To(url), window, cx);
                return Some(id);
            }
            let id = self.add_tab(url.to_string(), String::new(), "world", false);
            self.mark_tab_agent_origin(id);
            self.activate(id, window, cx);
            self.agent_cursor_goes(None);
            return Some(id);
        };
        let idx = self.space_index_of(sid)?;
        let created_for_task = self.spaces[idx]
            .control
            .as_ref()
            .is_some_and(|c| c.created_for_task);
        if should_auto_name_space(created_for_task, &self.spaces[idx].name) {
            let host = crate::url::display_host(url);
            self.spaces[idx].name = if host.is_empty() {
                "New Space".to_string()
            } else {
                host
            };
        }
        if !new_tab {
            let current_tab = self.spaces[idx]
                .control
                .as_ref()
                .and_then(|c| c.active_tab)
                .or_else(|| self.spaces[idx].tabs.first().map(|t| t.id));
            if let Some(id) = current_tab {
                self.agent_go(Some(sid), id, Go::To(url), window, cx);
                return Some(id);
            }
        }
        let id = self.add_tab_in(idx, url.to_string(), String::new(), "world", false);
        self.mark_tab_agent_origin(id);
        if let Some(control) = self.spaces[idx].control.as_mut() {
            control.active_tab = Some(id);
            control.mark.cursor = None;
        }
        self.spaces[idx].last_active = Some(id);
        self.load_osr_tab_when_ready(id, window, cx);
        if self.should_follow_agent_tab(idx, window) {
            self.activate(id, window, cx);
        } else {
            cx.notify();
        }
        Some(id)
    }

    /// Holds the agent's own tabs in `space_id` to `allowed` (`None` lets
    /// them go anywhere): a main frame going elsewhere is stopped, whether a
    /// link, a script or a redirect sends it, and so is a popup, while the
    /// agent drives. Tabs made later take the filter as their page is built
    /// ([`Self::agent_nav_filter_for_tab`]), and popups from their opener.
    /// The person's own tabs in a space the agent took over are not held.
    /// A fallback agent window (`space_id` `None`) is not held either: the
    /// agent's calls are still checked.
    pub(crate) fn agent_hold_to_domains(
        &mut self,
        space_id: Option<u64>,
        allowed: Option<&DomainAllowlist>,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = space_id.and_then(|sid| self.space_index_of(sid)) else {
            return;
        };
        let space = &mut self.spaces[idx];
        let Some(control) = space.control.as_mut() else {
            return;
        };
        let unchanged = match (&control.allowed_domains, allowed) {
            (None, None) => true,
            (Some((held, _)), Some(allowed)) => held == allowed,
            _ => false,
        };
        if !unchanged {
            control.allowed_domains = allowed.map(|allowed| {
                let driving = Rc::clone(&control.mark.driving);
                let domains = allowed.clone();
                let filter: NavigationFilter =
                    Rc::new(move |url: &str| !driving.get() || domains.allows(url));
                (allowed.clone(), filter)
            });
        }
        let filter = control
            .allowed_domains
            .as_ref()
            .map(|(_, filter)| Rc::clone(filter));
        for tab in &space.tabs {
            if tab.origin != TabOrigin::Agent {
                continue;
            }
            if let Some(webview) = &tab.webview {
                webview.read(cx).set_navigation_filter(filter.clone());
            }
        }
    }

    /// The navigation filter a page built for `tab_id` starts with: its
    /// agent's, if it is an agent's tab in a space held to `allowed_domains`.
    pub(super) fn agent_nav_filter_for_tab(&self, tab_id: u64) -> Option<NavigationFilter> {
        let (space_idx, tab_idx) = self.find_tab(tab_id)?;
        let space = self.spaces.get(space_idx)?;
        if space.tabs.get(tab_idx)?.origin != TabOrigin::Agent {
            return None;
        }
        let (_, filter) = space.control.as_ref()?.allowed_domains.as_ref()?;
        Some(Rc::clone(filter))
    }

    fn tab_to_agent_tab(tab: &Tab, showing_id: Option<u64>, cx: &App) -> AgentTab {
        AgentTab {
            id: tab.id,
            title: tab.title(cx),
            url: tab.url(cx),
            loading: tab
                .webview
                .as_ref()
                .is_some_and(|page| page.read(cx).is_loading()),
            showing: showing_id == Some(tab.id),
        }
    }

    /// All tabs in `space_id` (favorites + regular tabs), regardless of whether
    /// the space is currently agent-controlled.
    pub(crate) fn space_tabs(&self, space_id: u64, cx: &Context<Self>) -> Vec<AgentTab> {
        let Some(idx) = self.spaces.iter().position(|space| space.id == space_id) else {
            return Vec::new();
        };
        let space = &self.spaces[idx];
        let showing_id = if self.current == idx {
            self.active
        } else {
            space
                .control
                .as_ref()
                .and_then(|c| c.active_tab)
                .or(space.last_active)
        };
        space
            .favorites
            .iter()
            .chain(&space.tabs)
            .map(|tab| Self::tab_to_agent_tab(tab, showing_id, cx))
            .collect()
    }

    /// The agent's tabs, in sidebar order.
    pub(crate) fn agent_tabs(&self, space_id: Option<u64>, cx: &Context<Self>) -> Vec<AgentTab> {
        match space_id {
            Some(sid) => {
                let Some(idx) = self.space_index_of(sid) else {
                    return Vec::new();
                };
                let space = &self.spaces[idx];
                let showing_id = space.control.as_ref().and_then(|c| c.active_tab);
                space
                    .favorites
                    .iter()
                    .chain(&space.tabs)
                    .map(|tab| Self::tab_to_agent_tab(tab, showing_id, cx))
                    .collect()
            }
            None => self
                .tabs()
                .iter()
                .map(|tab| Self::tab_to_agent_tab(tab, self.active, cx))
                .collect(),
        }
    }

    /// Lets go of a tab an agent's space no longer has: what the agent held
    /// on its page, and every place the window still names it. The tab, and
    /// with it its page, goes when the caller drops it.
    fn forget_closed_agent_tab(&mut self, tab: &Tab, cx: &App) {
        release_agent_hold(tab, false, cx);
        if let Some(webview) = &tab.webview {
            webview.read(cx).set_hidden(true);
        }
        self.recent.retain(|recent| *recent != tab.id);
        self.floated.remove(&tab.id);
        self.links.splits.leave(tab.id);
        self.links.opened_by.remove(&tab.id);
    }

    /// Closes tabs already taken out of an agent's space.
    fn discard_agent_tabs(&mut self, tabs: Vec<Tab>, cx: &App) {
        for tab in tabs {
            self.forget_closed_agent_tab(&tab, cx);
            if self.active == Some(tab.id) {
                self.active = None;
            }
        }
    }

    /// The tab an agent means: the one it named, or the one showing.
    pub(crate) fn agent_tab(&self, space_id: Option<u64>, tab: Option<u64>) -> Option<u64> {
        match space_id {
            Some(sid) => {
                let idx = self.space_index_of(sid)?;
                let space = &self.spaces[idx];
                let id = tab
                    .or_else(|| space.control.as_ref().and_then(|c| c.active_tab))
                    .or_else(|| {
                        space
                            .tabs
                            .first()
                            .or_else(|| space.favorites.first())
                            .map(|t| t.id)
                    })?;
                space_contains_tab(space.favorites.iter().chain(&space.tabs).map(|t| t.id), id)
                    .then_some(id)
            }
            None => {
                let id = tab.or(self.active)?;
                self.index_of(id).map(|_| id)
            }
        }
    }

    /// Returns the DevTools target id of `tab` if its webview is currently live.
    pub(crate) fn agent_tab_target(&self, tab: u64, cx: &App) -> Option<String> {
        self.all_tabs()
            .find(|t| t.id == tab)
            .and_then(|t| t.webview.as_ref())
            .and_then(|wv| wv.read(cx).target_id())
    }

    /// Where one of the agent's tabs is: what its tools check is on the web.
    pub(crate) fn agent_tab_address(
        &self,
        space_id: Option<u64>,
        tab: u64,
        cx: &Context<Self>,
    ) -> Option<String> {
        match space_id {
            Some(sid) => {
                let idx = self.space_index_of(sid)?;
                let space = &self.spaces[idx];
                space
                    .favorites
                    .iter()
                    .chain(&space.tabs)
                    .find(|t| t.id == tab)
                    .map(|t| t.url(cx))
            }
            None => {
                let index = self.index_of(tab)?;
                Some(self.tabs()[index].url(cx))
            }
        }
    }

    /// A tab's page, loading it first if it has gone to sleep.
    pub(crate) fn agent_page(
        &mut self,
        space_id: Option<u64>,
        tab: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Webview>> {
        let Some(sid) = space_id else {
            self.index_of(tab)?;
            if self.active != Some(tab) || self.page_of(tab).is_none() {
                self.activate(tab, window, cx);
                self.agent_cursor_goes(None);
            }
            return self.page_of(tab);
        };
        let idx = self.space_index_of(sid)?;
        if !space_contains_tab(
            self.spaces[idx]
                .favorites
                .iter()
                .chain(&self.spaces[idx].tabs)
                .map(|t| t.id),
            tab,
        ) {
            return None;
        }
        if let Some(control) = self.spaces[idx].control.as_mut() {
            if control.active_tab != Some(tab) {
                control.active_tab = Some(tab);
                control.mark.cursor = None;
            }
        }
        self.spaces[idx].last_active = Some(tab);
        if self.should_follow_agent_tab(idx, window) {
            if self.page_of(tab).is_none() {
                self.load_osr_tab_when_ready(tab, window, cx);
            }
            if self.active != Some(tab) || self.page_of(tab).is_none() {
                self.activate(tab, window, cx);
            }
            return self.page_of(tab);
        }
        if let Some(page) = self.page_of(tab) {
            return Some(page);
        }
        self.load_osr_tab_when_ready(tab, window, cx)
    }

    /// A tab's page without switching the active tab if its webview is already
    /// alive, enabling concurrent multi-tab agent work.
    pub(crate) fn agent_page_bg(
        &mut self,
        space_id: Option<u64>,
        tab: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Webview>> {
        let Some(sid) = space_id else {
            self.index_of(tab)?;
            if let Some(page) = self.page_of(tab) {
                return Some(page);
            }
            self.activate(tab, window, cx);
            self.agent_cursor_goes(None);
            return self.page_of(tab);
        };
        let idx = self.space_index_of(sid)?;
        if !space_contains_tab(
            self.spaces[idx]
                .favorites
                .iter()
                .chain(&self.spaces[idx].tabs)
                .map(|t| t.id),
            tab,
        ) {
            return None;
        }
        if let Some(page) = self.page_of(tab) {
            return Some(page);
        }
        self.load_osr_tab_when_ready(tab, window, cx)
    }

    pub(crate) fn agent_go(
        &mut self,
        space_id: Option<u64>,
        tab: u64,
        go: Go,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(page) = self.agent_page(space_id, tab, window, cx) else {
            return false;
        };
        self.agent_cursor_goes(space_id);
        let page = page.read(cx);
        match go {
            Go::To(url) => page.load_url(url),
            Go::Back => page.go_back(),
            Go::Forward => page.go_forward(),
            Go::Reload => page.reload(),
        }
        true
    }

    pub(crate) fn agent_close(
        &mut self,
        space_id: Option<u64>,
        tab: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(sid) = space_id else {
            if self.index_of(tab).is_none() {
                return false;
            }
            if let Some(closing) = self.all_tabs().find(|t| t.id == tab) {
                release_agent_hold(closing, false, cx);
            }
            self.remove_tab(tab, window, cx);
            self.agent_cursor_goes(None);
            return true;
        };
        let Some(idx) = self.space_index_of(sid) else {
            return false;
        };
        let Some(pos) = self.spaces[idx].tabs.iter().position(|t| t.id == tab) else {
            return false;
        };
        let removed = self.spaces[idx].tabs.remove(pos);
        self.forget_closed_agent_tab(&removed, cx);

        let next_tab = self.spaces[idx].tabs.last().map(|t| t.id);
        if let Some(control) = self.spaces[idx].control.as_mut() {
            if control.active_tab == Some(tab) {
                control.active_tab = next_tab;
            }
            control.mark.cursor = None;
        }
        if self.spaces[idx].last_active == Some(tab) {
            self.spaces[idx].last_active = next_tab;
        }
        if self.current == idx && self.active == Some(tab) {
            self.active = None;
            self.close_find(window, cx);
            if let Some(next) = next_tab {
                self.activate(next, window, cx);
            }
            self.sync_current_takeover_overlay(window, cx);
        }
        cx.notify();
        true
    }

    /// Cleanly closes all tabs across every space in this agent window, clears
    /// agent UI state, marks the agent finished, and removes the GPUI window.
    pub(crate) fn agent_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Avoid waking or activating sibling tabs as we tear down every tab.
        self.recent.clear();
        if let Some(webview) = self.active_webview() {
            webview.read(cx).set_hidden(true);
        }
        self.active = None;
        let closing: Vec<u64> = self
            .spaces
            .iter()
            .flat_map(|space| space.tabs.iter().chain(&space.favorites))
            .map(|tab| {
                release_agent_hold(tab, false, cx);
                tab.id
            })
            .collect();
        for tab in closing {
            self.remove_tab(tab, window, cx);
        }
        if let Some(agent) = &mut self.links.agent {
            agent.cursor = None;
            agent.asking = None;
            agent.set_state(AgentState::Finished);
            if let Some(mut overlay) = agent.overlay.take() {
                overlay.detach();
            }
        }
        window.remove_window();
    }

    /// Total number of open tabs belonging to this agent.
    pub(crate) fn agent_tab_count(&self, space_id: Option<u64>) -> usize {
        match space_id {
            Some(sid) => {
                let Some(idx) = self.space_index_of(sid) else {
                    return 0;
                };
                let space = &self.spaces[idx];
                let stashed: usize = space
                    .control
                    .as_ref()
                    .map(|c| c.stashed_tabs.values().map(|(tabs, _)| tabs.len()).sum())
                    .unwrap_or(0);
                space.tabs.len() + space.favorites.len() + stashed
            }
            None => self
                .spaces
                .iter()
                .map(|space| space.tabs.len() + space.favorites.len())
                .sum(),
        }
    }

    /// The space ID of a pending space-access prompt for this agent, if any.
    pub(crate) fn agent_asking_space_id(&self, space_id: Option<u64>) -> Option<u64> {
        self.agent_mark_for(space_id)?
            .asking
            .as_ref()
            .map(|asking| asking.space_id)
    }

    /// Dev-only helper: resolves a pending space-access prompt by sending
    /// `grant` directly through its `oneshot::Sender`.
    pub(crate) fn dev_answer_agent_ask(
        &mut self,
        space_id: Option<u64>,
        grant: Grant,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut asking) = self
            .agent_mark_for_mut(space_id)
            .and_then(|agent| agent.asking.take())
        else {
            return false;
        };
        let sent = asking
            .answer
            .take()
            .is_some_and(|answer| answer.send(grant).is_ok());
        cx.notify();
        sent
    }

    // The person's spaces

    /// Which of the person's spaces the agent is in: `None` in the Agents space.
    /// On a claimed user space or borrowed human window, returns that space's id and name.
    pub(crate) fn agent_space(&self, space_id: Option<u64>) -> Option<(u64, String)> {
        if let Some(sid) = space_id {
            let idx = self.space_index_of(sid)?;
            let space = &self.spaces[idx];
            let control = space.control.as_ref()?;
            if let Some(bound) = control.bound_space.as_ref() {
                return Some((bound.id, bound.name.clone()));
            }
            if !control.created_for_task {
                return Some((space.id, space.name.clone()));
            }
            return None;
        }
        if self.is_borrowed_by_agent() {
            return Some((self.space().id, self.space().name.clone()));
        }
        match self.current {
            0 => None,
            _ => Some((self.space().id, self.space().name.clone())),
        }
    }

    /// Detaches an agent from this borrowed human window without closing the
    /// window or any of its tabs. Any pending consent prompt is declined.
    pub(crate) fn agent_detach_borrowed(&mut self, cx: &mut Context<Self>) {
        if let Some(mut agent) = self.links.agent.take() {
            if let Some(mut overlay) = agent.overlay.take() {
                overlay.detach();
            }
            if let Some(answer) = agent
                .asking
                .take()
                .and_then(|mut asking| asking.answer.take())
            {
                answer.send(Grant::No).ok();
            }
        }
        cx.notify();
    }

    /// Moves the agent into one of the person's spaces, or back to the Agents
    /// space. For an ephemeral Agent Space, swaps its active profile and
    /// stashed tab list so each logical space stays cookie- and tab-isolated
    /// while remaining a single Agent Space in the host window.
    pub(crate) fn agent_enters(
        &mut self,
        space_id: Option<u64>,
        space: Option<&crate::prefs::SavedSpace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sid) = space_id {
            let Some(idx) = self.space_index_of(sid) else {
                return;
            };
            let target_key = space.map(|saved| saved.id);
            let old_key = self.spaces[idx]
                .control
                .as_ref()
                .and_then(|c| c.bound_space.as_ref().map(|b| b.id));
            if old_key == target_key {
                let mut upgraded = false;
                if space.is_none() {
                    if let Some((next_profile, did_upgrade)) =
                        self.spaces[idx].control.as_mut().map(|control| {
                            let (next_profile, did_upgrade) = resolve_agents_space_profile(control);
                            if did_upgrade {
                                control.active_tab = None;
                            }
                            (next_profile, did_upgrade)
                        })
                    {
                        upgraded = did_upgrade;
                        if self.spaces[idx].profile != next_profile {
                            self.spaces[idx].profile = next_profile;
                        }
                    }
                }
                if upgraded {
                    let old_tabs = std::mem::take(&mut self.spaces[idx].tabs);
                    for tab in old_tabs {
                        release_agent_hold(&tab, false, cx);
                    }
                    self.spaces[idx].last_active = None;
                    if self.current == idx {
                        self.active = None;
                        self.close_find(window, cx);
                    }
                }
                self.agent_cursor_goes(Some(sid));
                cx.notify();
                return;
            }
            let prev_tabs = std::mem::take(&mut self.spaces[idx].tabs);
            let (next_tabs, next_active, agents_profile, dropped_tabs) = {
                let Some(control) = self.spaces[idx].control.as_mut() else {
                    return;
                };
                let prev_active = control.active_tab.take();
                control
                    .stashed_tabs
                    .insert(old_key, (prev_tabs, prev_active));
                control.mark.cursor = None;
                control.bound_space = space.map(|saved| BoundSpace {
                    id: saved.id,
                    name: saved.name.clone(),
                });
                let (agents_profile, upgraded) = if space.is_none() {
                    resolve_agents_space_profile(control)
                } else {
                    (None, false)
                };
                let (next_tabs, next_active, dropped_tabs) = if upgraded {
                    let dropped = control
                        .stashed_tabs
                        .remove(&target_key)
                        .map(|(tabs, _)| tabs)
                        .unwrap_or_default();
                    (Vec::new(), None, dropped)
                } else {
                    let (tabs, active) = control
                        .stashed_tabs
                        .remove(&target_key)
                        .unwrap_or_else(|| (Vec::new(), None));
                    (tabs, active, Vec::new())
                };
                (next_tabs, next_active, agents_profile, dropped_tabs)
            };
            for tab in dropped_tabs {
                release_agent_hold(&tab, false, cx);
            }
            self.spaces[idx].tabs = next_tabs;
            self.spaces[idx].profile = match space {
                Some(saved) => saved.profile.clone(),
                None => agents_profile,
            };
            if let Some(control) = self.spaces[idx].control.as_mut() {
                control.active_tab = next_active;
            }
            self.spaces[idx].last_active = next_active;
            if self.current == idx {
                self.active = None;
                self.close_find(window, cx);
                if let Some(tab_id) = next_active {
                    self.activate(tab_id, window, cx);
                }
                self.sync_current_takeover_overlay(window, cx);
            }
            cx.notify();
            return;
        }
        let index = match space {
            None => 0,
            Some(saved) => match self.spaces.iter().position(|space| space.id == saved.id) {
                Some(index) => index,
                None => {
                    self.spaces.push(Space {
                        id: saved.id,
                        name: saved.name.clone(),
                        icon: saved.icon.clone(),
                        theme: saved.theme.clone(),
                        tabs: Vec::new(),
                        favorites: Vec::new(),
                        last_active: None,
                        pins_collapsed: false,
                        folders: Vec::new(),
                        profile: saved.profile.clone(),
                        control: None,
                        delivered_unread: false,
                    });
                    self.spaces.len() - 1
                }
            },
        };
        self.agent_cursor_goes(None);
        if index != self.current {
            self.enter_space(index, None, window, cx);
        }
        cx.notify();
    }

    /// One of the person's spaces is closed to this agent now: its tabs in
    /// it close, and the agent goes back to the Agents space if it was in it.
    pub(crate) fn agent_leaves_space(
        &mut self,
        space_id: Option<u64>,
        space: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(sid) = space_id {
            let Some(idx) = self.space_index_of(sid) else {
                return false;
            };
            let was_in = self.spaces[idx]
                .control
                .as_ref()
                .and_then(|c| c.bound_space.as_ref())
                .is_some_and(|b| b.id == space);
            let mut closing_tabs: Vec<Tab> = Vec::new();
            if let Some(control) = self.spaces[idx].control.as_mut() {
                if let Some((mut stashed, _)) = control.stashed_tabs.remove(&Some(space)) {
                    closing_tabs.append(&mut stashed);
                }
            }
            if was_in {
                closing_tabs.append(&mut self.spaces[idx].tabs);
                let (agents_tabs, agents_active) = self.spaces[idx]
                    .control
                    .as_mut()
                    .and_then(|c| c.stashed_tabs.remove(&None))
                    .unwrap_or_else(|| (Vec::new(), None));
                let default_profile = self.spaces[idx]
                    .control
                    .as_ref()
                    .and_then(|c| c.default_profile.clone());
                self.spaces[idx].tabs = agents_tabs;
                self.spaces[idx].profile = default_profile;
                self.spaces[idx].last_active = agents_active;
                if let Some(control) = self.spaces[idx].control.as_mut() {
                    control.bound_space = None;
                    control.active_tab = agents_active;
                    control.mark.cursor = None;
                }
            }
            let had_tabs = !closing_tabs.is_empty();
            self.discard_agent_tabs(closing_tabs, cx);
            if was_in && self.current == idx {
                self.close_find(window, cx);
                if let Some(tab_id) = self.spaces[idx].last_active {
                    self.activate(tab_id, window, cx);
                }
                self.sync_current_takeover_overlay(window, cx);
            }
            if was_in || had_tabs {
                cx.notify();
            }
            return was_in;
        }
        // Never the Agents space, which is the first.
        let Some(index) = self
            .spaces
            .iter()
            .skip(1)
            .position(|kept| kept.id == space)
            .map(|index| index + 1)
        else {
            return false;
        };
        let was_in = self.current == index;
        if was_in {
            self.agent_cursor_goes(None);
            self.enter_space(0, None, window, cx);
        }
        let closing: Vec<u64> = self.spaces[index]
            .tabs
            .iter()
            .chain(&self.spaces[index].favorites)
            .map(|tab| {
                release_agent_hold(tab, false, cx);
                tab.id
            })
            .collect();
        for tab in closing {
            self.remove_tab(tab, window, cx);
        }
        // Gone from the list too, so that nothing, not even a shortcut
        // pressed in the window, takes it back there.
        if self.current != index {
            self.spaces.remove(index);
            if self.current > index {
                self.current -= 1;
            }
        }
        cx.notify();
        was_in
    }

    /// Asks the person whether the agent may go into a space. What they press
    /// comes back on the channel; a question that is replaced or dropped
    /// answers nothing, which is a no.
    #[allow(dead_code)]
    pub(crate) fn agent_asks(
        &mut self,
        owner_space_id: Option<u64>,
        space_id: u64,
        space: String,
        reason: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<Grant>> {
        // A question for the person is the one thing an agent's window
        // comes forward for: behind theirs, it would wait unseen. But it
        // does not take the keyboard or bring Orbit forward, so what the
        // person was typing elsewhere goes on going there.
        if !crate::settings::current().agents_quiet {
            crate::window_chrome::show_in_front_quietly(window, cx);
        }
        let agent = self.agent_mark_for_mut(owner_space_id)?;
        let (answer, heard) = futures::channel::oneshot::channel();
        agent.asking = Some(Asking {
            space_id,
            space: space.into(),
            reason: reason.into(),
            answer: Some(answer),
            seen: Instant::now(),
        });
        cx.notify();
        Some(heard)
    }

    /// Tells the agent whether it may go into a space.
    fn agent_is_told_for(
        &mut self,
        owner_space_id: Option<u64>,
        grant: Grant,
        cx: &mut Context<Self>,
    ) {
        // A yes only once the card has been up long enough to have been
        // read: a click meant for the page under it lands on nothing.
        let ready = self
            .agent_mark_for(owner_space_id)
            .and_then(|agent| agent.asking.as_ref())
            .is_some_and(|asking| {
                super::meeting::allow_is_ready(Some(asking.seen), Instant::now())
            });
        if grant != Grant::No && !ready {
            return;
        }
        let asking = self
            .agent_mark_for_mut(owner_space_id)
            .and_then(|agent| agent.asking.take());
        if let Some(answer) = asking.and_then(|mut asking| asking.answer.take()) {
            answer.send(grant).ok();
        }
        if grant == Grant::No {
            if let Some(sid) = owner_space_id {
                if let Some(idx) = self.space_index_of(sid) {
                    if self.spaces[idx].control.as_ref().is_some_and(|c| {
                        !c.created_for_task && c.mark.state == AgentState::TakenOver
                    }) {
                        self.spaces[idx].control = None;
                    }
                }
            } else if self.is_borrowed_by_agent()
                && self
                    .links
                    .agent
                    .as_ref()
                    .is_some_and(|a| a.state == AgentState::TakenOver)
            {
                self.links.agent = None;
            }
        }
        cx.notify();
    }

    fn render_agent_question_card(
        &self,
        owner_space_id: Option<u64>,
        agent: &AgentMark,
        asking: &Asking,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let answer = |id: &'static str, label: &'static str, grant: Grant, strong: bool| {
            let button = match strong {
                true => div()
                    .bg(rgba(colors().accent))
                    .text_color(rgba(colors().on_accent)),
                false => glass(div()).text_color(rgba(colors().text)),
            };
            button
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .h(px(30.))
                .px(px(12.))
                .rounded(px(10.))
                .text_sm()
                .cursor_pointer()
                .hover(|button| button.opacity(0.85))
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.agent_is_told_for(owner_space_id, grant, cx)
                    }),
                )
        };
        // Solid, where glass would let the page's own words through under
        // a question that has to be read.
        crate::style::floating_glass()
            .bg(rgba(colors().menu))
            .w(px(440.))
            .p_4()
            .rounded(px(14.))
            .flex()
            .flex_col()
            .gap_2()
            .occlude()
            .child(div().font_weight(FontWeight::MEDIUM).child(format!(
                "{} wants to use your {} space",
                agent.name, asking.space
            )))
            .when(!asking.reason.is_empty(), |card| {
                card.child(
                    div()
                        .text_sm()
                        .text_color(rgba(colors().text_dim))
                        .child(format!("It says: \u{201c}{}\u{201d}", asking.reason)),
                )
            })
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(colors().text_dim))
                    .child("There it is signed in as you are, on every site you are signed in to."),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    // Always allow, which lasts, is the plainest of the
                    // three, and the furthest from where the eye lands.
                    .child(answer(
                        "agent-grant-always",
                        "Always allow",
                        Grant::Always,
                        false,
                    ))
                    .child(answer(
                        "agent-grant-no",
                        "Don\u{2019}t allow",
                        Grant::No,
                        false,
                    ))
                    .child(answer("agent-grant-once", "Allow once", Grant::Once, true)),
            )
    }

    /// Inline consent card in the top flex column for normal windows (both
    /// borrowed `take_over` and in-window ephemeral Agent Spaces), so native
    /// `NSView` webviews never occlude the prompt regardless of which space
    /// the user is currently viewing.
    pub(super) fn render_agent_question_inline(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.is_agent() {
            return None;
        }
        let (owner_space_id, agent, asking) = self.any_agent_asking()?;
        let card = self.render_agent_question_card(owner_space_id, agent, asking, cx);
        Some(
            div()
                .flex_none()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }

    /// Floating consent card for fallback standalone agent windows only.
    pub(super) fn render_agent_question(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_agent() {
            return None;
        }
        let agent = self.links.agent.as_ref()?;
        let asking = agent.asking.as_ref()?;
        let card = self.render_agent_question_card(None, agent, asking, cx);
        Some(
            div()
                .absolute()
                // Under the strip, over the page.
                .top(px(TITLEBAR_HEIGHT + 16.))
                .left_0()
                .w_full()
                .flex()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }

    // What the person sees of the agent

    /// Says in the strip what the agent is doing.
    pub(crate) fn agent_does(
        &mut self,
        space_id: Option<u64>,
        doing: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if let Some(agent) = self.agent_mark_for_mut(space_id) {
            if agent.state == AgentState::Working {
                agent.doing = doing.into();
                cx.notify();
            }
        }
    }

    /// No-op hook retained for `crate::agent::tools` call accounting now that
    /// the distracting side console panel has been removed.
    pub(crate) fn agent_asked(
        &mut self,
        space_id: Option<u64>,
        _asked: impl Into<SharedString>,
        _cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.agent_mark_for(space_id).map(|_| 0)
    }

    /// No-op hook retained for `crate::agent::tools` call accounting.
    pub(crate) fn agent_answered(
        &mut self,
        _number: u64,
        _answer: Result<SharedString, SharedString>,
        _took: Duration,
        _cx: &mut Context<Self>,
    ) {
    }

    /// The dot color and calm status label shown in the bottom control dock.
    fn agent_status(agent: &AgentMark) -> (u32, SharedString) {
        match agent.state {
            AgentState::Working => (AGENT_AURORA_A, "Agent 正在操控中".into()),
            AgentState::TakenOver if agent.needs_user => (AGENT_WAIT, "需要你介入操作".into()),
            AgentState::TakenOver => (colors().text_faint, "你已接管页面".into()),
            AgentState::Finished => (colors().text_faint, "Agent 已完成".into()),
        }
    }

    /// Where the agent is, as the sidebar of any window shows an address,
    /// but only to be read.
    fn agent_address(&self, cx: &mut Context<Self>) -> gpui::Div {
        let address = self.active_tab().map(|tab| tab.url(cx));
        let site = address.as_deref().map(crate::url::display_host);
        let site = site.filter(|site| !site.is_empty());
        let plain = address
            .as_deref()
            .is_some_and(|address| address.starts_with("http://"));
        let (mark, shown, color) = match site {
            Some(site) if plain => ("alert-triangle", site, colors().text_dim),
            Some(site) => ("lock", site, colors().text_dim),
            None => ("world", "No page yet".to_string(), colors().text_faint),
        };
        glass(div())
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(30.))
            .px(px(10.))
            .rounded(px(10.))
            .child(icon(mark, rgba(colors().text_faint)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(14.))
                    .text_color(rgba(color))
                    .child(shown),
            )
    }

    /// Whether the person has taken over from the agent.
    pub(crate) fn agent_is_paused(&self, space_id: Option<u64>) -> bool {
        self.agent_mark_for(space_id)
            .is_some_and(|agent| agent.state == AgentState::TakenOver)
    }

    /// Dev tool: `ORBIT_DEV_AGENT_STOP=<seconds>` presses Take over in an agent's
    /// window that long after it opens, and `ORBIT_DEV_AGENT_RESUME=<seconds>`
    /// hands control back that long after that.
    pub(super) fn dev_stop_agent(&mut self, cx: &mut Context<Self>) {
        let seconds = |name: &str| {
            crate::dev::var(name)
                .ok()
                .and_then(|seconds| seconds.parse::<f32>().ok())
                .map(Duration::from_secs_f32)
        };
        let Some(stop) = seconds("ORBIT_DEV_AGENT_STOP") else {
            return;
        };
        let resume = seconds("ORBIT_DEV_AGENT_RESUME");
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(stop).await;
            this.update(cx, |this, cx| this.agent_stop(cx)).ok();
            if let Some(resume) = resume {
                cx.background_executor().timer(resume).await;
                this.update(cx, |this, cx| this.agent_resume(cx)).ok();
            }
        })
        .detach();
    }

    /// Take over, or Esc: the current space/window is the person's until they
    /// hand it back, and the agent's calls are told so.
    fn agent_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(agent) = self.active_space_agent_mut() {
            if agent.state == AgentState::Working {
                agent.set_state(AgentState::TakenOver);
                agent.needs_user = false;
                agent.doing = SharedString::default();
                agent.cursor = None;
                if let Some(overlay) = agent.overlay.as_ref() {
                    overlay.set_intent("", agent.color >> 8, true);
                    overlay.set_input_shield(false);
                }
                cx.notify();
            }
        }
    }

    fn active_tab_is_user_tab(&self) -> bool {
        self.spaces.get(self.current).is_some_and(|space| {
            is_user_tab_active(
                self.active,
                space
                    .tabs
                    .iter()
                    .chain(&space.favorites)
                    .map(|tab| (tab.id, tab.origin)),
            )
        })
    }

    fn should_guard_agent_input(&self) -> bool {
        should_guard_agent_input_decision(
            self.agent_is_working(),
            crate::settings::current().agents_quiet,
            self.active_tab_is_user_tab(),
        )
    }

    pub(super) fn should_follow_agent_tab(&self, space_idx: usize, window: &Window) -> bool {
        if self.current != space_idx {
            return false;
        }
        should_follow_agent_tab_decision(
            crate::settings::current().agents_quiet,
            window.is_window_active(),
            self.active_tab_is_user_tab(),
        )
    }

    /// Hands control to the person with a reason shown in the bottom dock until
    /// they press `交给 Agent`. For an ephemeral Agent Space, switches into it
    /// so the user immediately sees the page needing intervention.
    pub(crate) fn agent_handoff(
        &mut self,
        space_id: Option<u64>,
        reason: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(agent) = self.agent_mark_for_mut(space_id) {
            if agent.state != AgentState::Finished {
                agent.set_state(AgentState::TakenOver);
                agent.needs_user = true;
                agent.cursor = None;
                agent.doing = reason.trim().to_string().into();
            }
        }
        if !crate::settings::current().agents_quiet {
            if let Some(sid) = space_id {
                if let Some(idx) = self.space_index_of(sid) {
                    if self.current != idx {
                        self.enter_space(idx, None, window, cx);
                    }
                }
                crate::window_chrome::show_in_front_quietly(window, cx);
            }
        }
        self.sync_takeover_overlay(space_id, window, cx);
        cx.notify();
    }

    /// The person hands the current space/window back to the agent to continue.
    fn agent_resume(&mut self, cx: &mut Context<Self>) {
        let guard_input = should_guard_agent_input_decision(
            true,
            crate::settings::current().agents_quiet,
            self.active_tab_is_user_tab(),
        );
        if let Some(agent) = self.active_space_agent_mut() {
            if agent.state == AgentState::TakenOver {
                agent.set_state(AgentState::Working);
                agent.needs_user = false;
                agent.doing = SharedString::default();
                if let Some(overlay) = agent.overlay.as_ref() {
                    overlay.set_intent("", agent.color >> 8, false);
                    overlay.set_input_shield(guard_input);
                }
                cx.notify();
            }
        }
    }

    /// Dev-verify helper: resumes a handed-off agent Space (by `space_id` or the
    /// first `TakenOver` Space in this window) as if the person clicked `交给 Agent`.
    pub(crate) fn dev_verify_resume_handoff(
        &mut self,
        space_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let idx = match space_id {
            Some(sid) => self.spaces.iter().position(|space| {
                space.id == sid
                    && space
                        .control
                        .as_ref()
                        .is_some_and(|c| c.mark.state == AgentState::TakenOver)
            }),
            None => self.spaces.iter().position(|space| {
                space
                    .control
                    .as_ref()
                    .is_some_and(|c| c.mark.state == AgentState::TakenOver)
            }),
        };
        if let Some(idx) = idx {
            let sid = self.spaces[idx].id;
            let guard_input = should_guard_agent_input_decision(
                true,
                crate::settings::current().agents_quiet,
                self.active_tab_is_user_tab(),
            );
            if let Some(control) = self.spaces[idx].control.as_mut() {
                control.mark.set_state(AgentState::Working);
                control.mark.needs_user = false;
                control.mark.doing = SharedString::default();
                if let Some(overlay) = control.mark.overlay.as_ref() {
                    overlay.set_intent("", control.mark.color >> 8, false);
                    overlay.set_input_shield(guard_input);
                }
            }
            cx.notify();
            return Some(sid);
        }
        None
    }

    /// Syncs the native `TakeOverOverlay` for the currently visible space.
    pub(crate) fn sync_current_takeover_overlay(&mut self, window: &Window, cx: &Context<Self>) {
        let space_id = if self.links.agent.is_some() {
            None
        } else {
            self.spaces.get(self.current).map(|space| space.id)
        };
        self.sync_takeover_overlay(space_id, window, cx);
    }

    /// Lazily attaches and syncs the native CoreAnimation `TakeOverOverlay`
    /// to `self.page_area()` when `self.current == idx` and the active tab is
    /// windowed; hides any non-current or non-windowed overlay.
    pub(crate) fn sync_takeover_overlay(
        &mut self,
        space_id: Option<u64>,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let current_idx = self.current;
        for (i, space) in self.spaces.iter().enumerate() {
            if i != current_idx {
                if let Some(overlay) = space
                    .control
                    .as_ref()
                    .and_then(|control| control.mark.overlay.as_ref())
                {
                    overlay.set_visible(false);
                }
            }
        }
        let target_is_current = match space_id {
            Some(sid) => self.space_index_of(sid) == Some(current_idx),
            None => self.links.agent.is_some(),
        };
        let windowed = self.agent_window_is_windowed(cx);
        let area = self.page_area();
        let quiet = crate::settings::current().agents_quiet;
        let active_is_user_tab = self.active_tab_is_user_tab();

        let mark = match space_id {
            Some(sid) => self
                .space_index_of(sid)
                .and_then(|idx| self.spaces[idx].control.as_mut().map(|c| &mut c.mark)),
            None => self.links.agent.as_mut(),
        };
        let Some(mark) = mark else {
            return;
        };
        if !target_is_current || !windowed {
            if let Some(overlay) = mark.overlay.as_ref() {
                overlay.set_visible(false);
            }
            return;
        }
        if mark.overlay.is_none() {
            mark.overlay = gpui_cef::TakeOverOverlay::attach(window);
        }
        if let Some(overlay) = mark.overlay.as_ref() {
            let paused = mark.state == AgentState::TakenOver;
            let working_shield = should_guard_agent_input_decision(
                mark.state == AgentState::Working,
                quiet,
                active_is_user_tab,
            );
            overlay.set_bounds(area, window);
            overlay.set_intent(&mark.doing, mark.color >> 8, paused);
            overlay.set_input_shield(working_shield);
            overlay.set_visible(true);
        }
    }

    /// Moves the ghost cursor on the active `TakeOverOverlay`, if attached and
    /// currently visible over a windowed tab.
    pub(crate) fn move_takeover_cursor(
        &mut self,
        space_id: Option<u64>,
        x: f32,
        y: f32,
        click: bool,
        cx: &Context<Self>,
    ) {
        let current_idx = self.current;
        let target_is_current = match space_id {
            Some(sid) => self.space_index_of(sid) == Some(current_idx),
            None => self.links.agent.is_some(),
        };
        if !target_is_current || !self.agent_window_is_windowed(cx) {
            return;
        }
        if let Some(overlay) = self
            .agent_mark_for(space_id)
            .and_then(|mark| mark.overlay.as_ref())
        {
            overlay.move_cursor(x, y, click);
        }
    }

    /// The cursor was over a page that is no longer the one showing.
    fn agent_cursor_goes(&mut self, space_id: Option<u64>) {
        if let Some(agent) = self.agent_mark_for_mut(space_id) {
            agent.cursor = None;
        }
    }

    /// Sends the cursor to a point of the page, where the agent is about to
    /// click or type. It gets there in [`GLIDE`].
    pub(crate) fn agent_points(
        &mut self,
        space_id: Option<u64>,
        x: f64,
        y: f64,
        clicks: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agent_mark_for_mut(space_id) else {
            return;
        };
        let to = (x as f32, y as f32);
        // Its first move comes in from the page's top left corner.
        let (from, moves) = agent
            .cursor
            .map_or(((24., 24.), 0), |cursor| (cursor.to, cursor.moves + 1));
        agent.cursor = Some(Cursor {
            from,
            to,
            moves,
            clicks,
        });
        cx.notify();
    }

    /// Esc in an agent's window takes it over from the agent, before the
    /// page hears the key.
    pub(super) fn agent_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.should_guard_agent_input() {
            return;
        }
        let held = event.keystroke.modifiers;
        if !held.modified() && event.keystroke.key == "escape" {
            self.agent_stop(cx);
            cx.stop_propagation();
            return;
        }
        // While the agent has the window, what the person types does not
        // reach its page: two hands on one page would undo each other.
        // The browser's own shortcuts, which have Command or Control in
        // them, still go where they go.
        if !held.platform && !held.control {
            cx.stop_propagation();
            self.agent_says_take_over(cx);
        }
    }

    /// The person tried to use the page while the agent has it.
    fn agent_says_take_over(&mut self, cx: &mut Context<Self>) {
        self.show_toast("按 Esc 或点击下方「接管 Agent」以操作页面", cx);
    }

    /// Over an agent's page while the agent has the window: takes every
    /// click, press and scroll, so the page is the agent's alone until the
    /// person takes over. A press on it says how.
    pub(super) fn render_agent_guard(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.should_guard_agent_input() {
            return None;
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.agent_says_take_over(cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| this.agent_says_take_over(cx)),
                )
                .into_any_element(),
        )
    }

    fn agent_is_working(&self) -> bool {
        self.active_space_agent()
            .is_some_and(|agent| agent.state == AgentState::Working)
    }

    /// Minimal draggable titlebar ONLY for dedicated agent windows (borrowed
    /// human windows keep their normal top toolbar with zero extra Agent strip).
    pub(super) fn render_agent_titlebar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_agent() {
            return None;
        }
        Some(
            div()
                .h(px(TITLEBAR_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .pl(px(TRAFFIC_LIGHTS_WIDTH - super::PAGE_MARGIN + 14.))
                .pr(px(14.))
                .on_mouse_down(MouseButton::Left, window_drag_handle)
                .child(self.agent_address(cx).flex_none().max_w(px(360.)))
                .into_any_element(),
        )
    }

    /// Style A ambient aura frame wrapping the page area while an agent is
    /// attached (works around both OSR and windowed CEF `NSView` pages).
    pub(super) fn render_agent_page_frame(&self, content: AnyElement) -> AnyElement {
        let Some(agent) = self.active_space_agent() else {
            return content;
        };
        if agent.asking.is_some() {
            return content;
        }
        let inner = div()
            .size_full()
            .rounded(px(9.))
            .overflow_hidden()
            .child(content);

        match agent.state {
            AgentState::Working => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .p(px(3.))
                .rounded(px(12.))
                .border_2()
                .child(inner)
                .with_animation(
                    "agent-aurora-frame",
                    Animation::new(Duration::from_millis(2800))
                        .repeat()
                        .with_easing(gpui::ease_in_out),
                    |frame, delta| {
                        let pulse = 1. - (2. * delta - 1.).abs();
                        let rim = blend_rgba(AGENT_AURORA_A, AGENT_AURORA_B, pulse);
                        let aura_alpha = (34. + 36. * pulse).round() as u8;
                        let shadow_alpha = (54. + 48. * pulse).round() as u8;
                        frame
                            .border_color(rgba(with_alpha(rim, (165. + 65. * pulse).round() as u8)))
                            .bg(rgba(with_alpha(rim, aura_alpha)))
                            .shadow(vec![BoxShadow {
                                color: rgba(with_alpha(rim, shadow_alpha)).into(),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(18. + 10. * pulse),
                                spread_radius: px(1. + 1.5 * pulse),
                                inset: false,
                            }])
                    },
                )
                .into_any_element(),
            AgentState::TakenOver if agent.needs_user => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .p(px(3.))
                .rounded(px(12.))
                .border_2()
                .child(inner)
                .with_animation(
                    "agent-wait-frame",
                    Animation::new(Duration::from_millis(2400))
                        .repeat()
                        .with_easing(gpui::ease_in_out),
                    |frame, delta| {
                        let pulse = 1. - (2. * delta - 1.).abs();
                        let aura_alpha = (22. + 26. * pulse).round() as u8;
                        frame
                            .border_color(rgba(with_alpha(
                                AGENT_WAIT,
                                (120. + 80. * pulse).round() as u8,
                            )))
                            .bg(rgba(with_alpha(AGENT_WAIT, aura_alpha)))
                            .shadow(vec![BoxShadow {
                                color: rgba(with_alpha(
                                    AGENT_WAIT,
                                    (40. + 32. * pulse).round() as u8,
                                ))
                                .into(),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(14. + 6. * pulse),
                                spread_radius: px(0.5 + pulse),
                                inset: false,
                            }])
                    },
                )
                .into_any_element(),
            AgentState::TakenOver | AgentState::Finished => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .p(px(1.))
                .rounded(px(10.))
                .border_1()
                .border_color(rgba(colors().stroke))
                .child(inner)
                .into_any_element(),
        }
    }

    /// Single bottom-centered rounded control dock showing low-cognitive-load
    /// status and Take over (`Esc`) while working, or `交给 Agent` handback on
    /// user intervention / manual takeover. Placed inline below the page so
    /// native CEF views never occlude it.
    pub(super) fn render_agent_dock(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let agent = self.active_space_agent()?;
        if agent.asking.is_some() {
            return None;
        }
        let current_control_close = self.spaces.get(self.current).and_then(|space| {
            let control = space.control.as_ref()?;
            if control.created_for_task {
                Some((space.id, Keep::None, "结束并销毁 Agent 空间"))
            } else if control.mark.state == AgentState::TakenOver && !control.mark.needs_user {
                Some((space.id, Keep::All, "断开 Agent"))
            } else {
                None
            }
        });
        let current_space_is_controlled = self
            .spaces
            .get(self.current)
            .is_some_and(Space::is_agent_controlled);
        let bound_space_name = self
            .spaces
            .get(self.current)
            .and_then(|space| space.control.as_ref())
            .and_then(|control| control.bound_space.as_ref())
            .map(|bound| bound.name.as_str());
        let (dot_color, base_label) = Self::agent_status(agent);
        let label: SharedString = match bound_space_name {
            Some(space_name) => format!("{base_label} · {space_name}").into(),
            None => base_label,
        };
        let working = agent.state == AgentState::Working;
        let needs_user = agent.state == AgentState::TakenOver && agent.needs_user;

        let dot: AnyElement = if working {
            div()
                .flex_none()
                .size(px(8.))
                .rounded_full()
                .bg(rgba(dot_color))
                .with_animation(
                    "agent-dock-dot",
                    Animation::new(Duration::from_millis(1800))
                        .repeat()
                        .with_easing(gpui::ease_in_out),
                    |dot, delta| {
                        let pulse = 1. - (2. * delta - 1.).abs();
                        dot.opacity(0.45 + 0.55 * pulse)
                    },
                )
                .into_any_element()
        } else {
            div()
                .flex_none()
                .size(px(8.))
                .rounded_full()
                .bg(rgba(dot_color))
                .into_any_element()
        };

        let primary_button: AnyElement = match agent.state {
            AgentState::Working => div()
                .id("agent-stop")
                .role(Role::Button)
                .aria_label("接管 Agent")
                .flex_none()
                .flex()
                .items_center()
                .h(px(26.))
                .px(px(12.))
                .rounded_full()
                .bg(rgba(rail_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgba(colors().text))
                .cursor_pointer()
                .hover(|button| button.bg(rgba(colors().glass_hover)))
                .active(|button| button.bg(rgba(colors().glass_active)))
                .child("接管 Agent")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.agent_stop(cx);
                    }),
                )
                .into_any_element(),
            AgentState::TakenOver => div()
                .id("agent-resume")
                .role(Role::Button)
                .aria_label("交给 Agent")
                .flex_none()
                .flex()
                .items_center()
                .h(px(26.))
                .px(px(12.))
                .rounded_full()
                .bg(rgba(colors().accent))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgba(colors().on_accent))
                .cursor_pointer()
                .hover(|button| button.opacity(0.9))
                .child("交给 Agent")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.agent_resume(cx);
                    }),
                )
                .into_any_element(),
            AgentState::Finished => div()
                .id("agent-keep")
                .role(Role::Button)
                .aria_label("在我的窗口打开")
                .flex_none()
                .flex()
                .items_center()
                .h(px(26.))
                .px(px(12.))
                .rounded_full()
                .bg(rgba(rail_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgba(colors().text))
                .cursor_pointer()
                .hover(|button| button.bg(rgba(colors().glass_hover)))
                .child("在我的窗口打开")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.agent_page_to_person(cx);
                    }),
                )
                .into_any_element(),
        };

        let pill_border = if working {
            with_alpha(AGENT_AURORA_A, 0x88)
        } else if needs_user {
            with_alpha(AGENT_WAIT, 0x88)
        } else {
            colors().stroke
        };

        let pill = div()
            .id("agent-control-dock")
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .py(px(7.))
            .rounded(px(18.))
            .bg(rgba(colors().menu))
            .border_1()
            .border_color(rgba(pill_border))
            .shadow(vec![BoxShadow {
                color: rgba(colors().floating_shadow).into(),
                offset: point(px(0.), px(4.)),
                blur_radius: px(16.),
                spread_radius: px(0.),
                inset: false,
            }])
            .child(
                div().flex().items_center().gap(px(8.)).child(dot).child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(colors().text))
                        .child(label),
                ),
            )
            .child(div().w(px(1.)).h(px(14.)).bg(rgba(colors().stroke)))
            .child(primary_button)
            .when(working, |dock| {
                dock.child(
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .bg(rgba(rail_bg()))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child("Esc"),
                )
            })
            .when(
                !current_space_is_controlled
                    && agent.borrowed
                    && agent.state == AgentState::TakenOver
                    && !needs_user,
                |dock| {
                    dock.child(
                        div()
                            .id("agent-disconnect")
                            .role(Role::Button)
                            .aria_label("断开 Agent")
                            .flex_none()
                            .size(px(24.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|btn| btn.bg(rgba(colors().glass_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.agent_detach_borrowed(cx);
                                }),
                            )
                            .child(icon("x", rgba(colors().text_faint))),
                    )
                },
            )
            .when_some(
                current_control_close,
                |dock, (space_id, keep, aria_label)| {
                    dock.child(
                        div()
                            .id("agent-space-close")
                            .role(Role::Button)
                            .aria_label(aria_label)
                            .flex_none()
                            .size(px(24.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|btn| btn.bg(rgba(colors().glass_hover)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.finish_agent_space(
                                        space_id,
                                        keep.clone(),
                                        true,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .child(icon("x", rgba(colors().text_faint))),
                    )
                },
            );

        let handoff_sub = needs_user.then(|| {
            let prompt = if agent.doing.trim().is_empty() {
                SharedString::from("完成操作后点击交给 Agent 继续执行")
            } else {
                agent.doing.clone()
            };
            div()
                .id("agent-handoff-sub")
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(12.))
                .py(px(5.))
                .rounded(px(12.))
                .bg(rgba(rail_bg()))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_xs()
                .child(
                    div()
                        .max_w(px(360.))
                        .truncate()
                        .text_color(rgba(colors().text_dim))
                        .child(prompt),
                )
                .child(
                    div()
                        .id("agent-resume-sub")
                        .role(Role::Button)
                        .aria_label("交给 Agent 继续")
                        .flex_none()
                        .px(px(10.))
                        .py(px(3.))
                        .rounded_full()
                        .bg(rgba(colors().accent))
                        .text_color(rgba(colors().on_accent))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .hover(|btn| btn.opacity(0.9))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.agent_resume(cx);
                            }),
                        )
                        .child("交给 Agent →"),
                )
        });

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .py(px(8.))
                .px(px(12.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(pill)
                .children(handoff_sub)
                .into_any_element(),
        )
    }

    /// Opens what a finished agent left showing in the person's own window,
    /// in front, as a tab of theirs: loaded again there, signed in as they
    /// are and not as the agent was.
    fn agent_page_to_person(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.active_tab().map(|tab| tab.url(cx)) else {
            return;
        };
        cx.defer(move |cx| super::open_urls(vec![url], cx));
    }

    /// The agent's cursor, over its page. It takes no clicks: the pointer
    /// goes through it to the page.
    pub(super) fn render_agent_cursor(&self) -> Option<AnyElement> {
        for (i, space) in self.spaces.iter().enumerate() {
            if i != self.current {
                if let Some(overlay) = space
                    .control
                    .as_ref()
                    .and_then(|control| control.mark.overlay.as_ref())
                {
                    overlay.set_visible(false);
                }
            }
        }
        let agent = self.active_space_agent()?;
        let cursor = agent.cursor?;
        let whole = GLIDE + RIPPLE;
        let glide = GLIDE.as_secs_f32() / whole.as_secs_f32();
        // An arrow of the agent's own: not the system's, so nobody takes it
        // for their pointer. Dark with a light edge, to show on any page.
        // Two drawings, since an icon here is one color: the edge, and the
        // arrow on top of it. It dips as it clicks, and breathes while it
        // rests, so it reads as something at work.
        let clicks = cursor.clicks;
        let color = agent.color;
        let layer = move |name: &str, color: u32| {
            svg()
                .path(SharedString::from(format!("icons/{name}.svg")))
                .absolute()
                .top_0()
                .left_0()
                .size(px(ARROW))
                .text_color(rgba(color))
                .with_animation(
                    gpui::ElementId::NamedInteger(
                        format!("agent-press-{name}").into(),
                        cursor.moves,
                    ),
                    Animation::new(whole),
                    move |arrow, delta| {
                        // Down as it lands, and back up.
                        let landed = ((delta - glide) / (1. - glide)).clamp(0., 1.);
                        let dip = match clicks && delta >= glide {
                            true => 0.22 * (1. - (2. * landed - 1.).abs()),
                            false => 0.,
                        };
                        arrow.with_transformation(Transformation::scale(size(1. - dip, 1. - dip)))
                    },
                )
        };
        let arrow = div()
            .absolute()
            .size(px(ARROW))
            .child(layer("cursor-edge", 0xffffffff))
            .child(layer("cursor", color))
            .with_animation(
                "agent-breath",
                Animation::new(Duration::from_millis(1800))
                    .repeat()
                    .with_easing(gpui::ease_in_out),
                |arrow, delta| {
                    // Up and down a couple of points, there and back.
                    let lift = 1. - (2. * delta - 1.).abs();
                    arrow.top(px(-2. * lift))
                },
            );
        let pointer = div()
            .absolute()
            .size(px(ARROW))
            .child(arrow)
            .with_animation(
                ("agent-cursor", cursor.moves),
                Animation::new(whole),
                move |pointer, delta| {
                    let along = ease_out_back((delta / glide).min(1.));
                    let x = cursor.from.0 + (cursor.to.0 - cursor.from.0) * along;
                    let y = cursor.from.1 + (cursor.to.1 - cursor.from.1) * along;
                    // The arrow's tip is the point.
                    pointer.left(px(x - ARROW_TIP.0)).top(px(y - ARROW_TIP.1))
                },
            );
        let ring = cursor.clicks.then(|| {
            div()
                .absolute()
                .rounded_full()
                .border_2()
                .border_color(rgba(color))
                .with_animation(
                    ("agent-ring", cursor.moves),
                    Animation::new(whole),
                    move |ring, delta| {
                        // Nothing until the cursor is there, then out and away.
                        let spread = ((delta - glide) / (1. - glide)).clamp(0., 1.);
                        let radius = 4. + 14. * spread;
                        let shown = if delta < glide {
                            0.
                        } else {
                            0.7 * (1. - spread)
                        };
                        ring.left(px(cursor.to.0 - radius))
                            .top(px(cursor.to.1 - radius))
                            .size(px(radius * 2.))
                            .opacity(shown)
                    },
                )
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .children(ring)
                .child(pointer)
                .into_any_element(),
        )
    }
}

fn should_follow_agent_tab_decision(
    agents_quiet: bool,
    window_active: bool,
    active_is_user_tab: bool,
) -> bool {
    if !agents_quiet {
        return true;
    }
    window_active && !active_is_user_tab
}

fn is_user_tab_active(
    active: Option<u64>,
    tabs: impl IntoIterator<Item = (u64, super::TabOrigin)>,
) -> bool {
    active.is_some_and(|active_id| {
        tabs.into_iter()
            .any(|(id, origin)| id == active_id && origin == super::TabOrigin::User)
    })
}

fn should_guard_agent_input_decision(
    is_working: bool,
    agents_quiet: bool,
    active_is_user_tab: bool,
) -> bool {
    if !is_working {
        return false;
    }
    if !agents_quiet {
        return true;
    }
    !active_is_user_tab
}

impl BrowserWindow {
    /// Resolves a space selector (numeric ID or case-insensitive name) or
    /// falls back to the current active space ID.
    pub(crate) fn agent_resolve_space(&self, space: Option<&str>) -> Option<u64> {
        let Some(query) = space.map(str::trim).filter(|s| !s.is_empty()) else {
            return Some(self.current_space_id());
        };
        if let Ok(id) = query.parse::<u64>() {
            if self.spaces.iter().any(|s| s.id == id) {
                return Some(id);
            }
        }
        let lower = query.to_lowercase();
        self.spaces
            .iter()
            .find(|s| s.name.to_lowercase() == lower)
            .map(|s| s.id)
    }

    /// Detailed metadata for a space.
    pub(crate) fn agent_space_info(&self, space_id: u64) -> Option<serde_json::Value> {
        let space = self.spaces.iter().find(|s| s.id == space_id)?;
        let active_id = self.current_space_id();
        Some(serde_json::json!({
            "id": space.id,
            "name": space.name,
            "icon": space.icon,
            "profile": space.profile,
            "ownership": space.ownership().as_str(),
            "is_active": space.id == active_id,
            "tab_count": space.tabs.len(),
            "pinned_count": space.pinned_count(),
            "favorite_count": space.favorites.len(),
            "folder_count": space.folders.len(),
            "persisted": space_is_persisted(self.is_private(), self.is_agent(), space.should_persist()),
        }))
    }

    /// Creates a new persistent user space.
    pub(crate) fn agent_space_create(
        &mut self,
        name: String,
        profile: Option<String>,
        theme: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        if self.is_private() || self.is_agent() {
            return Err(
                "Cannot create a persistent space in a private or agent-only window.".to_string(),
            );
        }
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Space `name` must not be empty.".to_string());
        }
        let id = crate::prefs::new_space_id();
        let space_theme = match theme {
            Some(t) => parse_space_theme(t)?,
            None => crate::style::theme_preset(0),
        };
        let resolved_profile = profile
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("main"))
            .map(str::to_string);
        self.spaces.push(Space {
            id,
            name: trimmed.to_string(),
            icon: String::new(),
            theme: space_theme,
            tabs: Vec::new(),
            favorites: Vec::new(),
            last_active: None,
            pins_collapsed: false,
            folders: Vec::new(),
            profile: resolved_profile,
            control: None,
            delivered_unread: false,
        });
        self.save_spaces(cx);
        cx.notify();
        Ok(self
            .agent_space_info(id)
            .unwrap_or_else(|| serde_json::json!({ "id": id, "name": trimmed })))
    }

    /// Renames a space by ID.
    pub(crate) fn agent_space_rename(
        &mut self,
        space_id: u64,
        name: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Space `name` must not be empty.".to_string());
        }
        let space = self
            .spaces
            .iter_mut()
            .find(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))?;
        space.name = trimmed.to_string();
        self.save_spaces(cx);
        cx.notify();
        Ok(())
    }

    /// Deletes a space by ID (refusing to delete the last persisted space).
    pub(crate) fn agent_space_delete(
        &mut self,
        space_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let idx = self
            .spaces
            .iter()
            .position(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))?;
        if self.spaces[idx].should_persist()
            && self.spaces.iter().filter(|s| s.should_persist()).count() <= 1
        {
            return Err("Cannot delete the last persisted space.".to_string());
        }
        self.delete_space(space_id, window, cx);
        Ok(())
    }

    /// Applies a preset theme (by name or index 0-9) to a space.
    pub(crate) fn agent_space_set_theme(
        &mut self,
        space_id: u64,
        theme: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let parsed = parse_space_theme(theme)?;
        if space_id == self.current_space_id() {
            self.set_space_theme(parsed, cx);
            return Ok(());
        }
        let space = self
            .spaces
            .iter_mut()
            .find(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))?;
        space.theme = parsed;
        self.save_spaces(cx);
        cx.notify();
        Ok(())
    }

    /// Sleeps loaded background tabs in `space_id`, returning how many slept.
    pub(crate) fn agent_space_suspend(&mut self, space_id: u64, cx: &mut Context<Self>) -> usize {
        let ids: Vec<u64> = self
            .spaces
            .iter()
            .find(|s| s.id == space_id)
            .map(|s| {
                s.tabs
                    .iter()
                    .chain(s.favorites.iter())
                    .filter(|t| t.webview.is_some())
                    .map(|t| t.id)
                    .collect()
            })
            .unwrap_or_default();
        let mut count = 0;
        for id in ids {
            if !self.shows_tab(id) && !self.agent_needs(id, cx) {
                self.sleep_tab(id, cx);
                count += 1;
            }
        }
        count
    }

    /// Wakes unloaded tabs in `space_id`, returning how many were loaded.
    pub(crate) fn agent_space_wake(
        &mut self,
        space_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let ids: Vec<u64> = self
            .spaces
            .iter()
            .find(|s| s.id == space_id)
            .map(|s| {
                s.tabs
                    .iter()
                    .chain(s.favorites.iter())
                    .filter(|t| t.webview.is_none())
                    .map(|t| t.id)
                    .collect()
            })
            .unwrap_or_default();
        let mut count = 0;
        for id in ids {
            if self.profile_ready_for(id, window, cx) {
                self.load_tab(id, false, window, cx);
                count += 1;
            }
        }
        count
    }

    /// Lists favorites, pinned tabs, and folders in `space_id`.
    pub(crate) fn agent_pins_list(&self, space_id: u64, cx: &App) -> Option<serde_json::Value> {
        let space = self.spaces.iter().find(|s| s.id == space_id)?;
        let favorites: Vec<serde_json::Value> = space
            .favorites
            .iter()
            .map(|t| {
                serde_json::json!({
                    "tab": format!("t{}", t.id),
                    "id": t.id,
                    "title": t.title(cx),
                    "url": t.url(cx),
                })
            })
            .collect();
        let pinned: Vec<serde_json::Value> = space
            .tabs
            .iter()
            .filter(|t| t.pinned)
            .map(|t| {
                serde_json::json!({
                    "tab": format!("t{}", t.id),
                    "id": t.id,
                    "title": t.title(cx),
                    "url": t.url(cx),
                    "folder_id": t.folder,
                })
            })
            .collect();
        let folders: Vec<serde_json::Value> = space
            .folders
            .iter()
            .map(|f| {
                serde_json::json!({
                    "id": f.id,
                    "name": f.name,
                    "parent": f.parent,
                    "collapsed": f.collapsed,
                })
            })
            .collect();
        Some(serde_json::json!({
            "space_id": space.id,
            "space_name": space.name,
            "favorites": favorites,
            "pinned": pinned,
            "folders": folders,
        }))
    }

    /// Pins or unpins `tab_id` in `space_id`.
    pub(crate) fn agent_set_pin(
        &mut self,
        space_id: u64,
        tab_id: u64,
        pinned: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let space_idx = self
            .spaces
            .iter()
            .position(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))?;
        if !pinned {
            if let Some(fav_idx) = self.spaces[space_idx]
                .favorites
                .iter()
                .position(|t| t.id == tab_id)
            {
                let mut tab = self.spaces[space_idx].favorites.remove(fav_idx);
                tab.pinned = false;
                tab.folder = None;
                let boundary = self.spaces[space_idx].pinned_count();
                self.spaces[space_idx].tabs.insert(boundary, tab);
                self.save_spaces(cx);
                cx.notify();
                return Ok(());
            }
        }
        let tab_idx = self.spaces[space_idx]
            .tabs
            .iter()
            .position(|t| t.id == tab_id)
            .ok_or_else(|| format!("Tab t{tab_id} not found in space {space_id}."))?;
        if self.spaces[space_idx].tabs[tab_idx].pinned == pinned {
            return Ok(());
        }
        let mut tab = self.spaces[space_idx].tabs.remove(tab_idx);
        tab.pinned = pinned;
        tab.folder = None;
        if pinned {
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        }
        let boundary = self.spaces[space_idx].pinned_count();
        self.spaces[space_idx].tabs.insert(boundary, tab);
        self.save_spaces(cx);
        cx.notify();
        Ok(())
    }

    /// Adds or removes `tab_id` from favorites in `space_id`.
    pub(crate) fn agent_set_favorite(
        &mut self,
        space_id: u64,
        tab_id: u64,
        favorite: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let space_idx = self
            .spaces
            .iter()
            .position(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))?;
        if favorite {
            if self.spaces[space_idx]
                .favorites
                .iter()
                .any(|t| t.id == tab_id)
            {
                return Ok(());
            }
            let tab_idx = self.spaces[space_idx]
                .tabs
                .iter()
                .position(|t| t.id == tab_id)
                .ok_or_else(|| format!("Tab t{tab_id} not found in space {space_id}."))?;
            let mut tab = self.spaces[space_idx].tabs.remove(tab_idx);
            tab.pinned = true;
            tab.folder = None;
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
            self.spaces[space_idx].favorites.push(tab);
        } else {
            let Some(fav_idx) = self.spaces[space_idx]
                .favorites
                .iter()
                .position(|t| t.id == tab_id)
            else {
                return Ok(());
            };
            let mut tab = self.spaces[space_idx].favorites.remove(fav_idx);
            tab.pinned = true;
            tab.folder = None;
            let boundary = self.spaces[space_idx].pinned_count();
            self.spaces[space_idx].tabs.insert(boundary, tab);
        }
        self.save_spaces(cx);
        cx.notify();
        Ok(())
    }
}

fn parse_space_theme(theme: &str) -> Result<SpaceTheme, String> {
    let trimmed = theme.trim();
    if let Ok(index) = trimmed.parse::<usize>() {
        if index < 10 {
            return Ok(crate::style::theme_preset(index));
        }
    }
    let idx = match trimmed.to_lowercase().as_str() {
        "graphite" => 0,
        "indigo" => 1,
        "violet" => 2,
        "rose" => 3,
        "sunset" => 4,
        "amber" => 5,
        "forest" => 6,
        "ocean" => 7,
        "dusk" => 8,
        "aurora" => 9,
        _ => {
            return Err(format!(
                "Unknown theme {trimmed:?}. Use a preset name (graphite, indigo, violet, rose, sunset, amber, forest, ocean, dusk, aurora) or index 0-9."
            ))
        }
    };
    Ok(crate::style::theme_preset(idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_mark(borrowed: bool, state: AgentState, needs_user: bool) -> AgentMark {
        AgentMark {
            name: "test-agent".into(),
            doing: SharedString::default(),
            state,
            needs_user,
            asking: None,
            color: ARROW_COLORS[0],
            cursor: None,
            borrowed,
            overlay: None,
            driving: Rc::new(Cell::new(state == AgentState::Working)),
        }
    }

    #[test]
    fn dedicated_and_borrowed_mark_predicates_are_mutually_exclusive() {
        let dedicated = sample_mark(false, AgentState::Working, false);
        assert!(dedicated.is_dedicated());
        assert!(!dedicated.is_borrowed());

        let borrowed = sample_mark(true, AgentState::Working, false);
        assert!(!borrowed.is_dedicated());
        assert!(borrowed.is_borrowed());

        let none: Option<AgentMark> = None;
        assert!(!none.as_ref().is_some_and(AgentMark::is_dedicated));
        assert!(!none.as_ref().is_some_and(AgentMark::is_borrowed));
        assert!(none.is_none());
    }

    #[test]
    fn agent_status_reflects_working_handoff_taken_over_and_finished_states() {
        let working = sample_mark(true, AgentState::Working, false);
        let (dot, text) = BrowserWindow::agent_status(&working);
        assert_eq!(dot, AGENT_AURORA_A);
        assert_eq!(text.as_ref(), "Agent 正在操控中");

        let handoff = sample_mark(true, AgentState::TakenOver, true);
        let (dot, text) = BrowserWindow::agent_status(&handoff);
        assert_eq!(dot, AGENT_WAIT);
        assert_eq!(text.as_ref(), "需要你介入操作");

        let taken_over = sample_mark(true, AgentState::TakenOver, false);
        let (_, text) = BrowserWindow::agent_status(&taken_over);
        assert_eq!(text.as_ref(), "你已接管页面");

        let finished = sample_mark(false, AgentState::Finished, false);
        let (_, text) = BrowserWindow::agent_status(&finished);
        assert_eq!(text.as_ref(), "Agent 已完成");
    }

    #[test]
    fn should_follow_agent_tab_decision_respects_quiet_mode() {
        // Non-quiet mode always follows.
        assert!(should_follow_agent_tab_decision(false, false, true));
        assert!(should_follow_agent_tab_decision(false, true, true));
        // Quiet mode never steals focus when window is inactive or user is on a User tab.
        assert!(!should_follow_agent_tab_decision(true, false, false));
        assert!(!should_follow_agent_tab_decision(true, true, true));
        // Quiet mode follows only when user is actively watching an agent tab in the space.
        assert!(should_follow_agent_tab_decision(true, true, false));
    }

    #[test]
    fn is_user_tab_active_recognizes_regular_and_favorite_user_tabs() {
        let tabs = [(1, super::TabOrigin::User), (2, super::TabOrigin::Agent)];
        let favorites = [(3, super::TabOrigin::User)];
        let all = || tabs.into_iter().chain(favorites);

        assert!(is_user_tab_active(Some(1), all()));
        assert!(!is_user_tab_active(Some(2), all()));
        assert!(is_user_tab_active(Some(3), all()));
        assert!(!is_user_tab_active(Some(99), all()));
        assert!(!is_user_tab_active(None, all()));
    }

    #[test]
    fn should_guard_agent_input_decision_covers_all_branches() {
        // Not working: never guard input regardless of quiet mode or active tab.
        assert!(!should_guard_agent_input_decision(false, false, false));
        assert!(!should_guard_agent_input_decision(false, false, true));
        assert!(!should_guard_agent_input_decision(false, true, false));
        assert!(!should_guard_agent_input_decision(false, true, true));

        // Working and not quiet: always guard input.
        assert!(should_guard_agent_input_decision(true, false, false));
        assert!(should_guard_agent_input_decision(true, false, true));

        // Working and quiet: guard agent tabs, never user tabs.
        assert!(should_guard_agent_input_decision(true, true, false));
        assert!(!should_guard_agent_input_decision(true, true, true));
    }

    #[test]
    fn aurora_color_helpers_blend_and_override_alpha() {
        assert_eq!(blend_rgba(0x0000_0000, 0xffff_ffff, 0.), 0x0000_0000);
        assert_eq!(blend_rgba(0x0000_0000, 0xffff_ffff, 1.), 0xffff_ffff);
        assert_eq!(with_alpha(AGENT_AURORA_A, 0x40), 0x7b9c_ff40);
    }

    #[test]
    fn profile_mode_is_reapplied_only_when_it_would_change_something() {
        use AgentProfileMode::*;
        let agents = Some(profiles::AGENTS);

        // Asked again for what it already is: nothing to do.
        assert!(profile_mode_in_place(&Ephemeral, None, &Ephemeral));
        assert!(profile_mode_in_place(&Persistent, agents, &Persistent));
        assert!(profile_mode_in_place(
            &CloneSpace(7),
            Some("clone"),
            &CloneSpace(7)
        ));

        // A space on Main (the default) asked for the shared Agents profile.
        assert!(!profile_mode_in_place(&Persistent, None, &Persistent));
        // A different mode, or a clone of a different space.
        assert!(!profile_mode_in_place(&Persistent, agents, &Ephemeral));
        assert!(!profile_mode_in_place(&Ephemeral, None, &Persistent));
        assert!(!profile_mode_in_place(
            &CloneSpace(7),
            Some("clone"),
            &CloneSpace(8)
        ));
    }

    #[test]
    fn resolve_task_profile_arg_defaults_to_main() {
        assert_eq!(
            resolve_task_profile_arg(None),
            (AgentProfileMode::Persistent, None)
        );
        assert_eq!(
            resolve_task_profile_arg(Some("".into())),
            (AgentProfileMode::Persistent, None)
        );
        assert_eq!(
            resolve_task_profile_arg(Some("ephemeral".into())),
            (AgentProfileMode::Ephemeral, None)
        );
        assert_eq!(
            resolve_task_profile_arg(Some("isolated".into())),
            (AgentProfileMode::Ephemeral, None)
        );
        assert_eq!(
            resolve_task_profile_arg(Some("persistent".into())),
            (AgentProfileMode::Persistent, Some(profiles::AGENTS.into()))
        );
        assert_eq!(
            resolve_task_profile_arg(Some("agents".into())),
            (AgentProfileMode::Persistent, Some(profiles::AGENTS.into()))
        );
        assert_eq!(
            resolve_task_profile_arg(Some("main".into())),
            (AgentProfileMode::Persistent, None)
        );
        assert_eq!(
            resolve_task_profile_arg(Some("Work".into())),
            (AgentProfileMode::Persistent, Some("Work".into()))
        );
    }

    #[test]
    fn resolve_agents_space_profile_isolates_persistent_main_default() {
        let make_control = |profile_mode, default_profile| SpaceControl {
            connection: 1,
            last_call: Instant::now(),
            created_for_task: true,
            mark: sample_mark(false, AgentState::Working, false),
            active_tab: None,
            bound_space: None,
            stashed_tabs: HashMap::new(),
            profile_mode,
            ephemeral_store: None,
            temp_profile_dir: None,
            default_profile,
            allowed_domains: None,
        };

        // Main-default persistent workspace upgrades to isolated Agents profile.
        let mut main_default = make_control(AgentProfileMode::Persistent, None);
        assert_eq!(
            resolve_agents_space_profile(&mut main_default),
            (Some(profiles::AGENTS.into()), true)
        );
        assert_eq!(main_default.default_profile, Some(profiles::AGENTS.into()));

        // Already-isolated persistent workspace stays on Agents profile without upgrading.
        let mut already_agents =
            make_control(AgentProfileMode::Persistent, Some(profiles::AGENTS.into()));
        assert_eq!(
            resolve_agents_space_profile(&mut already_agents),
            (Some(profiles::AGENTS.into()), false)
        );

        // Ephemeral workspace keeps None (isolation comes from EphemeralStore).
        let mut ephemeral = make_control(AgentProfileMode::Ephemeral, None);
        assert_eq!(resolve_agents_space_profile(&mut ephemeral), (None, false));
        assert_eq!(ephemeral.default_profile, None);

        // Cloned workspace keeps its clone profile.
        let mut cloned = make_control(AgentProfileMode::CloneSpace(7), Some("clone".into()));
        assert_eq!(
            resolve_agents_space_profile(&mut cloned),
            (Some("clone".into()), false)
        );
    }

    #[test]
    fn space_control_drop_removes_temp_profile_dir() {
        let dir =
            std::env::temp_dir().join(format!("orbit-space-control-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cookies"), b"data").unwrap();
        assert!(dir.exists());

        {
            let _control = SpaceControl {
                connection: 1,
                last_call: Instant::now(),
                created_for_task: true,
                mark: sample_mark(false, AgentState::Working, false),
                active_tab: None,
                bound_space: None,
                stashed_tabs: HashMap::new(),
                profile_mode: AgentProfileMode::CloneSpace(99),
                ephemeral_store: None,
                temp_profile_dir: Some(dir.clone()),
                default_profile: None,
                allowed_domains: None,
            };
        }

        assert!(!dir.exists());
    }

    #[test]
    fn space_is_claimable_by_allows_unclaimed_and_same_connection_only() {
        assert!(space_is_claimable_by(None, None));
        assert!(space_is_claimable_by(None, Some(7)));
        assert!(space_is_claimable_by(Some(7), Some(7)));
        assert!(!space_is_claimable_by(Some(7), None));
        assert!(!space_is_claimable_by(Some(7), Some(8)));
    }

    #[test]
    fn space_contains_tab_matches_regular_and_favorite_tabs() {
        let favorites = [10_u64, 20];
        let tabs = [30_u64, 40];
        let all = || favorites.into_iter().chain(tabs);

        assert!(space_contains_tab(all(), 10));
        assert!(space_contains_tab(all(), 30));
        assert!(!space_contains_tab(all(), 99));
        assert!(!space_contains_tab(std::iter::empty(), 10));
    }

    #[test]
    fn should_auto_name_space_only_names_unnamed_task_spaces() {
        assert!(should_auto_name_space(true, ""));
        assert!(should_auto_name_space(true, "   "));
        assert!(!should_auto_name_space(true, "Research"));
        assert!(!should_auto_name_space(false, ""));
        assert!(!should_auto_name_space(false, "   "));
        assert!(!should_auto_name_space(false, "Personal"));
    }

    #[test]
    fn check_switch_space_candidate_matches_non_task_spaces_and_detects_busy() {
        let spaces = [
            (1_u64, "Task Space", true, Some(5_u64)),
            (2_u64, "Work", false, None),
            (3_u64, "Shopping", false, Some(9_u64)),
            (4_u64, "Mine", false, Some(7_u64)),
        ];

        // Skips task spaces even if name/id matches.
        assert_eq!(
            check_switch_space_candidate(spaces.iter().copied(), "1", 7),
            SpaceClaimCheck::NotFound
        );
        assert_eq!(
            check_switch_space_candidate(spaces.iter().copied(), "Task Space", 7),
            SpaceClaimCheck::NotFound
        );

        // Matches unclaimed space by trimmed case-insensitive name or numeric id.
        assert_eq!(
            check_switch_space_candidate(spaces.iter().copied(), "  work ", 7),
            SpaceClaimCheck::Claimable {
                id: 2,
                name: "Work".to_string(),
            }
        );
        assert_eq!(
            check_switch_space_candidate(spaces.iter().copied(), "2", 7),
            SpaceClaimCheck::Claimable {
                id: 2,
                name: "Work".to_string(),
            }
        );

        // Reports Busy when claimed by another connection.
        assert_eq!(
            check_switch_space_candidate(spaces.iter().copied(), "shopping", 7),
            SpaceClaimCheck::Busy {
                name: "Shopping".to_string(),
            }
        );

        // Same caller connection can re-claim its own space.
        assert_eq!(
            check_switch_space_candidate(spaces.iter().copied(), "mine", 7),
            SpaceClaimCheck::Claimable {
                id: 4,
                name: "Mine".to_string(),
            }
        );
    }

    #[test]
    fn space_is_persisted_excludes_private_and_agent_windows() {
        assert!(space_is_persisted(false, false, true));
        assert!(!space_is_persisted(false, false, false));
        assert!(!space_is_persisted(true, false, true));
        assert!(!space_is_persisted(false, true, true));
        assert!(!space_is_persisted(true, true, true));
    }
}
