//! Pure idle tab freeze, sleep, archive, and memory-pressure policy.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

/// How often a window looks over its tabs.
pub const TICK: Duration = Duration::from_secs(30);
/// How long a background tab in the active Space waits before freezing.
pub const TAB_FREEZE_DELAY: Duration = Duration::from_secs(120);
/// How long a background tab in another Space waits before freezing.
pub const SPACE_FREEZE_DELAY: Duration = Duration::from_secs(120);
/// How many Today tabs stay loaded under `Warning` memory pressure; the least
/// recently used beyond it are asked to sleep. Pinned tabs and favorites are the
/// apps people keep open for their messages, so they are left out.
pub const WARN_PRESSURE_CAP: usize = 3;
/// How long a tab asked under `Warning` gets to answer before its silence
/// counts as unknown and enters backoff. The ask goes out when macOS says memory
/// is short, which can be just before a look, so the look alone is no deadline.
pub const PRESSURE_ANSWER_WINDOW: Duration = Duration::from_secs(10);
/// How long an agent still connected must go without a call before its
/// Space may go cold: long enough for it to think between steps.
pub const AGENT_QUIET: Duration = Duration::from_secs(5 * 60);
/// How long to wait before freezing or probing a tab again after it answered
/// that it has unsaved work or active media.
pub const BUSY_BACKOFF: Duration = Duration::from_secs(300);
/// What a page's answer starts with, among its messages.
pub const ANSWER_PREFIX: &str = "orbit-idle:";
/// Whether the page has something to lose, as a JavaScript expression. Looks
/// through every frame it can reach: a cross-origin one throws on `document`.
pub const HAS_WORK_IN_IT: &str = r#"(() => {
  const playing = m => !m.paused && !m.ended && !m.muted && m.volume > 0;
  const hasDraft = el => !el.dispatchEvent(new Event('orbit-check-draft', { cancelable: true }));
  const typed = f => {
    if (f.type === 'hidden') return false;
    if (f.type === 'checkbox' || f.type === 'radio') return f.checked !== f.defaultChecked;
    // Incomplete dates and numbers can display text while value is empty.
    if (f.validity?.badInput || hasDraft(f)) return true;
    if (f.value === f.defaultValue) return false;
    if (f.type === 'textarea' || f.type === 'file') return true;
    // defaultValue is the raw attribute. Recreate a pristine input so Chromium
    // applies the type's own whitespace, date/time, range and color rules.
    const initial = f.ownerDocument.createElement('input');
    for (const name of ['min', 'max', 'step', 'multiple', 'colorspace', 'alpha', 'value']) {
      if (f.hasAttribute(name)) initial.setAttribute(name, f.getAttribute(name));
    }
    initial.type = f.type;
    return f.value !== initial.value;
  };
  const editing = d => {
    if (d.designMode === 'on') return true;
    let el = d.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    return Boolean(el && el.isContentEditable);
  };
  const selectChanged = s => {
    if (s.disabled && !hasDraft(s)) return false;
    const opts = [...s.options];
    if (s.multiple) return opts.some(o => o.selected !== o.defaultSelected);
    let def = -1;
    for (let i = opts.length - 1; i >= 0; i--) {
      if (opts[i].defaultSelected) { def = i; break; }
    }
    // A single-select list box starts with no selection. Only a dropdown
    // implicitly selects its first enabled option.
    if (def === -1 && s.size <= 1) {
      def = opts.findIndex(o => !o.disabled
        && !(o.parentElement && o.parentElement.tagName === 'OPTGROUP' && o.parentElement.disabled));
    }
    return s.selectedIndex !== def;
  };
  const rootBusy = (root, shadowDepth) => {
    if ([...root.querySelectorAll('audio, video')].some(playing)
      || Boolean(root.pictureInPictureElement)
      || [...root.querySelectorAll('textarea, input')].some(typed)
      || [...root.querySelectorAll('select')].some(selectChanged)
      || [...root.querySelectorAll('[contenteditable]')].some(hasDraft)) return true;
    if (shadowDepth >= 8) return false;
    for (const el of root.querySelectorAll('*')) {
      if (el.shadowRoot && rootBusy(el.shadowRoot, shadowDepth + 1)) return true;
    }
    return false;
  };
  const busy = (w, depth) => {
    let d;
    try { d = w.document; } catch (_) { return false; }
    if (!d) return false;
    if (rootBusy(d, 0)
      || editing(d)
      || typeof w.onbeforeunload === 'function') return true;
    if (depth >= 5) return false;
    for (let i = 0; i < w.frames.length; i++) {
      if (busy(w.frames[i], depth + 1)) return true;
    }
    return false;
  };
  return busy(window, 0);
})()"#;

pub fn is_busy(busy_until: &HashMap<u64, u64>, id: u64, now: u64) -> bool {
    busy_until.get(&id).is_some_and(|&until| now < until)
}

