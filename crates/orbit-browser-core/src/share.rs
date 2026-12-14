//! Pure screen-share ticket and active-share state machine, plus envelope parsing.

use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use orbit_core::page_channel::{is_page_id, open_envelope, origin_of};
use serde_json::Value;

/// What the script's messages start with, among a page's.
pub const PREFIX: &str = "orbit-share:";
pub const CHANNEL: &str = "orbit-share";
pub const RECEIVER: &str = "gpui.bridge.dc";
/// How long a chosen source waits for the page to start capturing it.
pub const TICKET_LIFETIME: Duration = Duration::from_secs(10);
/// How long an armed ticket waits for the engine to report the script's
/// request. It is asked for straight after, so this is plenty.
pub const ARMED_LIFETIME: Duration = Duration::from_secs(1);
/// How long the script gets to say it stopped before the page is reloaded,
/// or the user is offered that: Stop Sharing must not depend on the page.
pub const STOP_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Hello,
    /// The token arrived: a new document is up in the tab.
    Ready,
    Pick {
        id: String,
    },
    /// The script is about to ask for the chosen source.
    Capturing {
        id: String,
    },
    /// The chosen source could not be captured.
    Failed {
        id: String,
    },
    /// The script handed the page a captured stream.
    Sharing,
    /// None of the tracks the script handed out is live any more.
    Stopped,
}

/// Reads a message from a page, and the token it quotes. `None` for anything
/// malformed.
pub fn parse(text: &str) -> Option<(Message, Option<String>)> {
    let envelope = open_envelope(text)?;
    let id = || {
        envelope
            .body
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| is_page_id(id))
            .map(str::to_string)
    };
    let message = match envelope.kind.as_str() {
        "hello" => Message::Hello,
        "ready" => Message::Ready,
        "pick" => Message::Pick { id: id()? },
        "capturing" => Message::Capturing { id: id()? },
        "failed" => Message::Failed { id: id()? },
        "sharing" => Message::Sharing,
        "stopped" => Message::Stopped,
        _ => return None,
    };
    Some((message, envelope.token))
}

/// Which tabs are sharing, and which may start without another prompt.
#[derive(Default)]
pub struct ShareState {
    /// Tabs a source was just chosen for, when, and for which site.
    tickets: HashMap<u64, Ticket>,
    pub active: BTreeMap<u64, Share>,
    shares: u64,
}

/// A tab sharing, as far as the app knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub number: u64,
    /// The engine has reported video from the page since it started.
    pub live: bool,
    /// The script handed out this share's tracks, so its word that they
    /// stopped ends it.
    pub scripted: bool,
    /// Stop went unanswered during a call: the next Stop reloads the page.
    pub confirm_reload: bool,
}

/// What to do when the script did not answer Stop in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Nothing else is captured that a reload would cut off.
    Reload,
    /// The page is using the microphone, most likely a call: ask first.
    Confirm,
}

/// A source picked for a site, which lets one screen request of that site's
/// through without the strip, once the script has armed it.
struct Ticket {
    chosen: Instant,
    /// The origin the picker was opened for, as `origin_of` writes it.
    origin: String,
    armed: Option<Armed>,
}

/// When a ticket was armed, and the newest request the tab had by then:
/// whatever was already waiting was not the script's.
#[derive(Clone, Copy)]
struct Armed {
    at: Instant,
    after: u64,
}

impl ShareState {
    pub fn source_chosen(&mut self, tab: u64, origin: &str, now: Instant) {
        let origin = origin.to_string();
        self.tickets.insert(
            tab,
            Ticket {
                chosen: now,
                origin,
                armed: None,
            },
        );
    }

    /// The script in `tab`, at `origin`, is about to ask for the source that
    /// was chosen. `newest` is the newest request the tab has waiting. Says
    /// whether there was a ticket to arm: one, chosen not long ago for this
    /// site, and not armed before.
    pub fn arm(&mut self, tab: u64, origin: &str, newest: u64, now: Instant) -> bool {
        let Some(ticket) = self.tickets.get_mut(&tab) else {
            return false;
        };
        let fits = ticket.armed.is_none()
            && now.duration_since(ticket.chosen) < TICKET_LIFETIME
            && origin_of(origin).as_deref() == Some(ticket.origin.as_str());
        if fits {
            ticket.armed = Some(Armed {
                at: now,
                after: newest,
            });
        } else {
            self.tickets.remove(&tab);
        }
        fits
    }

