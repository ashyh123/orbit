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
    BoxShadow, Context, Entity, KeyDownEvent, MouseButton, SharedString, Transformation, Window,
};
use gpui_cef::{NavigationFilter, Webview};
use orbit_agent::scope::DomainAllowlist;

pub(crate) use super::profiles::AgentProfileMode;
use super::{profiles, BrowserWindow, Space, SpaceTheme, Tab, TabOrigin, ThemeColor};
use crate::style::{
    colors, glass, icon, window_drag_handle, TITLEBAR_HEIGHT, TRAFFIC_LIGHTS_WIDTH,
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

/// Pending high-risk action approval requested by an agent.
///
/// Fail-closed: if dropped without an explicit resolution, `Drop` sends `false`
/// on the oneshot channel so the waiting tool call is always denied.
pub(super) struct PendingApproval {
    pub(super) summary: SharedString,
    #[allow(dead_code)]
    pub(super) detail: SharedString,
    tx: Option<futures::channel::oneshot::Sender<bool>>,
}

impl PendingApproval {
    pub(super) fn new(
        summary: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        tx: futures::channel::oneshot::Sender<bool>,
    ) -> Self {
        Self {
            summary: summary.into(),
            detail: detail.into(),
            tx: Some(tx),
        }
    }

    pub(super) fn resolve(&mut self, allow: bool) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(allow);
        }
    }
}

impl Drop for PendingApproval {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(false);
        }
    }
}

/// What an agent's window knows of its agent.
pub(super) struct AgentMark {
    /// Who the agent says it is. Its own word: shown, never trusted.
    name: SharedString,
    /// Brief handoff message when the agent asks the person to intervene.
    doing: SharedString,
    pub(super) state: AgentState,
    /// True when the agent explicitly handed off for user intervention
    /// (as opposed to the user manually pressing Esc / Take over).
    pub(super) needs_user: bool,
    /// Pending confirmation prompt for a high-risk action.
    pub(super) pending_approval: Option<PendingApproval>,
    /// The color of its arrow: each agent's window has its own, so two at
    /// work are told apart at a glance.
    color: u32,
    cursor: Option<Cursor>,
    /// Whether this agent is borrowing an existing human window rather than
    /// owning a dedicated agent window.
    borrowed: bool,
    /// Native macOS CoreAnimation HUD overlay when active over a windowed page.
    pub(super) overlay: Option<gpui_cef::TakeOverOverlay>,
    /// Whether the agent is the one driving its pages now: `Working`, with a
    /// connection. Shared with its tabs' navigation filters, which let the
    /// person go anywhere while they have taken over.
    driving: Rc<Cell<bool>>,
    /// Active agent socket connection driving this window/space (`0` when detached).
    connection: u64,
}

impl AgentMark {
    /// What the agent says it is doing, or why it handed off. Its own
    /// words: shown, never trusted.
    pub(super) fn doing(&self) -> &SharedString {
        &self.doing
    }