/// An agent in a Space, as far as the Space going cold goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AgentUse {
    /// Connected and free to act: `quiet_for` since a call of its last
    /// started or ended, and `calling` while one is under way.
    Working { quiet_for: Duration, calling: bool },
    /// The person has taken the Space over and is using it.
    TakenOver,
    /// It has disconnected, leaving the Space behind.
    Finished,
}

/// Whether an agent leaves its Space free to go cold. No agent does.
pub fn agent_lets_go(agent: Option<AgentUse>) -> bool {
    match agent {
        None | Some(AgentUse::Finished) => true,
        Some(AgentUse::TakenOver) => false,
        Some(AgentUse::Working { quiet_for, calling }) => !calling && quiet_for >= AGENT_QUIET,
    }
}

/// A Space, as far as going cold goes.
#[derive(Debug, Clone, Copy)]
pub struct SpaceUse {
    /// A window shows it.
    pub shown: bool,
    /// When its most recently used tab was last showing. `None` with no tabs.
    pub last_used: Option<u64>,
    pub agent: Option<AgentUse>,
}

/// Whether nobody is in a Space any more, so all of it may sleep. `limit` is
/// `space_sleep_minutes`; `None` turns this off. Idle duration is measured from
/// the later of user last-left and agent last-call-finished (`quiet_for`).
pub fn is_cold(space: &SpaceUse, limit: Option<Duration>, now: u64) -> bool {
    let Some(limit) = limit else {
        return false;
    };
    if space.shown {
        return false;
    }
    let agent_quiet_long_enough = match space.agent {
        None | Some(AgentUse::Finished) => true,
        Some(AgentUse::TakenOver) => false,
        Some(AgentUse::Working { quiet_for, calling }) => !calling && quiet_for >= limit,
    };
    agent_quiet_long_enough
        && space
            .last_used
            .is_none_or(|last| now.saturating_sub(last) >= limit.as_secs())
}

/// The tabs of a cold Space that may be unloaded: every loaded one, pinned or
/// not, that does not have to stay awake.
pub fn to_sleep_cold(tabs: &[TabUse]) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| tab.loaded && !tab.stays_awake())
        .map(|tab| tab.id)
        .collect()
}

/// A tab, as far as going idle goes.
#[derive(Debug, Clone, Copy)]
pub struct TabUse {
    pub id: u64,
    pub pinned: bool,
    /// On screen or being moved: it is in use whatever the time says.
    pub in_use: bool,
    pub loaded: bool,
    pub in_call: bool,
    /// Its site may show notifications, which only an open page can.
    pub notifies: bool,
    pub crashed: bool,
    /// An agent call is acting on it, or its DevTools session holds what a
    /// reload would lose (`crate::agent::page::Page::has_live_state`).
    pub held: bool,
    pub frozen: bool,
    pub playing_audio: bool,
    pub in_active_space: bool,
    pub last_used: u64,
    pub inactive_elapsed: Duration,
}

impl TabUse {
    /// Whatever the time says, this page has to stay loaded.
    pub fn stays_awake(&self) -> bool {
        self.in_use
            || self.in_call
            || self.notifies
            || self.crashed
            || self.held
            || self.playing_audio
    }

    pub fn unused_for(&self, limit: Duration, now: u64) -> bool {
        now.saturating_sub(self.last_used) >= limit.as_secs()
    }

    pub fn inactive_for(&self, limit: Duration) -> bool {
        self.inactive_elapsed >= limit
    }
}

/// The Today tabs due for the archive. A loaded one is asked first, like one
/// going to sleep, and each look asks again, as it may be done by now.
pub fn to_archive(tabs: &[TabUse], limit: Duration, now: u64) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| {
            !tab.pinned
                && !tab.in_use
                && !tab.in_call
                && !tab.notifies
                && !tab.held
                && !tab.playing_audio
        })
        .filter(|tab| tab.unused_for(limit, now))
        .map(|tab| tab.id)
        .collect()
}

/// The loaded tabs that could be unloaded. A crashed tab is left, so its row
/// keeps saying what happened to it.
pub fn to_sleep(tabs: &[TabUse], limit: Duration) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| tab.loaded && !tab.stays_awake())
        .filter(|tab| tab.inactive_for(limit))
        .map(|tab| tab.id)
        .collect()
}

/// Whether a tab can be frozen without losing user-visible playback or state.
pub fn can_freeze(tab: &TabUse) -> bool {
    tab.loaded && !tab.frozen && !tab.stays_awake()
}

/// The loaded background tabs that are ready to freeze. Tabs in the active
/// Space use `tab_limit`, while tabs in other Spaces use `space_limit`.
pub fn to_freeze(tabs: &[TabUse], tab_limit: Duration, space_limit: Duration) -> Vec<u64> {
    tabs.iter()
        .filter(|tab| can_freeze(tab))
        .filter(|tab| {
            let limit = if tab.in_active_space {
                tab_limit
            } else {
                space_limit
            };
            tab.inactive_for(limit)
        })
        .map(|tab| tab.id)
        .collect()
}