    /// Which of `requests`, the screen requests `tab` has waiting, was
    /// already answered in the picker. Only one that came after the ticket
    /// was armed, from the site the picker named, and only if it is the only
    /// one: two at once could be the page's and the script's, and nothing
    /// tells them apart. The ticket is spent on the first look at a new
    /// request, whatever the answer; earlier ones are left to the strip.
    pub fn take_ticket(
        &mut self,
        tab: u64,
        requests: &[(u64, String)],
        now: Instant,
    ) -> Option<u64> {
        let ticket = self.tickets.get(&tab)?;
        let armed = ticket.armed?;
        if now.duration_since(armed.at) >= ARMED_LIFETIME {
            self.tickets.remove(&tab);
            return None;
        }
        let mut new = requests.iter().filter(|(id, _)| *id > armed.after);
        let (id, origin) = new.next()?;
        let alone = new.next().is_none();
        let ticket = self.tickets.remove(&tab)?;
        (alone && origin_of(origin).as_deref() == Some(ticket.origin.as_str())).then_some(*id)
    }

    pub fn started(&mut self, tab: u64) {
        self.shares += 1;
        let number = self.shares;
        let share = self.active.entry(tab).or_insert(Share {
            number,
            live: false,
            scripted: false,
            confirm_reload: false,
        });
        share.number = number;
        share.confirm_reload = false;
    }

    /// The script in `tab` handed the page a stream. A share it reports is
    /// one to show even if the app has not seen it start.
    pub fn script_sharing(&mut self, tab: u64) {
        if !self.active.contains_key(&tab) {
            self.started(tab);
        }
        if let Some(share) = self.active.get_mut(&tab) {
            share.scripted = true;
        }
    }

    /// The script in `tab` says its tracks have all stopped. Says whether
    /// that ended a share: only one the script handed out.
    pub fn script_stopped(&mut self, tab: u64) -> bool {
        let ended = self.active.get(&tab).is_some_and(|share| share.scripted);
        if ended {
            self.ended(tab);
        }
        ended
    }

    /// A new document is up in `tab`: its script holds none of the last one's
    /// tracks.
    pub fn new_document(&mut self, tab: u64) {
        self.tickets.remove(&tab);
        if let Some(share) = self.active.get_mut(&tab) {
            share.scripted = false;
        }
    }

    /// Whether the user has been asked to confirm reloading `tab`.
    pub fn confirming(&self, tab: u64) -> bool {
        self.active
            .get(&tab)
            .is_some_and(|share| share.confirm_reload)
    }

    /// Stop on share `number` went unanswered. `call` says whether the page
    /// is using the microphone. `None` if that share has ended meanwhile.
    pub fn stop_unanswered(&mut self, tab: u64, number: u64, call: bool) -> Option<Fallback> {
        let share = self
            .active
            .get_mut(&tab)
            .filter(|share| share.number == number)?;
        if call {
            share.confirm_reload = true;
            Some(Fallback::Confirm)
        } else {
            Some(Fallback::Reload)
        }
    }

    /// Clears any pending ticket for `tab` without ending an active share.
    pub fn clear_ticket(&mut self, tab: u64) {
        self.tickets.remove(&tab);
    }

    /// The tab has nothing to share any more, or never got as far.
    pub fn ended(&mut self, tab: u64) {
        self.tickets.remove(&tab);
        self.active.remove(&tab);
    }

    /// What the engine says about video from `tab`, the one thing here a page
    /// cannot fake. Says whether that ended a share.
    pub fn video_reported(&mut self, tab: u64, video: bool) -> bool {
        let Some(share) = self.active.get_mut(&tab) else {
            return false;
        };
        if video {
            share.live = true;
            return false;
        }
        let ended = share.live;
        if ended {
            self.ended(tab);
        }
        ended
    }

    /// Drops a share that never came to anything.
    pub fn expire(&mut self, tab: u64, number: u64) -> bool {
        let stale = self
            .active
            .get(&tab)
            .is_some_and(|share| share.number == number && !share.live && !share.scripted);
        if stale {
            self.ended(tab);
        }
        stale
    }

    /// Takes in a share from a tab that came from another window.
    pub fn adopt(&mut self, tab: u64, share: Share) -> u64 {
        self.shares += 1;
        let number = self.shares;
        self.active.insert(tab, Share { number, ..share });
        number
    }