    fn new(name: String, borrowed: bool, color: u32) -> Self {
        Self {
            name: name.into(),
            doing: SharedString::default(),
            state: AgentState::Working,
            needs_user: false,
            pending_approval: None,
            color,
            cursor: None,
            borrowed,
            overlay: None,
            driving: Rc::new(Cell::new(true)),
            connection: 0,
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

    pub(super) fn is_borrowed(&self) -> bool {
        self.borrowed
    }

    pub(super) fn hub_summary(&self) -> (String, &'static str, u32, bool, bool) {
        let agent_name = if self.name.trim().is_empty() {
            "Agent".to_string()
        } else {
            self.name.to_string()
        };
        let (state_label, state_color) = match self.state {
            AgentState::Working => ("Working", AGENT_AURORA_A),
            AgentState::TakenOver if self.needs_user => ("Needs Input", AGENT_WAIT),
            AgentState::TakenOver => ("Paused", AGENT_WAIT),
            AgentState::Finished => ("Finished", crate::style::colors().text_faint),
        };
        (
            agent_name,
            state_label,
            state_color,
            self.state == AgentState::TakenOver,
            self.needs_user,
        )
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

/// Isolation and profile-directory metadata for a space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpaceIsolationInfo {
    pub is_private: bool,
    pub is_agent_window: bool,
    pub profile: Option<String>,
    pub is_ephemeral: bool,
    pub is_clone_space: bool,
    pub vault_read_only: bool,
    pub profile_dir: Option<PathBuf>,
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
    /// Retired when `SpaceControl` is dropped: deleted once CEF has let go of
    /// it (see [`profiles::retire_clone_folder`]).
    pub(super) temp_profile_dir: Option<PathBuf>,
    /// Whether the space's credential/cookie vault is read-only for the agent.
    pub(super) vault_read_only: bool,
    /// Default profile name restored when switching back from a bound user space.
    pub(super) default_profile: Option<String>,
    /// The `allowed_domains` and `blocked_domains` the agent/policy declared,
    /// and the filter that holds its tabs here to them: see
    /// [`BrowserWindow::agent_hold_to_domains`].
    pub(super) allowed_domains: Option<(Option<DomainAllowlist>, Vec<String>, NavigationFilter)>,
    #[allow(dead_code)]
    pub(super) started_at: Instant,
    #[allow(dead_code)]
    pub(super) started_at_ms: u64,
    pub(super) explicit_name: bool,
    pub(super) task_title: Option<String>,
    pub(super) step_count: u32,
    pub(super) step_total: Option<u32>,
    pub(super) recent_steps: Vec<String>,
    pub(super) last_step: SharedString,
    pub(super) return_space_on_resume: Option<u64>,
    pub(super) handoff_seq: u64,
}

const MAX_RECENT_STEPS: usize = 8;
const MAX_TASK_TITLE_CHARS: usize = 60;

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn clean_task_title(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(MAX_TASK_TITLE_CHARS).collect();
    Some(truncated)
}

fn derive_task_title(page_title: Option<&str>, url: Option<&str>) -> Option<String> {
    crate::task_history::derive_task_title(None, page_title, url)
}

fn apply_task_title(
    space_name: &mut String,
    control: &mut SpaceControl,
    title: String,
    explicit: bool,
) {
    let Some(cleaned) = clean_task_title(&title) else {
        return;
    };
    control.task_title = Some(cleaned.clone());
    if control.created_for_task {
        *space_name = cleaned;
        if explicit {
            control.explicit_name = true;
        }
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(super) struct ActiveAgentTask {
    pub(super) space_id: u64,
    pub(super) space_index: usize,
    pub(super) space_name: String,
    pub(super) task_title: String,
    pub(super) agent_name: String,
    pub(super) icon: SharedString,
    pub(super) doing: SharedString,
    pub(super) last_step: SharedString,
    pub(super) needs_user: bool,
    pub(super) pending_approval: bool,
    pub(super) is_paused: bool,
    pub(super) created_for_task: bool,
    pub(super) step_count: u32,
    pub(super) step_total: Option<u32>,
    pub(super) handoff_seq: u64,
    pub(super) is_current: bool,
}

fn sort_active_agent_tasks(tasks: &mut [ActiveAgentTask]) {
    tasks.sort_by_key(|task| {
        let priority = if task.needs_user || task.pending_approval {
            0
        } else if !task.is_paused {
            1
        } else {
            2
        };
        (priority, task.space_index)
    });
}

impl Drop for SpaceControl {
    fn drop(&mut self) {
        // Its tabs were moved off the clone profile or closed just before,
        // and CEF closes their browsers after this returns.
        if let Some(dir) = self.temp_profile_dir.take() {
            profiles::retire_clone_folder(dir);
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

fn is_clone_profile(profile: Option<&str>) -> bool {
    profile.is_some_and(profiles::is_agent_clone)
}

/// Whether a space or any of its surviving tabs/favorites still points at a
/// temporary `CloneSpace` profile that must be migrated off before cleanup.
fn has_agent_clone_profile<'a>(
    space_profile: Option<&'a str>,
    tab_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> bool {
    is_clone_profile(space_profile) || tab_profiles.into_iter().any(is_clone_profile)
}

/// Whether any tab still uses the clone profile `clone`.
fn clone_profile_in_use<'a>(
    clone: Option<&str>,
    tab_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> bool {
    clone.is_some_and(|clone| {
        is_clone_profile(Some(clone))
            && tab_profiles
                .into_iter()
                .any(|profile| profiles::same(profile, Some(clone)))
    })
}

impl SpaceControl {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        connection: u64,
        created_for_task: bool,
        mark: AgentMark,
        active_tab: Option<u64>,
        profile_mode: AgentProfileMode,
        ephemeral_store: Option<gpui_cef::EphemeralStore>,
        default_profile: Option<String>,
        explicit_name: bool,
        task_title: Option<String>,
    ) -> Self {
        Self {
            connection,
            last_call: Instant::now(),
            created_for_task,
            mark,
            active_tab,
            bound_space: None,
            stashed_tabs: HashMap::new(),
            profile_mode,
            ephemeral_store,
            temp_profile_dir: None,
            vault_read_only: false,
            default_profile,
            allowed_domains: None,
            started_at: Instant::now(),
            started_at_ms: now_epoch_ms(),
            explicit_name,
            task_title,
            step_count: 0,
            step_total: None,
            recent_steps: Vec::new(),
            last_step: SharedString::default(),
            return_space_on_resume: None,
            handoff_seq: 0,
        }
    }

    pub(super) fn is_delegated_to_user(&self) -> bool {
        self.mark.state == AgentState::TakenOver
    }

    pub(super) fn needs_attention(&self) -> bool {
        self.mark.needs_user || self.mark.pending_approval.is_some()
    }

    pub(super) fn record_step(&mut self, step_label: &str) {
        self.step_count = self.step_count.saturating_add(1);
        let trimmed = step_label.split_whitespace().collect::<Vec<_>>().join(" ");
        if trimmed.is_empty() {
            return;
        }
        self.recent_steps.push(trimmed.clone());
        if self.recent_steps.len() > MAX_RECENT_STEPS {
            let overflow = self.recent_steps.len() - MAX_RECENT_STEPS;
            self.recent_steps.drain(0..overflow);
        }
        self.last_step = trimmed.clone().into();
        if self.mark.doing.trim().is_empty() || !self.mark.needs_user {
            self.mark.doing = trimmed.into();
        }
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

    #[cfg(test)]
    pub(super) fn for_test(created_for_task: bool) -> Self {
        Self::new(
            1,
            created_for_task,
            AgentMark::new("test".to_string(), false, 0),
            None,
            AgentProfileMode::Persistent,
            None,
            None,
            false,
            None,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentState {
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

/// Whether a space should be destroyed when agent control finishes.
fn should_destroy_finished_space(created_for_task: bool, keep_warm: bool, is_empty: bool) -> bool {
    created_for_task && !keep_warm && is_empty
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

/// Each attached Agent occupies one cell. Waiting spaces come first, as in
/// the overview, so one request never masks other work.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ToolbarAgentIndicator {
    pub count: usize,
    pub waiting: usize,
}

fn summarize_toolbar_agent_indicator(
    controlled: impl IntoIterator<Item = bool>,
) -> ToolbarAgentIndicator {
    let mut indicator = ToolbarAgentIndicator::default();
    for waiting in controlled {
        indicator.count += 1;
        indicator.waiting += usize::from(waiting);
    }
    indicator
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

    fn approval_target_control_mut(&mut self, space_id: Option<u64>) -> Option<&mut SpaceControl> {
        if let Some(idx) = space_id.and_then(|sid| self.space_index_of(sid)) {
            if self.spaces[idx].control.is_some() {
                return self.spaces[idx].control.as_mut();
            }
        }
        if self
            .spaces
            .get(self.current)
            .is_some_and(|space| space.control.is_some())
        {
            return self.spaces[self.current].control.as_mut();
        }
        if let Some(idx) = self.spaces.iter().position(|space| space.control.is_some()) {
            return self.spaces[idx].control.as_mut();
        }
        None
    }

    /// Requests user approval for a high-risk agent action, surfacing the
    /// confirmation prompt in the Liquid Glass Dynamic Island.
    pub(crate) fn agent_request_approval(
        &mut self,
        space_id: Option<u64>,
        summary: String,
        detail: String,
        tx: futures::channel::oneshot::Sender<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(control) = self.approval_target_control_mut(space_id) {
            control.mark.pending_approval = Some(PendingApproval::new(summary, detail, tx));
            control.handoff_seq = control.handoff_seq.wrapping_add(1);
        } else if let Some(mark) = self.links.agent.as_mut() {
            mark.pending_approval = Some(PendingApproval::new(summary, detail, tx));
        } else {
            let _ = tx.send(false);
            return;
        }
        self.sync_agent_island(window, cx);
        cx.notify();
    }

    /// Resolves the active Space's pending approval first, falling back to any
    /// other controlled Space or the window-level agent mark if none is active.
    pub(crate) fn agent_resolve_approval(&mut self, allow: bool, cx: &mut Context<Self>) {
        let mut resolved = false;
        if let Some(mark) = self.active_space_agent_mut() {
            if let Some(mut pending) = mark.pending_approval.take() {
                pending.resolve(allow);
                resolved = true;
            }
        }
        if !resolved {
            for space in &mut self.spaces {
                if let Some(control) = space.control.as_mut() {
                    if let Some(mut pending) = control.mark.pending_approval.take() {
                        pending.resolve(allow);
                        resolved = true;
                        break;
                    }
                }
            }
        }
        if !resolved {
            if let Some(mark) = self.links.agent.as_mut() {
                if let Some(mut pending) = mark.pending_approval.take() {
                    pending.resolve(allow);
                    resolved = true;
                }
            }
        }
        if resolved {
            cx.notify();
        }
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

    /// Recomputed on Space changes, including background handoffs and approvals.
    pub(super) fn toolbar_agent_indicator(&self) -> ToolbarAgentIndicator {
        summarize_toolbar_agent_indicator(
            self.spaces
                .iter()
                .filter_map(|s| s.control.as_ref())
                .filter(|c| c.mark.state != AgentState::Finished)
                .map(SpaceControl::needs_attention),
        )
    }

    /// Whether a space with `space_id` exists in this window (regardless of
    /// whether it is currently agent-controlled or has been released to the user).
    pub(crate) fn has_space(&self, space_id: u64) -> bool {
        self.spaces.iter().any(|space| space.id == space_id)
    }

    /// Whether `space_id` exists and has `keep_warm` enabled.
    pub(crate) fn space_is_keep_warm(&self, space_id: u64) -> bool {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .is_some_and(|space| space.keep_warm)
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
        let explicit_name = !display_name.is_empty();
        let task_title = explicit_name.then(|| display_name.clone());
        let (profile_mode, resolved_profile) = resolve_task_profile_arg(profile);
        let ephemeral_store = match profile_mode {
            AgentProfileMode::Ephemeral => gpui_cef::EphemeralStore::new(),
            AgentProfileMode::Persistent | AgentProfileMode::CloneSpace(_) => None,
        };
        let mut mark = AgentMark::new(agent_name, false, next_arrow_color());
        mark.connection = connection;
        self.spaces.push(make_agent_space(
            id,
            display_name,
            "rocket".into(),
            plain_agent_theme(),
            resolved_profile.clone(),
            Some(SpaceControl::new(
                connection,
                true,
                mark,
                None,
                profile_mode,
                ephemeral_store,
                resolved_profile,
                explicit_name,
                task_title,
            )),
        ));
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
        // The old clone profile goes only once no tab of the space is on it;
        // otherwise it is left for the sweep at the next launch.
        let old_clone_in_use = self.spaces[idx].control.as_ref().is_some_and(|control| {
            control.temp_profile_dir.is_some()
                && clone_profile_in_use(
                    control.default_profile.as_deref(),
                    self.spaces[idx]
                        .tabs
                        .iter()
                        .chain(&self.spaces[idx].favorites)
                        .map(|tab| tab.profile.as_deref()),
                )
        });
        if let Some(control) = self.spaces[idx].control.as_mut() {
            if let Some(old_dir) = control.temp_profile_dir.take() {
                if !old_clone_in_use {
                    profiles::retire_clone_folder(old_dir);
                }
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
            control.mark.connection = 0;
            control.mark.cursor = None;
            control.mark.driving.set(false);
            cx.notify();
        }
        if !self.has_active_agent_space() {
            self.evict_spare_agent_tab(cx);
        }
    }

    /// Whether the window still has at least one Space with an active agent
    /// connection (`connection != 0`).
    pub(super) fn has_active_agent_space(&self) -> bool {
        self.spaces
            .iter()
            .any(|space| space.control.as_ref().is_some_and(|c| c.connection != 0))
    }

    /// Reclaims an existing task space for a new connection (including one
    /// previously delivered as a persistent user space with `control == None`),
    /// preserving any explicit user pause (`TakenOver`).
    pub(crate) fn agent_reclaim_task_space(
        &mut self,
        space_id: u64,
        new_connection: u64,
        agent_name: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(idx) = self.spaces.iter().position(|space| space.id == space_id) else {
            return false;
        };
        if self.spaces[idx].control.is_none() {
            return self.claim_space(space_id, new_connection, agent_name, cx);
        }
        let Some(control) = self.spaces[idx].control.as_mut() else {
            return false;
        };
        control.connection = new_connection;
        control.mark.connection = new_connection;
        control.mark.name = agent_name.into();
        if control.mark.state != AgentState::TakenOver {
            control.mark.set_state(AgentState::Working);
        }
        let paused = control.mark.state == AgentState::TakenOver;
        cx.notify();
        crate::agent::set_agent_paused(new_connection, paused, cx);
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
        let mut mark = AgentMark::new(agent_name, true, color);
        mark.connection = connection;
        self.spaces[idx].control = Some(SpaceControl::new(
            connection,
            false,
            mark,
            active_tab,
            AgentProfileMode::Persistent,
            None,
            default_profile,
            false,
            None,
        ));
        cx.notify();
        true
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

        let is_empty = self.spaces[idx].tabs.is_empty()
            && self.spaces[idx].favorites.is_empty()
            && self.spaces[idx].folders.is_empty();
        let should_destroy =
            should_destroy_finished_space(created_for_task, self.spaces[idx].keep_warm, is_empty);

        if !self.is_private() {
            let mut urls: Vec<crate::task_history::TaskRunUrl> = Vec::new();
            let mut first_page_title: Option<String> = None;
            let mut first_url: Option<String> = None;
            for tab in self.spaces[idx].tabs.iter().chain(&tabs_to_drop) {
                let raw_url = tab.url(cx);
                let url = raw_url.trim().to_string();
                let title = tab.title(cx);
                if first_page_title.is_none() && !title.trim().is_empty() {
                    first_page_title = Some(title.clone());
                }
                if first_url.is_none() && !url.is_empty() {
                    first_url = Some(url.clone());
                }
                let is_http = url
                    .get(..7)
                    .is_some_and(|head| head.eq_ignore_ascii_case("http://"))
                    || url
                        .get(..8)
                        .is_some_and(|head| head.eq_ignore_ascii_case("https://"));
                if is_http
                    && urls.len() < crate::task_history::MAX_TASK_URLS
                    && !urls.iter().any(|existing| existing.url == url)
                {
                    urls.push(crate::task_history::TaskRunUrl { label: title, url });
                }
            }
            let explicit_title = control
                .task_title
                .as_deref()
                .or(deliver.name.as_deref())
                .or_else(|| {
                    let name = self.spaces[idx].name.as_str();
                    (!name.trim().is_empty()).then_some(name)
                });
            let title = crate::task_history::derive_task_title(
                explicit_title,
                first_page_title.as_deref(),
                first_url.as_deref(),
            )
            .unwrap_or_else(|| crate::i18n::t("Agent 任务", "Agent task").to_string());
            let finished_at_ms = crate::task_history::now_ms();
            let kept_count = kept_tabs.len();
            let last_step = control.last_step.trim();
            let summary = if !last_step.is_empty() {
                last_step.to_string()
            } else if should_destroy {
                crate::i18n::t("已销毁临时空间", "Temporary space cleaned up").to_string()
            } else {
                crate::i18n::tf(
                    || format!("已保留 {kept_count} 个标签页"),
                    || format!("Kept {kept_count} tabs"),
                )
            };
            let status = if should_destroy {
                crate::task_history::TaskRunStatus::Completed
            } else {
                crate::task_history::TaskRunStatus::Delivered
            };
            crate::task_history::record(crate::task_history::TaskRunRecord {
                id: format!("{finished_at_ms}-{space_id}"),
                title,
                agent_name: control.mark.name.to_string(),
                status,
                started_at_ms: control.started_at_ms,
                finished_at_ms,
                duration_secs: control.started_at.elapsed().as_secs(),
                summary,
                steps: control.recent_steps.clone(),
                urls,
                space_destroyed: should_destroy,
            });
        }

        self.discard_agent_tabs(tabs_to_drop, cx);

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
            self.ntp.remove_space(space_id);
            if notify_agent_closed {
                cx.defer(move |cx| crate::agent::on_agent_space_closed(connection, space_id, cx));
            }
            if !self.has_active_agent_space() {
                self.evict_spare_agent_tab(cx);
            }
            cx.notify();
            return FinishOutcome {
                destroyed: true,
                closed_tabs,
                kept_tabs,
            };
        }

        if has_agent_clone_profile(
            self.spaces[idx].profile.as_deref(),
            self.spaces[idx]
                .tabs
                .iter()
                .chain(&self.spaces[idx].favorites)
                .map(|tab| tab.profile.as_deref()),
        ) {
            if is_clone_profile(self.spaces[idx].profile.as_deref()) {
                self.spaces[idx].profile = None;
            }
            let mut tabs = std::mem::take(&mut self.spaces[idx].tabs);
            for tab in &mut tabs {
                if is_clone_profile(tab.profile.as_deref()) {
                    self.change_tab_profile(tab, None, cx);
                }
            }
            let mut favorites = std::mem::take(&mut self.spaces[idx].favorites);
            for tab in &mut favorites {
                if is_clone_profile(tab.profile.as_deref()) {
                    self.change_tab_profile(tab, None, cx);
                }
            }
            let space = &mut self.spaces[idx];
            space.tabs = tabs;
            space.favorites = favorites;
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
        let delivered_tab_ids: Vec<u64> = self.spaces[idx]
            .favorites
            .iter()
            .chain(&self.spaces[idx].tabs)
            .map(|tab| tab.id)
            .collect();
        for tab_id in delivered_tab_ids {
            if self.shows_tab(tab_id) {
                self.mark_tab_active(tab_id);
            } else {
                self.mark_tab_woken(tab_id);
            }
        }
        self.save_spaces(cx);
        if notify_agent_closed {
            cx.defer(move |cx| crate::agent::on_agent_space_closed(connection, space_id, cx));
        }
        if !self.has_active_agent_space() {
            self.evict_spare_agent_tab(cx);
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
        self.sidebar.show_sidebar = false;
        self.links.agent = Some(AgentMark::new(name, false, next_arrow_color()));
        self.spaces = vec![make_agent_space(
            crate::prefs::new_space_id(),
            "Agents".into(),
            "rocket".into(),
            plain_agent_theme(),
            Some(profiles::AGENTS.into()),
            None,
        )];
        self.current = 0;
    }

    /// Associates a standalone agent window's mark with `connection` so
    /// pause/resume toggles sync `FastRouter` immediately.
    pub(crate) fn set_agent_connection(&mut self, connection: u64) {
        if let Some(agent) = self.links.agent.as_mut() {
            agent.connection = connection;
        }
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
            // With its tab gone and nothing of its own to fall back on, the
            // agent gets a new tab rather than one of the person's.
            if let Some(id) = self.agent_tab(Some(sid), None) {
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
        let tab_profile = self
            .all_tabs()
            .find(|t| t.id == id)
            .and_then(|t| t.profile.clone());
        let eligible = !self.is_private()
            && self.spaces[idx].control.as_ref().is_some_and(|control| {
                profiles::is_spare_tab_eligible(
                    false,
                    &control.profile_mode,
                    tab_profile.as_deref(),
                )
            });
        let target_profile = profiles::spare_profile_key(tab_profile.as_deref());
        let claimed = if eligible
            && self
                .idle
                .spare_agent_tab
                .as_ref()
                .is_some_and(|spare| spare.profile == target_profile)
        {
            self.idle.spare_agent_tab.take()
        } else {
            None
        };
        if let Some(spare) = claimed {
            let webview = spare.webview;
            webview
                .read(cx)
                .set_adblock_enabled(self.effective_space_adblock(sid));
            let filter = self.agent_nav_filter_for_tab(id);
            webview.read(cx).set_navigation_filter(filter);
            Self::watch_webview(id, &webview, window, cx);
            if let Some(tab) = self.tab_mut(id) {
                tab.webview = Some(webview.clone());
                tab.favicon_version = 0;
            }
            webview.read(cx).load_url(url);
        } else {
            self.load_osr_tab_when_ready(id, window, cx);
        }
        if self.should_follow_agent_tab(idx, window) {
            self.activate(id, window, cx);
        } else {
            cx.notify();
        }
        // Spare tab pre-warming is disabled: spawning an extra `about:blank` CEF
        // renderer per `agent_open` accumulates renderer RSS across cycles.
        let _ = eligible;
        Some(id)
    }

    /// Holds the agent's own tabs in `space_id` to `allowed` and `blocked`
    /// (`None` / empty lets them go anywhere): a main frame going elsewhere is
    /// stopped, whether a link, a script or a redirect sends it, and so is a
    /// popup, while the agent drives. Tabs made later take the filter as their
    /// page is built ([`Self::agent_nav_filter_for_tab`]), and popups from
    /// their opener. The person's own tabs in a space the agent took over are
    /// not held. A fallback agent window (`space_id` `None`) is not held
    /// either: the agent's calls are still checked.
    pub(crate) fn agent_hold_to_domains(
        &mut self,
        space_id: Option<u64>,
        allowed: Option<&DomainAllowlist>,
        blocked: &[String],
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = space_id.and_then(|sid| self.space_index_of(sid)) else {
            return;
        };
        let space = &mut self.spaces[idx];
        let Some(control) = space.control.as_mut() else {
            return;
        };
        let needs_filter = allowed.is_some() || !blocked.is_empty();
        let unchanged = match (&control.allowed_domains, needs_filter) {
            (None, false) => true,
            (Some((held_allowed, held_blocked, _)), true) => {
                held_allowed.as_ref() == allowed && held_blocked.as_slice() == blocked
            }
            _ => false,
        };
        if !unchanged {
            control.allowed_domains = if needs_filter {
                let driving = Rc::clone(&control.mark.driving);
                let domains = allowed.cloned();
                let blocked_list = blocked.to_vec();
                let filter: NavigationFilter = Rc::new(move |url: &str| {
                    if !driving.get() {
                        return true;
                    }
                    if !blocked_list.is_empty()
                        && crate::agent::policy::host_matches(url, &blocked_list)
                    {
                        return false;
                    }
                    if let Some(ref allow) = domains {
                        if !allow.allows(url) {
                            return false;
                        }
                    }
                    true
                });
                Some((allowed.cloned(), blocked.to_vec(), filter))
            } else {
                None
            };
        }
        let filter = control
            .allowed_domains
            .as_ref()
            .map(|(_, _, filter)| Rc::clone(filter));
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
        let (_, _, filter) = space.control.as_ref()?.allowed_domains.as_ref()?;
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

    /// The tab an agent means: the one it named, or the one it last went to
    /// itself. What the person clicks on is not it.
    pub(crate) fn agent_tab(&self, space_id: Option<u64>, tab: Option<u64>) -> Option<u64> {
        match space_id {
            Some(sid) => {
                let idx = self.space_index_of(sid)?;
                let space = &self.spaces[idx];
                let id = match tab {
                    Some(named) => named,
                    None => agent_default_tab(
                        space.control.as_ref().and_then(|c| c.active_tab),
                        space.tabs.iter().map(|t| (t.id, t.origin)),
                        space.favorites.iter().map(|t| t.id),
                    )?,
                };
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

    fn agent_page_inner(
        &mut self,
        space_id: Option<u64>,
        tab: u64,
        follow_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Webview>> {
        let Some(sid) = space_id else {
            self.index_of(tab)?;
            if !follow_active {
                if let Some(page) = self.page_of(tab) {
                    page.read(cx).unfreeze();
                    return Some(page);
                }
            }
            if !follow_active || self.active != Some(tab) || self.page_of(tab).is_none() {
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
        if follow_active {
            let mut retargeted = false;
            if let Some(control) = self.spaces[idx].control.as_mut() {
                if control.active_tab != Some(tab) {
                    control.active_tab = Some(tab);
                    control.mark.cursor = None;
                    retargeted = true;
                }
            }
            self.spaces[idx].last_active = Some(tab);
            // The agent may have just come onto the tab the person is on,
            // or left it: the shield over it follows.
            if retargeted && self.current == idx {
                self.sync_current_takeover_overlay(window, cx);
                cx.notify();
            }
            if self.should_follow_agent_tab(idx, window) {
                if self.page_of(tab).is_none() {
                    self.load_osr_tab_when_ready(tab, window, cx);
                }
                if self.active != Some(tab) || self.page_of(tab).is_none() {
                    self.activate(tab, window, cx);
                }
                return self.page_of(tab);
            }
        }
        if let Some(page) = self.page_of(tab) {
            page.read(cx).unfreeze();
            return Some(page);
        }
        self.load_osr_tab_when_ready(tab, window, cx)
    }

    /// A tab's page, loading it first if it has gone to sleep.
    pub(crate) fn agent_page(
        &mut self,
        space_id: Option<u64>,
        tab: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Webview>> {
        self.agent_page_inner(space_id, tab, true, window, cx)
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
        self.agent_page_inner(space_id, tab, false, window, cx)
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
        let space = &self.spaces[idx];
        let Some(closing) = space
            .tabs
            .iter()
            .map(|t| (t, false))
            .chain(space.favorites.iter().map(|t| (t, true)))
            .find(|(t, _)| t.id == tab)
        else {
            return false;
        };
        let (closing, favorite) = closing;
        if agent_close_is_users(closing.origin, closing.pinned, favorite) {
            // The person's tab: closed as Cmd-W closes it, so Cmd-Shift-T and
            // Cmd-Z bring it back and a pinned one only unloads. Its page is
            // not asked first: a "Leave site?" would hold the agent's call
            // open on the person and bring the tab to the front.
            release_agent_hold(closing, false, cx);
            self.close_tab_without_asking(tab, window, cx);
            let next_tab = self.spaces[idx]
                .tabs
                .iter()
                .rev()
                .map(|t| t.id)
                .find(|id| *id != tab);
            if let Some(control) = self.spaces[idx].control.as_mut() {
                if control.active_tab == Some(tab) {
                    control.active_tab = next_tab;
                }
                control.mark.cursor = None;
            }
            if self.spaces[idx].last_active == Some(tab) {
                self.spaces[idx].last_active = next_tab;
            }
            self.save_spaces(cx);
            self.sync_current_takeover_overlay(window, cx);
            cx.notify();
            return true;
        }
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
            agent.set_state(AgentState::Finished);
            if let Some(mut overlay) = agent.overlay.take() {
                overlay.detach();
            }
        }
        self.close_agent_island(cx);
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
    /// window or any of its tabs.
    #[allow(dead_code)]
    pub(crate) fn agent_detach_borrowed(&mut self, cx: &mut Context<Self>) {
        if let Some(mut agent) = self.links.agent.take() {
            if let Some(mut overlay) = agent.overlay.take() {
                overlay.detach();
            }
        }
        self.close_agent_island(cx);
        cx.notify();
    }

    /// Moves the agent into one of the person's spaces, or back to the Agents
    /// space. For an ephemeral Agent Space, swaps its active profile and
    /// stashed tab list so each logical space stays cookie- and tab-isolated
    /// while remaining a single Agent Space in the host window. Returns `true`
    /// when the logical space binding or tab set changed.
    pub(crate) fn agent_enters(
        &mut self,
        space_id: Option<u64>,
        space: Option<&crate::prefs::SavedSpace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(sid) = space_id {
            let Some(idx) = self.space_index_of(sid) else {
                return false;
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
                    self.discard_agent_tabs(old_tabs, cx);
                    self.spaces[idx].last_active = None;
                    if self.current == idx {
                        self.active = None;
                        self.close_find(window, cx);
                    }
                }
                self.agent_cursor_goes(Some(sid));
                cx.notify();
                return upgraded;
            }
            let prev_tabs = std::mem::take(&mut self.spaces[idx].tabs);
            for tab in &prev_tabs {
                if let Some(webview) = &tab.webview {
                    webview.read(cx).set_hidden(true);
                }
            }
            let (next_tabs, next_active, agents_profile, dropped_tabs) = {
                let Some(control) = self.spaces[idx].control.as_mut() else {
                    self.spaces[idx].tabs = prev_tabs;
                    return false;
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
            self.discard_agent_tabs(dropped_tabs, cx);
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
            return true;
        }
        let index = match space {
            None => 0,
            Some(saved) => match self.spaces.iter().position(|space| space.id == saved.id) {
                Some(index) => index,
                None => {
                    self.spaces.push(make_agent_space(
                        saved.id,
                        saved.name.clone(),
                        saved.icon.clone(),
                        saved.theme.clone(),
                        saved.profile.clone(),
                        None,
                    ));
                    self.spaces.len() - 1
                }
            },
        };
        self.agent_cursor_goes(None);
        let changed = index != self.current;
        if changed {
            self.enter_space(index, None, window, cx);
        }
        cx.notify();
        changed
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

    /// The dot color and calm status label shown in the bottom control dock.
    #[cfg(test)]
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
    pub(super) fn agent_stop(&mut self, cx: &mut Context<Self>) {
        self.agent_resolve_approval(false, cx);
        let mut paused_conn = None;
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
                paused_conn = Some(agent.connection);
                cx.notify();
            }
        }
        if let Some(conn) = paused_conn {
            crate::agent::set_agent_paused(conn, true, cx);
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

    /// Whether the tab showing is the one the agent of this Space is on.
    fn agent_on_shown_tab(&self) -> bool {
        let Some(shown) = self.active else {
            return false;
        };
        match self
            .spaces
            .get(self.current)
            .and_then(|s| s.control.as_ref())
        {
            Some(control) => control.active_tab.is_some_and(|target| {
                target == shown || self.links.splits.together(Some(shown), target)
            }),
            // A window an agent has to itself: what shows is what it uses.
            None => self.links.agent.is_some(),
        }
    }

    /// Whether to shield the page showing, were the agent working.
    fn agent_shield_if_working(&self) -> bool {
        should_guard_agent_input_decision(
            true,
            crate::settings::current().agents_quiet,
            self.active_tab_is_user_tab(),
            self.agent_on_shown_tab(),
        )
    }

    fn should_guard_agent_input(&self) -> bool {
        self.agent_is_working() && self.agent_shield_if_working()
    }

    pub(super) fn should_show_agent_chrome_on_active_tab(&self) -> bool {
        should_show_agent_page_chrome(
            self.agent_on_shown_tab(),
            self.is_agent(),
            crate::settings::current().agents_quiet,
            self.active_tab_is_user_tab(),
        )
    }

    pub(super) fn should_show_agent_island_on_active_tab(&self, agent: &AgentMark) -> bool {
        let urgent_prompt = agent.pending_approval.is_some() || agent.needs_user;
        should_show_agent_island(
            self.agent_on_shown_tab(),
            self.is_agent(),
            crate::settings::current().agents_quiet,
            self.active_tab_is_user_tab(),
            urgent_prompt,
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
        let mut paused_conn = None;
        if let Some(sid) = space_id {
            if let Some(idx) = self.space_index_of(sid) {
                if let Some(control) = self.spaces[idx].control.as_mut() {
                    if control.mark.state != AgentState::Finished {
                        let was_needs_user = control.mark.needs_user;
                        control.mark.set_state(AgentState::TakenOver);
                        control.mark.needs_user = true;
                        if !was_needs_user {
                            control.handoff_seq = control.handoff_seq.wrapping_add(1);
                        }
                        control.mark.cursor = None;
                        control.mark.doing = reason.trim().to_string().into();
                        paused_conn = Some(control.mark.connection);
                    }
                }
            }
        } else if let Some(agent) = self.agent_mark_for_mut(space_id) {
            if agent.state != AgentState::Finished {
                agent.set_state(AgentState::TakenOver);
                agent.needs_user = true;
                agent.cursor = None;
                agent.doing = reason.trim().to_string().into();
                paused_conn = Some(agent.connection);
            }
        }
        if let Some(conn) = paused_conn {
            crate::agent::set_agent_paused(conn, true, cx);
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
    pub(super) fn agent_resume(&mut self, cx: &mut Context<Self>) {
        let guard_input = self.agent_shield_if_working();
        let mut resumed_conn = None;
        if let Some(agent) = self.active_space_agent_mut() {
            if agent.state == AgentState::TakenOver {
                agent.set_state(AgentState::Working);
                agent.needs_user = false;
                agent.doing = SharedString::default();
                if let Some(overlay) = agent.overlay.as_ref() {
                    overlay.set_intent("", agent.color >> 8, false);
                    overlay.set_input_shield(guard_input);
                }
                resumed_conn = Some(agent.connection);
                cx.notify();
            }
        }
        if let Some(conn) = resumed_conn {
            crate::agent::set_agent_paused(conn, false, cx);
        }
    }

    #[allow(dead_code)]
    pub(super) fn active_agent_tasks(&self) -> Vec<ActiveAgentTask> {
        let mut tasks = Vec::new();
        for (idx, space) in self.spaces.iter().enumerate() {
            let Some(control) = space.control.as_ref() else {
                continue;
            };
            if control.mark.state == AgentState::Finished {
                continue;
            }
            let agent_name = if control.mark.name.trim().is_empty() {
                "Agent".to_string()
            } else {
                control.mark.name.to_string()
            };
            let task_title = control
                .task_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let name = space.name.trim();
                    (!name.is_empty()).then(|| name.to_string())
                })
                .unwrap_or_else(|| agent_name.clone());
            tasks.push(ActiveAgentTask {
                space_id: space.id,
                space_index: idx,
                space_name: space.name.clone(),
                task_title,
                agent_name,
                icon: space.icon.clone().into(),
                doing: control.mark.doing.clone(),
                last_step: control.last_step.clone(),
                needs_user: control.mark.needs_user,
                pending_approval: control.mark.pending_approval.is_some(),
                is_paused: control.mark.state == AgentState::TakenOver,
                created_for_task: control.created_for_task,
                step_count: control.step_count,
                step_total: control.step_total,
                handoff_seq: control.handoff_seq,
                is_current: idx == self.current,
            });
        }
        sort_active_agent_tasks(&mut tasks);
        tasks
    }

    pub(crate) fn note_agent_step(
        &mut self,
        space_id: u64,
        step_label: impl Into<String>,
        page_title: Option<&str>,
        url: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.space_index_of(space_id) else {
            return;
        };
        let space = &mut self.spaces[idx];
        let Some(control) = space.control.as_mut() else {
            return;
        };
        let label = step_label.into();
        control.record_step(&label);
        if control.created_for_task && !control.explicit_name {
            if let Some(derived) = derive_task_title(page_title, url) {
                space.name = derived.clone();
                control.task_title = Some(derived);
            }
        }
        cx.notify();
    }

    pub(crate) fn set_agent_task_title(
        &mut self,
        space_id: u64,
        title: String,
        explicit: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.space_index_of(space_id) else {
            return;
        };
        let space = &mut self.spaces[idx];
        let Some(control) = space.control.as_mut() else {
            return;
        };
        apply_task_title(&mut space.name, control, title, explicit);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(super) fn jump_to_agent_space(
        &mut self,
        space_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target_idx) = self.space_index_of(space_id) else {
            return;
        };
        let current_user_space = self
            .spaces
            .get(self.current)
            .filter(|space| space.control.is_none() && space.id != space_id)
            .map(|space| space.id);
        if let Some(user_space_id) = current_user_space {
            self.last_user_space = Some(user_space_id);
            if let Some(control) = self.spaces[target_idx].control.as_mut() {
                control.return_space_on_resume = Some(user_space_id);
            }
        }
        self.enter_space(target_idx, None, window, cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(super) fn agent_resume_with_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current_info = self.spaces.get(self.current).and_then(|space| {
            let control = space.control.as_ref()?;
            if control.mark.state != AgentState::TakenOver {
                return None;
            }
            Some((
                space.id,
                control.mark.needs_user,
                control.return_space_on_resume,
            ))
        });
        self.agent_resume(cx);
        let Some((current_space_id, had_needs_user, return_space_id)) = current_info else {
            return;
        };
        if !had_needs_user {
            return;
        }
        if let Some(control) = self.spaces[self.current].control.as_mut() {
            control.return_space_on_resume = None;
        }
        let Some(ret_id) = return_space_id.filter(|&id| id != current_space_id) else {
            return;
        };
        let Some(ret_idx) = self.space_index_of(ret_id) else {
            return;
        };
        let name = self.spaces[ret_idx].name.clone();
        self.enter_space(ret_idx, None, window, cx);
        self.show_toast(
            crate::i18n::tf(
                || format!("已交还控制权，回到「{name}」"),
                || format!("Resumed agent, returned to \"{name}\""),
            ),
            cx,
        );
    }

    /// Toggles pause (`Working` <-> `TakenOver`) for a specific agent-controlled `space_id`.
    pub(super) fn toggle_agent_pause_for_space(&mut self, space_id: u64, cx: &mut Context<Self>) {
        let Some(idx) = self.space_index_of(space_id) else {
            return;
        };
        let is_working = self.spaces[idx]
            .control
            .as_ref()
            .is_some_and(|c| c.mark.state == AgentState::Working);
        let mut synced_pause = None;
        if is_working {
            if let Some(control) = self.spaces[idx].control.as_mut() {
                control.mark.set_state(AgentState::TakenOver);
                control.mark.needs_user = false;
                control.mark.doing = SharedString::default();
                control.mark.cursor = None;
                if let Some(overlay) = control.mark.overlay.as_ref() {
                    overlay.set_intent("", control.mark.color >> 8, true);
                    overlay.set_input_shield(false);
                }
                synced_pause = Some((control.connection, true));
                cx.notify();
            }
        } else {
            let guard_input = self.agent_shield_if_working();
            if let Some(control) = self.spaces[idx].control.as_mut() {
                if control.mark.state == AgentState::TakenOver {
                    control.mark.set_state(AgentState::Working);
                    control.mark.needs_user = false;
                    control.mark.doing = SharedString::default();
                    if let Some(overlay) = control.mark.overlay.as_ref() {
                        overlay.set_intent("", control.mark.color >> 8, false);
                        overlay.set_input_shield(guard_input);
                    }
                    synced_pause = Some((control.connection, false));
                    cx.notify();
                }
            }
        }
        if let Some((conn, paused)) = synced_pause {
            crate::agent::set_agent_paused(conn, paused, cx);
        }
    }

    /// Stops agent control over `space_id` from the Hub Agents tab.
    pub(super) fn stop_agent_space_from_hub(
        &mut self,
        space_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.space_index_of(space_id) else {
            return;
        };
        let created_for_task = self.spaces[idx]
            .control
            .as_ref()
            .is_some_and(|c| c.created_for_task);
        let keep = if created_for_task {
            Keep::None
        } else {
            Keep::All
        };
        self.finish_agent_space(space_id, keep, true, window, cx);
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
            let guard_input = self.agent_shield_if_working();
            let mut resumed_conn = None;
            if let Some(control) = self.spaces[idx].control.as_mut() {
                control.mark.set_state(AgentState::Working);
                control.mark.needs_user = false;
                control.mark.doing = SharedString::default();
                if let Some(overlay) = control.mark.overlay.as_ref() {
                    overlay.set_intent("", control.mark.color >> 8, false);
                    overlay.set_input_shield(guard_input);
                }
                resumed_conn = Some(control.connection);
            }
            if let Some(conn) = resumed_conn {
                crate::agent::set_agent_paused(conn, false, cx);
            }
            cx.notify();
            return Some(sid);
        }
        None
    }

    /// Syncs the native `TakeOverOverlay` for the currently visible space.
    pub(crate) fn sync_current_takeover_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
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
        cx: &mut Context<Self>,
    ) {
        self.sync_agent_island(window, cx);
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
        let shield_if_working = self.agent_shield_if_working();
        let show_chrome = self.should_show_agent_chrome_on_active_tab();

        let mark = match space_id {
            Some(sid) => self
                .space_index_of(sid)
                .and_then(|idx| self.spaces[idx].control.as_mut().map(|c| &mut c.mark)),
            None => self.links.agent.as_mut(),
        };
        let Some(mark) = mark else {
            return;
        };
        if !target_is_current || !windowed || !show_chrome {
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
            let working_shield = mark.state == AgentState::Working && shield_if_working;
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
        if target_is_current && !self.should_show_agent_chrome_on_active_tab() {
            if let Some(overlay) = self
                .agent_mark_for(space_id)
                .and_then(|mark| mark.overlay.as_ref())
            {
                overlay.set_visible(false);
            }
            return;
        }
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
    /// page hears the key: always while it works, shield or no shield, as
    /// the dock says.
    pub(super) fn agent_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let held = event.keystroke.modifiers;
        if !held.modified()
            && event.keystroke.key == "escape"
            && self
                .active_space_agent()
                .is_some_and(|agent| agent.pending_approval.is_some())
        {
            self.agent_resolve_approval(false, cx);
            cx.stop_propagation();
            return;
        }
        if !self.agent_is_working() {
            return;
        }
        if !held.modified()
            && event.keystroke.key == "escape"
            && self.should_show_agent_chrome_on_active_tab()
        {
            self.agent_stop(cx);
            cx.stop_propagation();
            return;
        }
        if !self.agent_shield_if_working() {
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
        self.nudge_agent_island(cx);
        self.show_toast(
            crate::i18n::t(
                "界面已锁定 · 点击「接管」或按 ESC",
                "Locked · Click Take Over or press ESC",
            ),
            cx,
        );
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
        if !self.should_show_agent_chrome_on_active_tab() {
            return content;
        }
        let Some(agent) = self.active_space_agent() else {
            return content;
        };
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
                        .with_easing(gpui::ease_in_out)
                        .with_max_fps(super::PULSE_FPS),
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
                        .with_easing(gpui::ease_in_out)
                        .with_max_fps(super::PULSE_FPS),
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

    /// Opens what a finished agent left showing in the person's own window,
    /// in front, as a tab of theirs: loaded again there, signed in as they
    /// are and not as the agent was.
    pub(super) fn agent_page_to_person(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.active_tab().map(|tab| tab.url(cx)) else {
            return;
        };
        cx.defer(move |cx| super::open_urls(vec![url], cx));
    }

    /// The agent's cursor, over its page. It takes no clicks: the pointer
    /// goes through it to the page.
    pub(super) fn render_agent_cursor(&self) -> Option<AnyElement> {
        let show_chrome = self.should_show_agent_chrome_on_active_tab();
        for (i, space) in self.spaces.iter().enumerate() {
            if i != self.current || !show_chrome {
                if let Some(overlay) = space
                    .control
                    .as_ref()
                    .and_then(|control| control.mark.overlay.as_ref())
                {
                    overlay.set_visible(false);
                }
            }
        }
        if !show_chrome {
            return None;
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
                    .with_easing(gpui::ease_in_out)
                    .with_max_fps(super::MOTION_FPS),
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

/// Whether the person's clicks and keys stay off the page showing while the
/// agent works in this Space. Esc pauses a working agent whatever this says.
///
/// Quiet mode only keeps the agent from moving the person or the focus about.
/// It lets the person go on using a tab of theirs while the agent works on
/// another tab behind it; but on the tab the agent is on, two hands would undo
/// each other, so that one is shielded, quiet or not.
fn should_guard_agent_input_decision(
    is_working: bool,
    agents_quiet: bool,
    active_is_user_tab: bool,
    agent_on_shown_tab: bool,
) -> bool {
    if !is_working {
        return false;
    }
    !agents_quiet || agent_on_shown_tab || !active_is_user_tab
}

/// Whether agent page chrome (aurora frame, virtual/native cursor, and plain
/// Esc stop shortcut) should be shown on the currently displayed tab.
///
/// Stays aligned with [`should_guard_agent_input_decision`] so a shielded tab
/// (including secondary `TabOrigin::Agent` tabs) never hides its aurora frame,
/// Dynamic Island, or `Esc` recovery path.
fn should_show_agent_page_chrome(
    on_shown_tab: bool,
    is_agent_window: bool,
    agents_quiet: bool,
    active_is_user_tab: bool,
) -> bool {
    is_agent_window
        || should_guard_agent_input_decision(true, agents_quiet, active_is_user_tab, on_shown_tab)
}

/// Whether the floating Dynamic Island should be shown on the currently
/// displayed tab. Urgent prompts (approval requests or handoffs needing the
/// user) stay visible regardless of which tab is showing.
fn should_show_agent_island(
    on_shown_tab: bool,
    is_agent_window: bool,
    agents_quiet: bool,
    active_is_user_tab: bool,
    urgent_prompt: bool,
) -> bool {
    urgent_prompt
        || should_show_agent_page_chrome(
            on_shown_tab,
            is_agent_window,
            agents_quiet,
            active_is_user_tab,
        )
}

/// The tab an agent's call means when it names none. `remembered` is the
/// last tab the agent itself went to. When the person has closed it, the
/// agent's newest tab of its own stands in, never one of the person's; with
/// none, there is no tab to act on. An agent yet to pick one (just after
/// `take_over`) gets the first tab, as before.
fn agent_default_tab(
    remembered: Option<u64>,
    tabs: impl IntoIterator<Item = (u64, super::TabOrigin)>,
    favorites: impl IntoIterator<Item = u64>,
) -> Option<u64> {
    let tabs: Vec<(u64, super::TabOrigin)> = tabs.into_iter().collect();
    let mut favorites = favorites.into_iter();
    match remembered {
        Some(id) => {
            if tabs.iter().any(|(tab, _)| *tab == id) || favorites.any(|fav| fav == id) {
                return Some(id);
            }
            tabs.iter()
                .rev()
                .find(|(_, origin)| *origin == super::TabOrigin::Agent)
                .map(|(id, _)| *id)
        }
        None => tabs.first().map(|(id, _)| *id).or_else(|| favorites.next()),
    }
}

/// Whether an agent's `close_tab` on this tab must close it as the person's
/// Cmd-W would: undoable, and a pinned tab or favorite only unloaded. Only a
/// plain tab the agent opened itself may simply go.
fn agent_close_is_users(origin: super::TabOrigin, pinned: bool, favorite: bool) -> bool {
    origin == super::TabOrigin::User || pinned || favorite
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
            "keep_warm": space.keep_warm,
            "persisted": space_is_persisted(self.is_private(), self.is_agent(), space.should_persist()),
        }))
    }

    /// Enables or disables `keep_warm` for a space, persisting the change.
    pub(crate) fn agent_space_set_warm(
        &mut self,
        space_id: u64,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let space = self
            .spaces
            .iter_mut()
            .find(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))?;
        space.keep_warm = enabled;
        self.save_spaces(cx);
        cx.notify();
        Ok(enabled)
    }

    /// Marks an agent-controlled space's vault as read-only (e.g. `vault: "read_only"` on `CloneSpace`).
    pub(crate) fn set_agent_vault_read_only(&mut self, space_id: Option<u64>, read_only: bool) {
        let idx = match space_id {
            Some(id) => self.space_index_of(id),
            None => Some(self.current),
        };
        if let Some(control) = idx
            .and_then(|i| self.spaces.get_mut(i))
            .and_then(|s| s.control.as_mut())
        {
            control.vault_read_only = read_only;
        }
    }

    /// Returns isolation and profile directory metadata for a space.
    pub(crate) fn agent_space_isolation_info(&self, space_id: Option<u64>) -> SpaceIsolationInfo {
        let is_private = self.is_private();
        let is_agent_window = self.is_agent();
        let space = match space_id {
            Some(id) => self.spaces.iter().find(|s| s.id == id),
            None => self.spaces.get(self.current),
        };
        let profile = space.and_then(|s| s.profile.clone());
        let control = space.and_then(|s| s.control.as_ref());
        let is_ephemeral = control.is_some_and(|c| c.profile_mode == AgentProfileMode::Ephemeral);
        let is_clone_space =
            control.is_some_and(|c| matches!(c.profile_mode, AgentProfileMode::CloneSpace(_)));
        let vault_read_only = control.is_some_and(|c| c.vault_read_only);
        let profile_dir = if is_private || is_ephemeral || is_agent_window {
            None
        } else if let Some(dir) = control.and_then(|c| c.temp_profile_dir.clone()) {
            Some(dir)
        } else {
            crate::prefs::profile_dir().map(|root| match profile.as_deref() {
                Some(name) if !name.is_empty() => root.join(profiles::folder_name(name)),
                _ => root.join("Default"),
            })
        };
        SpaceIsolationInfo {
            is_private,
            is_agent_window,
            profile,
            is_ephemeral,
            is_clone_space,
            vault_read_only,
            profile_dir,
        }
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
        self.spaces.push(make_agent_space(
            id,
            trimmed.to_string(),
            String::new(),
            space_theme,
            resolved_profile,
            None,
        ));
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

    fn space_tab_ids(&self, space_id: u64, loaded: bool) -> Vec<u64> {
        self.spaces
            .iter()
            .find(|s| s.id == space_id)
            .map(|s| {
                s.tabs
                    .iter()
                    .chain(s.favorites.iter())
                    .filter(|t| t.webview.is_some() == loaded)
                    .map(|t| t.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Sleeps loaded background tabs in `space_id`, returning how many slept.
    pub(crate) fn agent_space_suspend(&mut self, space_id: u64, cx: &mut Context<Self>) -> usize {
        let mut count = 0;
        for id in self.space_tab_ids(space_id, true) {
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
        let mut count = 0;
        for id in self.space_tab_ids(space_id, false) {
            if self.profile_ready_for(id, window, cx) {
                self.load_tab(id, false, window, cx);
                if self.shows_tab(id) {
                    self.mark_tab_active(id);
                } else {
                    self.mark_tab_woken(id);
                }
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

    fn space_index_or_err(&self, space_id: u64) -> Result<usize, String> {
        self.spaces
            .iter()
            .position(|s| s.id == space_id)
            .ok_or_else(|| format!("No space with id {space_id}."))
    }

    fn insert_at_pinned_boundary(&mut self, space_idx: usize, mut tab: Tab, pinned: bool) {
        tab.pinned = pinned;
        tab.folder = None;
        let boundary = self.spaces[space_idx].pinned_count();
        self.spaces[space_idx].tabs.insert(boundary, tab);
    }

    /// Pins or unpins `tab_id` in `space_id`.
    pub(crate) fn agent_set_pin(
        &mut self,
        space_id: u64,
        tab_id: u64,
        pinned: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let space_idx = self.space_index_or_err(space_id)?;
        if !pinned {
            if let Some(fav_idx) = self.spaces[space_idx]
                .favorites
                .iter()
                .position(|t| t.id == tab_id)
            {
                let tab = self.spaces[space_idx].favorites.remove(fav_idx);
                self.insert_at_pinned_boundary(space_idx, tab, false);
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
        if pinned {
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        }
        self.insert_at_pinned_boundary(space_idx, tab, pinned);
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
        let space_idx = self.space_index_or_err(space_id)?;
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
            let tab = self.spaces[space_idx].favorites.remove(fav_idx);
            self.insert_at_pinned_boundary(space_idx, tab, true);
        }
        self.save_spaces(cx);
        cx.notify();
        Ok(())
    }
}

fn plain_agent_theme() -> SpaceTheme {
    SpaceTheme {
        colors: vec![ThemeColor {
            hue: 0.,
            saturation: 0.,
        }],
        intensity: 0.,
        grain: false,
    }
}

fn make_agent_space(
    id: u64,
    name: String,
    icon: String,
    theme: SpaceTheme,
    profile: Option<String>,
    control: Option<SpaceControl>,
) -> Space {
    Space {
        id,
        name,
        icon,
        theme,
        tabs: Vec::new(),
        favorites: Vec::new(),
        last_active: None,
        pins_collapsed: false,
        keep_warm: false,
        folders: Vec::new(),
        profile,
        control,
        delivered_unread: false,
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
            ));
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
            color: ARROW_COLORS[0],
            cursor: None,
            borrowed,
            overlay: None,
            driving: Rc::new(Cell::new(state == AgentState::Working)),
            connection: 0,
            pending_approval: None,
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
        // (working, quiet, active_is_user_tab, agent_on_shown_tab)
        for quiet in [false, true] {
            for user_tab in [false, true] {
                for on_shown in [false, true] {
                    // Not working: never shielded.
                    assert!(!should_guard_agent_input_decision(
                        false, quiet, user_tab, on_shown
                    ));
                    // Not quiet: the agent may move tabs under the person.
                    assert!(should_guard_agent_input_decision(
                        true, false, user_tab, on_shown
                    ));
                }
            }
        }
        // Quiet, agent on the tab the person sees: shielded, the person's tab
        // or not, so two hands never type into one field.
        assert!(should_guard_agent_input_decision(true, true, true, true));
        assert!(should_guard_agent_input_decision(true, true, false, true));
        // Quiet, the person on an agent-opened tab: shielded as before.
        assert!(should_guard_agent_input_decision(true, true, false, false));
        // Quiet, the person on their own tab, the agent on another: theirs to use.
        assert!(!should_guard_agent_input_decision(true, true, true, false));
    }

    #[test]
    fn should_show_agent_page_chrome_covers_all_combinations() {
        for on_shown_tab in [false, true] {
            for is_agent_window in [false, true] {
                for agents_quiet in [false, true] {
                    for active_is_user_tab in [false, true] {
                        let shielded = should_guard_agent_input_decision(
                            true,
                            agents_quiet,
                            active_is_user_tab,
                            on_shown_tab,
                        );
                        let expected = is_agent_window || shielded;
                        assert_eq!(
                            should_show_agent_page_chrome(
                                on_shown_tab,
                                is_agent_window,
                                agents_quiet,
                                active_is_user_tab
                            ),
                            expected,
                            "on_shown_tab={on_shown_tab}, is_agent_window={is_agent_window}, agents_quiet={agents_quiet}, active_is_user_tab={active_is_user_tab}"
                        );
                    }
                }
            }
        }
        // Quiet mode, user's own tab, agent working elsewhere: unlocked & clean.
        assert!(!should_show_agent_page_chrome(false, false, true, true));
        // Quiet mode, secondary agent-origin tab: stays aligned with input shield.
        assert!(should_show_agent_page_chrome(false, false, true, false));
        assert!(should_show_agent_page_chrome(true, false, true, true));
        assert!(should_show_agent_page_chrome(false, true, true, true));
        assert!(should_show_agent_page_chrome(false, false, false, true));
    }

    #[test]
    fn should_show_agent_island_covers_all_combinations() {
        for on_shown_tab in [false, true] {
            for is_agent_window in [false, true] {
                for agents_quiet in [false, true] {
                    for active_is_user_tab in [false, true] {
                        for urgent_prompt in [false, true] {
                            let expected = urgent_prompt
                                || is_agent_window
                                || !agents_quiet
                                || on_shown_tab
                                || !active_is_user_tab;
                            assert_eq!(
                                should_show_agent_island(
                                    on_shown_tab,
                                    is_agent_window,
                                    agents_quiet,
                                    active_is_user_tab,
                                    urgent_prompt
                                ),
                                expected,
                                "on_shown_tab={on_shown_tab}, is_agent_window={is_agent_window}, agents_quiet={agents_quiet}, active_is_user_tab={active_is_user_tab}, urgent_prompt={urgent_prompt}"
                            );
                        }
                    }
                }
            }
        }
        assert!(!should_show_agent_island(false, false, true, true, false));
        assert!(should_show_agent_island(false, false, true, true, true));
        assert!(should_show_agent_island(false, false, true, false, false));
    }

    #[test]
    fn agent_default_tab_ignores_the_persons_tabs_when_its_own_is_gone() {
        use super::TabOrigin::{Agent, User};
        let tabs = [(1, User), (2, Agent), (3, User), (4, Agent), (5, User)];
        // The tab it went to last, wherever the person is.
        assert_eq!(agent_default_tab(Some(3), tabs, [9]), Some(3));
        assert_eq!(agent_default_tab(Some(9), tabs, [9]), Some(9));
        // The person closed it: its newest own tab, never theirs.
        assert_eq!(agent_default_tab(Some(42), tabs, [9]), Some(4));
        assert_eq!(
            agent_default_tab(Some(42), [(1, User), (3, User)], [9]),
            None
        );
        // Not picked yet (just after `take_over`): the first tab.
        assert_eq!(agent_default_tab(None, tabs, [9]), Some(1));
        assert_eq!(agent_default_tab(None, [], [9]), Some(9));
        assert_eq!(agent_default_tab(None, [], []), None);
    }

    #[test]
    fn agent_close_is_users_spares_only_plain_agent_tabs_the_fast_path() {
        use super::TabOrigin::{Agent, User};
        assert!(!agent_close_is_users(Agent, false, false));
        assert!(agent_close_is_users(User, false, false));
        assert!(agent_close_is_users(Agent, true, false));
        assert!(agent_close_is_users(Agent, false, true));
        assert!(agent_close_is_users(User, true, true));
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
        let make_control = |profile_mode, default_profile| {
            SpaceControl::new(
                1,
                true,
                sample_mark(false, AgentState::Working, false),
                None,
                profile_mode,
                None,
                default_profile,
                false,
                None,
            )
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
    fn space_control_drop_leaves_clone_dir_for_cef_to_let_go() {
        let dir =
            std::env::temp_dir().join(format!("orbit-space-control-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cookies"), b"data").unwrap();
        assert!(dir.exists());

        {
            let mut _control = SpaceControl::new(
                1,
                true,
                sample_mark(false, AgentState::Working, false),
                None,
                AgentProfileMode::CloneSpace(99),
                None,
                None,
                false,
                None,
            );
            _control.temp_profile_dir = Some(dir.clone());
        }

        // Retired, not pulled out from under a browser CEF is still closing:
        // it goes after `CLONE_RETIRE_GRACE`, or at the next launch's sweep.
        assert!(dir.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clone_profile_in_use_only_counts_tabs_on_that_clone() {
        let clone = profiles::new_clone_profile_name(5);
        let other = profiles::new_clone_profile_name(6);
        assert!(clone_profile_in_use(
            Some(&clone),
            [None, Some(clone.as_str())]
        ));
        assert!(!clone_profile_in_use(
            Some(&clone),
            [None, Some(other.as_str()), Some("Work")]
        ));
        assert!(!clone_profile_in_use(Some("Work"), [Some("Work")]));
        assert!(!clone_profile_in_use(None, [Some(clone.as_str())]));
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

    #[test]
    fn should_destroy_finished_space_preserves_keep_warm_even_when_empty() {
        assert!(should_destroy_finished_space(true, false, true));
        assert!(!should_destroy_finished_space(true, true, true));
        assert!(!should_destroy_finished_space(true, false, false));
        assert!(!should_destroy_finished_space(false, false, true));
    }

    #[test]
    fn idle_tabs_starts_with_zero_spare_tabs() {
        let idle = super::super::idle::IdleTabs::default();
        assert!(idle.spare_agent_tab.is_none());
        assert!(idle.spare_warm_task.is_none());
    }

    #[test]
    fn has_agent_clone_profile_detects_space_or_tab_clone_profiles() {
        let clone = profiles::new_clone_profile_name(12);
        assert!(has_agent_clone_profile(Some(&clone), [None, Some("Work")]));
        assert!(has_agent_clone_profile(None, [Some("Work"), Some(&clone)]));
        assert!(!has_agent_clone_profile(
            Some(profiles::AGENTS),
            [None, Some("Work"), Some(profiles::AGENTS)]
        ));
        assert!(!has_agent_clone_profile(None, [None, Some("Work")]));
    }

    #[test]
    fn space_control_needs_attention_includes_pending_approval() {
        let (tx, _rx) = futures::channel::oneshot::channel::<bool>();
        let mut control = SpaceControl::new(
            1,
            true,
            sample_mark(false, AgentState::Working, false),
            None,
            AgentProfileMode::Persistent,
            None,
            None,
            false,
            None,
        );
        assert!(!control.needs_attention());
        control.mark.set_state(AgentState::TakenOver);
        assert!(
            !control.needs_attention(),
            "manual pause must not signal a request"
        );
        control.mark.set_state(AgentState::Working);

        control.mark.pending_approval =
            Some(PendingApproval::new("Click Submit", "Confirm action", tx));
        assert!(control.needs_attention());

        control.mark.pending_approval = None;
        assert!(!control.needs_attention());
        control.mark.needs_user = true;
        assert!(control.needs_attention());
        control.mark.needs_user = false;
        assert!(!control.needs_attention());
    }

    #[test]
    fn toolbar_counts_every_request_without_double_counting_agents() {
        for (agents, count, waiting) in [
            (vec![], 0, 0),
            (vec![false], 1, 0),
            (vec![true], 1, 1),
            (vec![false, true, false, true], 4, 2),
            (vec![true; 10], 10, 10),
        ] {
            assert_eq!(
                summarize_toolbar_agent_indicator(agents),
                ToolbarAgentIndicator { count, waiting }
            );
        }
    }

    #[test]
    fn active_agent_tasks_sort_attention_then_working_then_paused() {
        let make =
            |space_id, space_index, needs_user, pending_approval, is_paused| ActiveAgentTask {
                space_id,
                space_index,
                space_name: format!("Space {space_id}"),
                task_title: format!("Task {space_id}"),
                agent_name: "Agent".into(),
                icon: "rocket".into(),
                doing: SharedString::default(),
                last_step: SharedString::default(),
                needs_user,
                pending_approval,
                is_paused,
                created_for_task: true,
                step_count: 0,
                step_total: None,
                handoff_seq: 0,
                is_current: false,
            };
        let mut tasks = vec![
            make(1, 0, false, false, true),  // paused
            make(2, 1, false, false, false), // working
            make(3, 2, true, false, true),   // needs_user
            make(4, 3, false, true, false),  // pending_approval
            make(5, 4, false, false, false), // working
        ];
        sort_active_agent_tasks(&mut tasks);
        let ids: Vec<u64> = tasks.into_iter().map(|t| t.space_id).collect();
        assert_eq!(ids, vec![3, 4, 2, 5, 1]);
    }

    #[test]
    fn record_step_caps_recent_steps_at_eight_and_preserves_handoff_doing() {
        let mut control = SpaceControl::for_test(true);
        for i in 1..=11 {
            control.record_step(&format!("  step   {i}  "));
        }
        assert_eq!(control.step_count, 11);
        assert_eq!(control.recent_steps.len(), 8);
        assert_eq!(
            control.recent_steps.first().map(String::as_str),
            Some("step 4")
        );
        assert_eq!(
            control.recent_steps.last().map(String::as_str),
            Some("step 11")
        );
        assert_eq!(control.last_step.as_ref(), "step 11");
        assert_eq!(control.mark.doing.as_ref(), "step 11");

        control.mark.needs_user = true;
        control.mark.doing = "Need login".into();
        control.record_step("waiting for user");
        assert_eq!(control.step_count, 12);
        assert_eq!(control.last_step.as_ref(), "waiting for user");
        assert_eq!(control.mark.doing.as_ref(), "Need login");
    }

    #[test]
    fn title_updates_preserve_user_space_name_and_rename_task_space() {
        let mut user_space_name = "Work".to_string();
        let mut user_control = SpaceControl::for_test(false);
        apply_task_title(
            &mut user_space_name,
            &mut user_control,
            "Check PR".into(),
            true,
        );
        assert_eq!(user_space_name, "Work");
        assert_eq!(user_control.task_title.as_deref(), Some("Check PR"));
        assert!(!user_control.explicit_name);

        let mut task_space_name = String::new();
        let mut task_control = SpaceControl::for_test(true);
        apply_task_title(
            &mut task_space_name,
            &mut task_control,
            "Flight search".into(),
            true,
        );
        assert_eq!(task_space_name, "Flight search");
        assert_eq!(task_control.task_title.as_deref(), Some("Flight search"));
        assert!(task_control.explicit_name);

        assert_eq!(
            derive_task_title(Some("New Tab"), Some("https://example.com/a")),
            Some("example.com".into())
        );
        assert_eq!(
            derive_task_title(Some("新标签页"), Some("https://github.com/foo")),
            Some("github.com".into())
        );
        assert_eq!(derive_task_title(Some("Sedna"), Some("about:blank")), None);
        assert_eq!(
            derive_task_title(Some("  Docs  Home  "), Some("https://example.com")),
            Some("Docs Home".into())
        );
        assert_eq!(
            derive_task_title(Some("Ignored"), Some("sedna://settings")),
            Some("Ignored".into())
        );
        assert_eq!(derive_task_title(None, Some("sedna://settings")), None);
    }
}