/// Like [`to_freeze`], skipping tabs with an in-flight idle probe (`asked`) or
/// still inside their post-`"true"` backoff window (`busy_until`).
pub fn to_freeze_eligible(
    tabs: &[TabUse],
    tab_limit: Duration,
    space_limit: Duration,
    now: u64,
    asked: &HashSet<u64>,
    busy_until: &HashMap<u64, u64>,
) -> Vec<u64> {
    to_freeze(tabs, tab_limit, space_limit)
        .into_iter()
        .filter(|id| !asked.contains(id) && !is_busy(busy_until, *id, now))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleAnswerAction {
    Archive,
    Sleep,
    Keep,
}

/// Decides what to do when a tab answers `"false"` (nothing to lose) to an
/// idle probe, re-checking current eligibility so a tab asked only for archive
/// that became pinned/held is not accidentally slept. `sleep_ids` may sleep
/// whatever their timer says: the tabs of a cold Space, and a tab asked
/// because memory is short.
pub fn decide_idle_answer(
    id: u64,
    user_tabs: &[TabUse],
    sleep_ids: &[u64],
    archive_limit: Option<Duration>,
    sleep_limit: Option<Duration>,
    now: u64,
) -> IdleAnswerAction {
    if archive_limit.is_some_and(|limit| to_archive(user_tabs, limit, now).contains(&id)) {
        return IdleAnswerAction::Archive;
    }
    let eligible_to_sleep = sleep_limit
        .is_some_and(|limit| to_sleep(user_tabs, limit).contains(&id))
        || sleep_ids.contains(&id);
    if eligible_to_sleep {
        IdleAnswerAction::Sleep
    } else {
        IdleAnswerAction::Keep
    }
}

/// The loaded Today tabs past `cap` most recently used, which sleep early
/// under memory pressure.
/// Tabs in use count among the most recent, as they are. Pinned tabs and
/// favorites neither count nor sleep early, and nor do tabs that show
/// notifications, which never sleep.
pub fn over_the_cap_with_limit(tabs: &[TabUse], cap: usize) -> Vec<u64> {
    let mut loaded: Vec<&TabUse> = tabs
        .iter()
        .filter(|tab| tab.loaded && !tab.pinned && !tab.notifies)
        .collect();
    loaded.sort_by_key(|tab| (!tab.in_use, std::cmp::Reverse(tab.last_used)));
    loaded
        .into_iter()
        .skip(cap)
        .filter(|tab| !tab.stays_awake())
        .map(|tab| tab.id)
        .collect()
}

pub fn split_pressure_asks(
    pressure_asked: HashMap<u64, Instant>,
    unanswered: &HashSet<u64>,
    now: Instant,
) -> (Vec<u64>, HashMap<u64, Instant>) {
    let mut due = Vec::new();
    let mut waiting = HashMap::new();
    for (id, asked_at) in pressure_asked {
        if !unanswered.contains(&id) {
            continue;
        }
        if now.saturating_duration_since(asked_at) >= PRESSURE_ANSWER_WINDOW {
            due.push(id);
        } else {
            waiting.insert(id, asked_at);
        }
    }
    due.sort_unstable();
    (due, waiting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_ask_just_before_a_look_waits_for_its_answer() {
        let now = Instant::now();
        let asked = HashMap::from([
            (1, now - PRESSURE_ANSWER_WINDOW),     // had its window: due
            (2, now - Duration::from_millis(5)),   // asked just now: waits
            (3, now - PRESSURE_ANSWER_WINDOW * 3), // answered: dropped
        ]);
        let unanswered = HashSet::from([1, 2]);
        let (due, waiting) = split_pressure_asks(asked, &unanswered, now);
        assert_eq!(due, [1]);
        assert_eq!(waiting.keys().copied().collect::<Vec<_>>(), [2]);
    }

    const HOUR: Duration = Duration::from_secs(3600);
    const NOW: u64 = 1_800_000_000;
    const CAP: usize = 6;

    fn over_the_cap(tabs: &[TabUse]) -> Vec<u64> {
        over_the_cap_with_limit(tabs, CAP)
    }

    /// A loaded Today tab in the background of the active Space, last used `hours` ago.
    fn tab(id: u64, hours: u64) -> TabUse {
        TabUse {
            id,
            pinned: false,
            in_use: false,
            loaded: true,
            in_call: false,
            notifies: false,
            crashed: false,
            held: false,
            frozen: false,
            playing_audio: false,
            in_active_space: true,
            last_used: NOW - hours * 3600,
            inactive_elapsed: Duration::from_secs(hours * 3600),
        }
    }

    const MINUTE: u64 = 60;
    const SPACE_LIMIT: Option<Duration> = Some(Duration::from_secs(10 * MINUTE));

    /// A Space no window shows, with no agent, last used `minutes` ago.
    fn space(minutes: u64) -> SpaceUse {
        SpaceUse {
            shown: false,
            last_used: Some(NOW - minutes * MINUTE),
            agent: None,
        }
    }

    fn working(quiet_minutes: u64) -> Option<AgentUse> {
        Some(AgentUse::Working {
            quiet_for: Duration::from_secs(quiet_minutes * MINUTE),
            calling: false,
        })
    }

    #[test]
    fn a_space_the_person_left_long_enough_ago_goes_cold() {
        assert!(is_cold(&space(10), SPACE_LIMIT, NOW));
        assert!(is_cold(&space(600), SPACE_LIMIT, NOW));
        assert!(!is_cold(&space(9), SPACE_LIMIT, NOW));
    }

    #[test]
    fn a_space_a_window_shows_never_goes_cold() {
        let shown = SpaceUse {
            shown: true,
            ..space(600)
        };
        assert!(!is_cold(&shown, SPACE_LIMIT, NOW));
    }

    #[test]
    fn an_agent_at_work_keeps_its_space_warm_until_it_goes_quiet() {
        let recent = SpaceUse {
            agent: working(1),
            ..space(600)
        };
        assert!(!is_cold(&recent, SPACE_LIMIT, NOW));
        // 5 minutes quiet is not enough when space_sleep_minutes is 10 minutes.
        let five_min = SpaceUse {
            agent: working(5),
            ..space(600)
        };
        assert!(!is_cold(&five_min, SPACE_LIMIT, NOW));
        // Full 10 minutes quiet from both user and agent allows cold sleep.
        let quiet = SpaceUse {
            agent: working(10),
            ..space(600)
        };
        assert!(is_cold(&quiet, SPACE_LIMIT, NOW));
        // User left recently (5 min ago), agent quiet for 60 min: still warm.
        let user_recent = SpaceUse {
            agent: working(60),
            ..space(5)
        };
        assert!(!is_cold(&user_recent, SPACE_LIMIT, NOW));
        // However long since its last call began, one still under way is work.
        let calling = SpaceUse {
            agent: Some(AgentUse::Working {
                quiet_for: Duration::from_secs(60 * MINUTE),
                calling: true,
            }),
            ..space(600)
        };
        assert!(!is_cold(&calling, SPACE_LIMIT, NOW));
    }

    #[test]
    fn a_space_whose_agent_has_gone_goes_cold() {
        let finished = SpaceUse {
            agent: Some(AgentUse::Finished),
            ..space(10)
        };
        assert!(is_cold(&finished, SPACE_LIMIT, NOW));
    }

    #[test]
    fn a_space_the_person_has_taken_over_is_in_use() {
        let taken = SpaceUse {
            agent: Some(AgentUse::TakenOver),
            ..space(600)
        };
        assert!(!is_cold(&taken, SPACE_LIMIT, NOW));
    }

    #[test]
    fn with_space_sleep_off_no_space_goes_cold() {
        assert!(!is_cold(&space(100_000), None, NOW));
        let finished = SpaceUse {
            agent: Some(AgentUse::Finished),
            last_used: None,
            ..space(0)
        };
        assert!(!is_cold(&finished, None, NOW));
    }

    #[test]
    fn a_cold_space_sleeps_its_loaded_tabs_without_waiting_for_their_own_timer() {
        let tabs = [
            tab(1, 0),
            TabUse {
                pinned: true,
                ..tab(2, 0)
            },
            TabUse {
                loaded: false,
                ..tab(3, 0)
            },
        ];
        assert_eq!(to_sleep_cold(&tabs), [1, 2]);
    }

    #[test]
    fn in_a_cold_space_a_pinned_tab_that_notifies_stays_awake() {
        let tabs = [
            TabUse {
                pinned: true,
                notifies: true,
                ..tab(1, 99)
            },
            tab(2, 99),
        ];
        assert_eq!(to_sleep_cold(&tabs), [2]);
    }

    #[test]
    fn in_a_cold_space_a_tab_an_agent_holds_stays_awake() {
        let tabs = [
            TabUse {
                held: true,
                ..tab(1, 99)
            },
            tab(2, 99),
        ];
        assert_eq!(to_sleep_cold(&tabs), [2]);
        // Nor does the per-tab timer or the cap put it to sleep.
        assert_eq!(to_sleep(&tabs, HOUR), [2]);
    }

    #[test]
    fn in_a_cold_space_calls_crashes_and_tabs_in_use_stay_awake() {
        let tabs = [
            TabUse {
                in_call: true,
                ..tab(1, 99)
            },
            TabUse {
                crashed: true,
                ..tab(2, 99)
            },
            TabUse {
                in_use: true,
                ..tab(3, 99)
            },
        ];
        assert!(to_sleep_cold(&tabs).is_empty());
    }

    #[test]
    fn a_today_tab_archives_once_it_has_gone_unused_long_enough() {
        let tabs = [tab(1, 13), tab(2, 12), tab(3, 11)];
        assert_eq!(to_archive(&tabs, 12 * HOUR, NOW), [1, 2]);
    }

    #[test]
    fn a_sleeping_tab_archives_too() {
        let tabs = [TabUse {
            loaded: false,
            ..tab(1, 13)
        }];
        assert_eq!(to_archive(&tabs, 12 * HOUR, NOW), [1]);
    }

    #[test]
    fn pins_and_tabs_in_use_never_archive() {
        let tabs = [
            TabUse {
                pinned: true,
                ..tab(1, 99)
            },
            TabUse {
                in_use: true,
                ..tab(2, 99)
            },
            TabUse {
                in_call: true,
                ..tab(3, 99)
            },
        ];
        assert!(to_archive(&tabs, 12 * HOUR, NOW).is_empty());
    }

    #[test]
    fn a_clock_set_back_makes_nothing_look_old() {
        let tabs = [tab(1, 0)];
        assert!(to_archive(&tabs, HOUR, NOW - 3600).is_empty());
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn a_background_tab_sleeps_whether_it_is_pinned_or_not_unless_it_notifies() {
        let tabs = [
            tab(1, 2),
            TabUse {
                pinned: true,
                ..tab(2, 2)
            },
            tab(3, 0),
            TabUse {
                pinned: true,
                notifies: true,
                ..tab(4, 2)
            },
        ];
        assert_eq!(to_sleep(&tabs, HOUR), [1, 2]);
    }

    #[test]
    fn a_tab_that_shows_notifications_never_sleeps() {
        let tabs = [
            TabUse {
                pinned: true,
                notifies: true,
                ..tab(1, 99)
            },
            TabUse {
                notifies: true,
                ..tab(2, 99)
            },
        ];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn tabs_that_show_notifications_are_left_out_of_the_cap() {
        let mut tabs: Vec<TabUse> = (0..9).map(|id| tab(id, id)).collect();
        for notifying in &mut tabs[CAP..] {
            notifying.notifies = true;
        }
        assert!(over_the_cap(&tabs).is_empty());
        tabs[0].notifies = true;
        tabs.push(tab(9, 9));
        assert!(over_the_cap(&tabs).is_empty());
    }

    #[test]
    fn the_active_tab_and_calls_never_sleep() {
        let tabs = [
            TabUse {
                in_use: true,
                ..tab(1, 99)
            },
            TabUse {
                in_call: true,
                ..tab(2, 99)
            },
        ];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn a_tab_with_no_page_has_nothing_to_unload() {
        let tabs = [TabUse {
            loaded: false,
            ..tab(1, 99)
        }];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn a_crashed_tab_stays_as_it_is() {
        let tabs = [TabUse {
            crashed: true,
            ..tab(1, 99)
        }];
        assert!(to_sleep(&tabs, HOUR).is_empty());
    }

    #[test]
    fn past_the_cap_the_least_recently_used_sleep_early() {
        let tabs: Vec<TabUse> = (0..9).map(|id| tab(id, id)).collect();
        assert_eq!(over_the_cap(&tabs), [6, 7, 8]);
        assert!(over_the_cap(&tabs[..CAP]).is_empty());
    }

    #[test]
    fn sleeping_tabs_do_not_count_toward_the_cap() {
        let mut tabs: Vec<TabUse> = (0..7).map(|id| tab(id, id)).collect();
        tabs[0].loaded = false;
        assert!(over_the_cap(&tabs).is_empty());
    }

    #[test]
    fn pinned_tabs_are_left_out_of_the_cap() {
        let mut tabs: Vec<TabUse> = (0..9).map(|id| tab(id, id)).collect();
        for pinned in &mut tabs[CAP..] {
            pinned.pinned = true;
        }
        assert!(over_the_cap(&tabs).is_empty());
        tabs[0].pinned = true;
        tabs.push(tab(9, 9));
        assert!(over_the_cap(&tabs).is_empty());
        tabs.push(tab(10, 10));
        assert_eq!(over_the_cap(&tabs), [10]);
    }

    #[test]
    fn past_the_cap_tabs_in_use_calls_and_crashes_stay() {
        let mut tabs: Vec<TabUse> = (0..10).map(|id| tab(id, id)).collect();
        tabs[9].in_use = true;
        tabs[8].in_call = true;
        tabs[7].crashed = true;
        // The tab in use takes a place among the six, pushing 5 out.
        assert_eq!(over_the_cap(&tabs), [5, 6]);
    }

    #[test]
    fn can_freeze_excludes_unloaded_frozen_audio_and_awake_tabs() {
        assert!(can_freeze(&tab(1, 1)));

        assert!(!can_freeze(&TabUse {
            loaded: false,
            ..tab(2, 1)
        }));
        assert!(!can_freeze(&TabUse {
            frozen: true,
            ..tab(3, 1)
        }));
        assert!(!can_freeze(&TabUse {
            playing_audio: true,
            ..tab(4, 1)
        }));
        assert!(!can_freeze(&TabUse {
            in_use: true,
            ..tab(5, 1)
        }));
        assert!(!can_freeze(&TabUse {
            in_call: true,
            ..tab(6, 1)
        }));
        assert!(!can_freeze(&TabUse {
            notifies: true,
            ..tab(7, 1)
        }));
        assert!(!can_freeze(&TabUse {
            crashed: true,
            ..tab(8, 1)
        }));
        assert!(!can_freeze(&TabUse {
            held: true,
            ..tab(9, 1)
        }));
        assert!(can_freeze(&TabUse {
            pinned: true,
            ..tab(10, 1)
        }));
    }

    #[test]
    fn to_freeze_uses_tab_delay_for_active_space_and_space_delay_for_other_spaces() {
        assert_eq!(SPACE_FREEZE_DELAY, Duration::from_secs(120));

        let mut active_fresh = tab(1, 0);
        active_fresh.inactive_elapsed = Duration::from_secs(60);
        active_fresh.in_active_space = true;

        let mut active_due = tab(2, 0);
        active_due.inactive_elapsed = Duration::from_secs(120);
        active_due.in_active_space = true;

        let mut other_fresh = tab(3, 0);
        other_fresh.inactive_elapsed = Duration::from_secs(119);
        other_fresh.in_active_space = false;

        let mut other_due = tab(4, 0);
        other_due.inactive_elapsed = Duration::from_secs(120);
        other_due.in_active_space = false;

        let mut other_audio = tab(5, 0);
        other_audio.inactive_elapsed = Duration::from_secs(300);
        other_audio.in_active_space = false;
        other_audio.playing_audio = true;

        let tabs = [
            active_fresh,
            active_due,
            other_fresh,
            other_due,
            other_audio,
        ];
        assert_eq!(
            to_freeze(&tabs, TAB_FREEZE_DELAY, SPACE_FREEZE_DELAY),
            [2, 4]
        );
    }

    #[test]
    fn over_the_cap_with_limit_enforces_arbitrary_cap() {
        let mut tabs: Vec<TabUse> = (0..6).map(|id| tab(id, id)).collect();
        tabs[5].in_use = true;
        // With cap = WARN_PRESSURE_CAP (3), tab 5 (in_use), 0, 1 stay; 2, 3, 4 sleep.
        assert_eq!(over_the_cap_with_limit(&tabs, WARN_PRESSURE_CAP), [2, 3, 4]);
    }

    #[test]
    fn a_tab_playing_sound_never_sleeps_even_from_a_cross_site_frame() {
        let mut audible = tab(1, 1000);
        audible.playing_audio = true;
        let quiet = tab(2, 1000);
        let tabs = [audible, quiet];
        assert_eq!(to_sleep(&tabs, HOUR), [2]);
        assert_eq!(over_the_cap_with_limit(&tabs, 0), [2]);
        assert_eq!(to_sleep_cold(&tabs), [2]);
    }

    #[test]
    fn held_tabs_are_protected_from_freezing_and_sleeping() {
        let mut held_tab = tab(1, 1000);
        held_tab.held = true;
        held_tab.in_active_space = true;

        let mut unheld_tab = tab(2, 1000);
        unheld_tab.in_active_space = true;

        let tabs = [held_tab, unheld_tab];
        assert!(!can_freeze(&tabs[0]));
        assert_eq!(to_freeze(&tabs, TAB_FREEZE_DELAY, SPACE_FREEZE_DELAY), [2]);
        assert_eq!(over_the_cap_with_limit(&tabs, 0), [2]);
    }

    #[test]
    fn to_freeze_excludes_asked_tabs_in_same_tick() {
        let tabs = [tab(1, 1), tab(2, 1)];
        let asked = HashSet::from([1]);
        let busy = HashMap::new();
        assert_eq!(
            to_freeze_eligible(
                &tabs,
                TAB_FREEZE_DELAY,
                SPACE_FREEZE_DELAY,
                NOW,
                &asked,
                &busy,
            ),
            [2]
        );
    }

    #[test]
    fn playing_audio_stays_awake_and_is_protected_under_warning_cap() {
        let mut audio_tab = tab(1, 24);
        audio_tab.playing_audio = true;
        let quiet_tab = tab(2, 24);

        assert!(audio_tab.stays_awake());
        assert!(!can_freeze(&audio_tab));

        let tabs = [audio_tab, quiet_tab];
        assert_eq!(over_the_cap_with_limit(&tabs, 0), [2]);
        assert_eq!(to_sleep(&tabs, HOUR), [2]);
        assert_eq!(to_sleep_cold(&tabs), [2]);
        assert_eq!(to_archive(&tabs, 12 * HOUR, NOW), [2]);

        let mut pool: Vec<TabUse> = (0..6).map(|id| tab(id, id)).collect();
        pool[5].playing_audio = true;
        assert_eq!(over_the_cap_with_limit(&pool, WARN_PRESSURE_CAP), [3, 4]);
    }

    #[test]
    fn on_idle_answer_does_not_sleep_ineligible_or_pinned_tab() {
        let pinned_tab = TabUse {
            pinned: true,
            ..tab(1, 24)
        };
        assert_eq!(
            decide_idle_answer(1, &[pinned_tab], &[], Some(12 * HOUR), None, NOW),
            IdleAnswerAction::Keep
        );

        let held_tab = TabUse {
            held: true,
            ..tab(2, 24)
        };
        assert_eq!(
            decide_idle_answer(2, &[held_tab], &[], Some(12 * HOUR), Some(HOUR), NOW),
            IdleAnswerAction::Keep
        );

        let overdue_today = tab(3, 24);
        assert_eq!(
            decide_idle_answer(3, &[overdue_today], &[], Some(12 * HOUR), None, NOW),
            IdleAnswerAction::Archive
        );

        let sleepy_tab = tab(4, 2);
        let notifying_tab = TabUse {
            notifies: true,
            ..tab(5, 2)
        };
        assert_eq!(
            decide_idle_answer(4, &[sleepy_tab], &[], None, Some(HOUR), NOW),
            IdleAnswerAction::Sleep
        );
        assert_eq!(
            decide_idle_answer(5, &[notifying_tab], &[], None, Some(HOUR), NOW),
            IdleAnswerAction::Keep
        );

        assert_eq!(
            decide_idle_answer(6, &[], &[6], None, None, NOW),
            IdleAnswerAction::Sleep
        );
        assert_eq!(
            decide_idle_answer(6, &[], &[], None, None, NOW),
            IdleAnswerAction::Keep
        );
    }

    #[test]
    fn a_tab_asked_under_memory_pressure_sleeps_however_recently_used() {
        let fresh = TabUse {
            last_used: NOW - 60,
            ..tab(7, 0)
        };
        let timer = Some(2 * HOUR);
        assert_eq!(
            decide_idle_answer(7, &[fresh], &[], Some(12 * HOUR), timer, NOW),
            IdleAnswerAction::Keep
        );
        assert_eq!(
            decide_idle_answer(7, &[fresh], &[7], Some(12 * HOUR), timer, NOW),
            IdleAnswerAction::Sleep
        );
    }

    #[test]
    fn notifying_tabs_are_exempt_from_archiving() {
        let notifying = TabUse {
            notifies: true,
            ..tab(1, 48)
        };
        let regular = tab(2, 48);
        assert_eq!(to_archive(&[notifying, regular], 12 * HOUR, NOW), [2]);
    }

    #[test]
    fn freeze_and_sleep_use_monotonic_inactive_elapsed_not_wall_clock() {
        let lid_slept = TabUse {
            last_used: NOW - 24 * 3600,
            inactive_elapsed: Duration::from_secs(30),
            ..tab(1, 0)
        };
        assert!(to_freeze(&[lid_slept], TAB_FREEZE_DELAY, SPACE_FREEZE_DELAY).is_empty());
        assert!(to_sleep(&[lid_slept], HOUR).is_empty());
        assert_eq!(to_archive(&[lid_slept], 12 * HOUR, NOW), [1]);
    }

    #[test]
    fn has_work_in_it_traverses_open_shadow_dom_and_checks_checked_state() {
        assert!(HAS_WORK_IN_IT.contains("rootBusy(d, 0)"));
        assert!(HAS_WORK_IN_IT.contains("el.shadowRoot"));
        assert!(HAS_WORK_IN_IT.contains("shadowDepth >= 8"));
        assert!(HAS_WORK_IN_IT.contains("f.checked !== f.defaultChecked"));

        let driver = format!(
            r#"
const assert = require('node:assert/strict');
function makeRoot({{ media = [], pip = null, fields = [], all = [] }} = {{}}) {{
  return {{
    pictureInPictureElement: pip,
    querySelectorAll(sel) {{
      if (sel === 'audio, video') return media;
      if (sel === 'textarea, input') return fields;
      if (sel === '*') return all;
      return [];
    }},
  }};
}}
function evalWithDoc(doc) {{
  globalThis.window = {{ document: doc, frames: [] }};
  return ({expr});
}}
const cleanField = (type = 'text', value = 'a', defaultValue = 'a') => ({{
  type, value, defaultValue, checked: false, defaultChecked: false, dispatchEvent: () => true,
}});
const dirtyField = (type = 'textarea', value = 'draft', defaultValue = '') => ({{
  type, value, defaultValue, checked: false, defaultChecked: false, dispatchEvent: () => true,
}});
const dirtyCheck = (type = 'checkbox') => ({{
  type, value: 'on', defaultValue: 'on', checked: true, defaultChecked: false,
}});
const dirtyRadio = () => dirtyCheck('radio');

assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [cleanField('textarea', '', '')] }}) }}],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [dirtyField()] }}) }}],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{
    all: [{{ shadowRoot: makeRoot({{ fields: [dirtyField()] }}) }}],
  }}) }}],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [dirtyCheck()] }}) }}],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{ fields: [dirtyRadio()] }}) }}],
}})), true);
assert.equal(evalWithDoc(makeRoot({{ fields: [dirtyField()] }})), true);
// An incomplete native input can display text while value is still empty.
for (const type of ['number', 'date']) {{
  for (const badInput of [false, true]) {{
    const field = {{ ...cleanField(type, '', ''), validity: {{ badInput }} }};
    assert.equal(evalWithDoc(makeRoot({{ fields: [field] }})), badInput);
  }}
}}
"#,
            expr = HAS_WORK_IN_IT
        );

        let Ok(output) = std::process::Command::new("node")
            .args(["-e", &driver])
            .output()
        else {
            return;
        };
        assert!(
            output.status.success(),
            "node HAS_WORK_IN_IT test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn has_work_in_it_detects_modified_select_elements() {
        assert!(HAS_WORK_IN_IT.contains("selectChanged"));
        assert!(HAS_WORK_IN_IT.contains("querySelectorAll('select')"));
        assert!(HAS_WORK_IN_IT.contains("o.selected !== o.defaultSelected"));
        assert!(HAS_WORK_IN_IT.contains("OPTGROUP"));

        let driver = format!(
            r#"
const assert = require('node:assert/strict');
function makeRoot({{ media = [], pip = null, fields = [], selects = [], all = [] }} = {{}}) {{
  return {{
    pictureInPictureElement: pip,
    querySelectorAll(sel) {{
      if (sel === 'audio, video') return media;
      if (sel === 'textarea, input') return fields;
      if (sel === 'select') return selects;
      if (sel === '*') return all;
      return [];
    }},
  }};
}}
function evalWithDoc(doc) {{
  globalThis.window = {{ document: doc, frames: [] }};
  return ({expr});
}}
const opt = (selected, defaultSelected = false, disabled = false, parentElement = null) => ({{
  selected, defaultSelected, disabled, parentElement,
}});
const disabledGroup = {{ tagName: 'OPTGROUP', disabled: true }};
const enabledGroup = {{ tagName: 'OPTGROUP', disabled: false }};
const makeSelect = (options, selectedIndex, {{ multiple = false, disabled = false, size = 0 }} = {{}}) => ({{
  options, selectedIndex, multiple, disabled, size, dispatchEvent: () => true,
}});

// Disabled controls with a trusted edit still need the normal default comparison.
for (const multiple of [true, false]) {{
  const s = makeSelect([opt(false, true), opt(true)], 1, {{ multiple, disabled: true }});
  s.dispatchEvent = () => false;
  assert.equal(evalWithDoc(makeRoot({{ selects: [s] }})), true);
  s.options = [opt(true, true), opt(false)];
  s.selectedIndex = 0;
  assert.equal(evalWithDoc(makeRoot({{ selects: [s] }})), false);
}}

// List boxes have no implicit selection, unlike a single-row dropdown.
for (const [size, index, dirty] of [[3, -1, false], [3, 0, true], [3, 1, true], [1, 0, false]]) {{
  const opts = [opt(index === 0), opt(index === 1)];
  assert.equal(evalWithDoc(makeRoot({{ selects: [makeSelect(opts, index, {{ size }})] }})), dirty);
}}
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false), opt(true, true)], 1, {{ size: 3 }})],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, true), opt(true, false)], 1, {{ disabled: true }})],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, false), opt(true, true)], 1)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, false), opt(false, true)], 0)],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, true), opt(true, true)], 1)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, true), opt(false, true)], 0)],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([
    opt(false, false, true),
    opt(false, false, false, disabledGroup),
    opt(true, false, false, enabledGroup),
    opt(false, false),
  ], 2)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([
    opt(false, false, true),
    opt(false, false, false, disabledGroup),
    opt(false, false, false, enabledGroup),
    opt(true, false),
  ], 3)],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(false, false, true), opt(false, false, false, disabledGroup)], -1)],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, true), opt(false, false)], 0, {{ multiple: true }})],
}})), false);
assert.equal(evalWithDoc(makeRoot({{
  selects: [makeSelect([opt(true, true), opt(true, false)], 0, {{ multiple: true }})],
}})), true);
assert.equal(evalWithDoc(makeRoot({{
  all: [{{ shadowRoot: makeRoot({{
    selects: [makeSelect([opt(false, true), opt(true, false)], 1)],
  }}) }}],
}})), true);
"#,
            expr = HAS_WORK_IN_IT
        );

        let Ok(output) = std::process::Command::new("node")
            .args(["-e", &driver])
            .output()
        else {
            return;
        };
        assert!(
            output.status.success(),
            "node HAS_WORK_IN_IT select test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