    pub fn share_of(&self, tab: u64) -> Option<u64> {
        self.active.get(&tab).map(|share| share.number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_reads_back_from_its_message() {
        let (message, token) = parse(r#"{"kind":"pick","id":"r0","token":"t"}"#).unwrap();
        assert_eq!(message, Message::Pick { id: "r0".into() });
        assert_eq!(token.as_deref(), Some("t"));
    }

    #[test]
    fn a_request_id_only_gets_through_if_it_is_a_plain_name() {
        assert!(parse(r#"{"kind":"pick"}"#).is_none());
        assert!(parse(r#"{"kind":"pick","id":"');alert(1)//"}"#).is_none());
        assert!(parse(r#"{"kind":"failed","id":7}"#).is_none());
        assert!(parse(r#"{"kind":"share everything"}"#).is_none());
    }

    const MEET: &str = "https://meet.google.com/";

    fn screen(id: u64, origin: &str) -> (u64, String) {
        (id, origin.to_string())
    }

    #[test]
    fn a_capturing_message_reads_back_too() {
        let (message, _) = parse(r#"{"kind":"capturing","id":"r1","token":"t"}"#).unwrap();
        assert_eq!(message, Message::Capturing { id: "r1".into() });
    }

    #[test]
    fn an_armed_source_lets_the_next_request_through_once() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        assert!(state.arm(1, MEET, 4, now));
        assert_eq!(state.take_ticket(2, &[screen(5, MEET)], now), None);
        assert_eq!(state.take_ticket(1, &[screen(5, MEET)], now), Some(5));
        assert_eq!(state.take_ticket(1, &[screen(6, MEET)], now), None);
    }

    #[test]
    fn a_chosen_source_does_nothing_until_it_is_armed() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        // The page asking for itself, between the pick and the script.
        assert_eq!(state.take_ticket(1, &[screen(1, MEET)], now), None);
        // That request stays the strip's once the script arms the ticket.
        assert!(state.arm(1, MEET, 1, now));
        assert_eq!(
            state.take_ticket(1, &[screen(1, MEET), screen(2, MEET)], now),
            Some(2)
        );
    }

    #[test]
    fn a_ticket_is_armed_once() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        assert!(state.arm(1, MEET, 0, now));
        assert!(!state.arm(1, MEET, 0, now));
        assert_eq!(state.take_ticket(1, &[screen(1, MEET)], now), None);
    }

    #[test]
    fn two_new_requests_at_once_both_go_to_the_strip() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        state.arm(1, MEET, 0, now);
        let both = [screen(1, MEET), screen(2, MEET)];
        assert_eq!(state.take_ticket(1, &both, now), None);
        assert_eq!(state.take_ticket(1, &both[1..], now), None);
    }

    #[test]
    fn an_armed_ticket_lasts_a_second() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        state.arm(1, MEET, 0, now);
        let late = now + ARMED_LIFETIME;
        assert_eq!(state.take_ticket(1, &[screen(1, MEET)], late), None);
        assert_eq!(state.take_ticket(1, &[screen(1, MEET)], now), None);
    }

    #[test]
    fn a_chosen_source_is_only_for_the_site_it_was_chosen_for() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        assert!(!state.arm(1, "https://ads.example/", 0, now));
        // And the ticket is spent: the real site has to ask again.
        assert!(!state.arm(1, MEET, 0, now));
        state.source_chosen(1, MEET, now);
        state.arm(1, MEET, 0, now);
        let frame = [screen(1, "https://ads.example/")];
        assert_eq!(state.take_ticket(1, &frame, now), None);
        assert_eq!(state.take_ticket(1, &[screen(2, MEET)], now), None);
    }

    #[test]
    fn the_engine_s_spelling_of_the_origin_still_matches() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        assert!(state.arm(1, "https://Meet.Google.com/call", 0, now));
        let request = [screen(1, "https://Meet.Google.com")];
        assert_eq!(state.take_ticket(1, &request, now), Some(1));
    }

    #[test]
    fn a_page_without_a_chosen_source_goes_through_the_strip() {
        let mut state = ShareState::default();
        let now = Instant::now();
        assert!(!state.arm(1, MEET, 0, now));
        assert_eq!(state.take_ticket(1, &[screen(1, MEET)], now), None);
    }

    #[test]
    fn a_chosen_source_does_not_wait_forever() {
        let mut state = ShareState::default();
        let chosen = Instant::now();
        state.source_chosen(1, MEET, chosen);
        assert!(!state.arm(1, MEET, 0, chosen + TICKET_LIFETIME));
    }

    #[test]
    fn a_failed_attempt_takes_its_way_through_the_strip_with_it() {
        let mut state = ShareState::default();
        let now = Instant::now();
        state.source_chosen(1, MEET, now);
        state.arm(1, MEET, 0, now);
        state.ended(1);
        assert_eq!(state.take_ticket(1, &[screen(1, MEET)], now), None);
    }

    #[test]
    fn the_script_s_messages_read_back() {
        let (message, token) = parse(r#"{"kind":"stopped","token":"t"}"#).unwrap();
        assert_eq!(message, Message::Stopped);
        assert_eq!(token.as_deref(), Some("t"));
        let (message, _) = parse(r#"{"kind":"sharing","token":"t"}"#).unwrap();
        assert_eq!(message, Message::Sharing);
    }

    #[test]
    fn stopping_the_screen_in_a_call_ends_the_share_while_the_camera_runs() {
        let mut state = ShareState::default();
        state.started(1);
        // The camera, and then the screen: the engine sees video throughout.
        state.video_reported(1, true);
        state.script_sharing(1);
        assert!(state.script_stopped(1));
        assert_eq!(state.share_of(1), None);
        // The camera going on afterwards is not a share.
        assert!(!state.video_reported(1, true));
        assert_eq!(state.share_of(1), None);
    }

    #[test]
    fn the_script_cannot_end_a_share_it_did_not_hand_out() {
        let mut state = ShareState::default();
        // Allowed in the strip for a frame, where the script does not run.
        state.started(1);
        state.video_reported(1, true);
        assert!(!state.script_stopped(1));
        assert!(state.share_of(1).is_some());
        // Nor one from the document before the last navigation.
        state.script_sharing(1);
        state.new_document(1);
        assert!(!state.script_stopped(1));
        assert!(state.video_reported(1, false));
    }

    #[test]
    fn a_share_the_script_reports_shows_even_if_it_started_unseen() {
        let mut state = ShareState::default();
        state.script_sharing(1);
        let number = state.share_of(1).unwrap();
        // The camera already on hides the screen's start from the engine.
        assert!(!state.expire(1, number));
        assert!(state.share_of(1).is_some());
    }

    #[test]
    fn an_unanswered_stop_reloads_only_when_no_call_would_be_cut_off() {
        let mut state = ShareState::default();
        state.started(1);
        let number = state.share_of(1).unwrap();
        assert_eq!(
            state.stop_unanswered(1, number, false),
            Some(Fallback::Reload)
        );
        assert!(!state.confirming(1));
        assert_eq!(
            state.stop_unanswered(1, number, true),
            Some(Fallback::Confirm)
        );
        assert!(state.confirming(1));
        // A share started since is not the one that went unanswered.
        state.started(1);
        assert!(!state.confirming(1));
        assert_eq!(state.stop_unanswered(1, number, true), None);
        state.ended(1);
        assert_eq!(state.stop_unanswered(1, number, false), None);
    }

    #[test]
    fn the_engine_ends_a_share_once_it_has_seen_it() {
        let mut state = ShareState::default();
        state.started(1);
        // Reported before the capture has got going.
        assert!(!state.video_reported(1, false));
        assert!(state.share_of(1).is_some());
        assert!(!state.video_reported(1, true));
        assert!(state.video_reported(1, false));
        assert_eq!(state.share_of(1), None);
    }

    #[test]
    fn a_share_that_never_went_live_expires_but_a_live_one_does_not() {
        let mut state = ShareState::default();
        state.started(1);
        let number = state.share_of(1).unwrap();
        state.video_reported(1, true);
        assert!(!state.expire(1, number));
        assert!(state.share_of(1).is_some());
        state.started(2);
        let number = state.share_of(2).unwrap();
        assert!(state.expire(2, number));
    }

    #[test]
    fn a_second_try_does_not_forget_the_first_share_is_live() {
        let mut state = ShareState::default();
        state.started(1);
        state.video_reported(1, true);
        state.started(1);
        let number = state.share_of(1).unwrap();
        assert!(!state.expire(1, number));
    }

    #[test]
    fn a_share_can_move_to_another_window() {
        let mut from = ShareState::default();
        from.started(1);
        from.video_reported(1, true);
        let share = from.active[&1];
        let mut to = ShareState::default();
        to.adopt(7, share);
        assert!(to.video_reported(7, false));
    }

    #[test]
    fn a_new_share_is_not_mistaken_for_the_one_being_stopped() {
        let mut state = ShareState::default();
        state.started(1);
        let stopping = state.share_of(1);
        state.ended(1);
        assert_eq!(state.share_of(1), None);
        state.started(1);
        assert_ne!(state.share_of(1), stopping);
    }
}
