//! Pure audio playback tracking and `audio.js` report parsing.

use std::collections::HashMap;

use serde_json::Value;

/// What the script's messages start with, among a page's messages.
pub const MESSAGE_PREFIX: &str = "orbit-audio:";
/// The longest report the script sends has room to spare in this.
pub const MAX_REPORT: usize = 128;
pub const MAX_FRAME_ID: usize = 32;
/// How many frames of one tab are listened to. A page can make up any number.
pub const MAX_FRAMES: usize = 32;

/// Pauses what is playing, and marks it for [`RESUME`].
pub const PAUSE: &str = r#"document.querySelectorAll('video, audio').forEach(media => {
  if (!media.paused) { media.orbitPaused = true; media.pause(); }
})"#;
/// Resumes media paused via [`PAUSE`].
pub const RESUME: &str = r#"document.querySelectorAll('video, audio').forEach(media => {
  if (media.orbitPaused) { delete media.orbitPaused; media.play().catch(() => {}); }
})"#;

/// Has every frame say again what it is doing.
pub const REPORT_AGAIN: &str = "dispatchEvent(new Event('orbit-audio-again'))";

/// What one frame says about itself.
#[derive(Debug, PartialEq, Eq)]
pub struct AudioReport {
    pub frame: String,
    pub playing: bool,
    pub audible: bool,
}

/// The report in a message from the page, if it is one and it makes sense.
pub fn parse_report(message: &str) -> Option<AudioReport> {
    let body = message.strip_prefix(MESSAGE_PREFIX)?;
    if body.len() > MAX_REPORT {
        return None;
    }
    let report: Value = serde_json::from_str(body).ok()?;
    let frame = report.get("frame")?.as_str()?;
    if frame.is_empty() || frame.len() > MAX_FRAME_ID {
        return None;
    }
    let playing = report.get("playing")?.as_bool()?;
    let audible = report.get("audible")?.as_bool()?;
    Some(AudioReport {
        frame: frame.to_string(),
        playing,
        audible: playing && audible,
    })
}

#[derive(Default)]
struct TabAudio {
    /// The frames playing something, and whether each can be heard.
    frames: HashMap<String, bool>,
    /// Paused from the sidebar, so the sidebar keeps offering to resume it.
    paused_here: bool,
    /// When it last started playing, on `AudioState::clock`.
    started: u64,
}

impl TabAudio {
    fn is_playing(&self) -> bool {
        !self.frames.is_empty()
    }

    fn is_audible(&self) -> bool {
        self.frames.values().any(|audible| *audible)
    }
}

/// One window's tabs with something playing.
#[derive(Default)]
pub struct AudioState {
    tabs: HashMap<u64, TabAudio>,
    /// Counts reports, which orders tabs by when they started.
    clock: u64,
}

impl AudioState {
    /// Takes in a report for `tab`. Says whether that changes anything shown.
    pub fn report(&mut self, tab: u64, report: AudioReport) -> bool {
        self.clock += 1;
        let clock = self.clock;
        let audio = self.tabs.entry(tab).or_default();
        let was_playing = audio.is_playing();
        let changed = if !report.playing {
            audio.frames.remove(&report.frame).is_some()
        } else if audio.frames.len() < MAX_FRAMES || audio.frames.contains_key(&report.frame) {
            audio.frames.insert(report.frame, report.audible) != Some(report.audible)
        } else {
            false
        };
        if audio.is_playing() {
            audio.paused_here = false;
            if !was_playing {
                audio.started = clock;
            }
        } else if !audio.paused_here {
            self.tabs.remove(&tab);
        }
        changed
    }

    pub fn is_playing(&self, tab: u64) -> bool {
        self.tabs.get(&tab).is_some_and(TabAudio::is_playing)
    }

    pub fn is_audible(&self, tab: u64) -> bool {
        self.tabs.get(&tab).is_some_and(TabAudio::is_audible)
    }

    /// The tab was paused from the sidebar.
    pub fn paused_here(&mut self, tab: u64) {
        if let Some(audio) = self.tabs.get_mut(&tab) {
            audio.paused_here = true;
        }
    }

    /// The tab is on show, so it needs no controls of its own any more.
    pub fn tab_shown(&mut self, tab: u64) {
        if let Some(audio) = self.tabs.get_mut(&tab) {
            audio.paused_here = false;
        }
    }

    pub fn forget(&mut self, tab: u64) {
        self.tabs.remove(&tab);
    }

    /// The tab the sidebar's controls are for: the last to start of those
    /// that can be heard, or else the last paused there, leaving out any
    /// `skip` says to. A video playing without sound gets none: pages stop
    /// those themselves once their tab is left, and the controls only showed
    /// for the moment that took.
    pub fn player(&self, skip: impl Fn(u64) -> bool) -> Option<u64> {
        self.tabs
            .iter()
            .filter(|(id, audio)| !skip(**id) && (audio.is_audible() || audio.paused_here))
            .max_by_key(|(_, audio)| (audio.is_audible(), audio.started))
            .map(|(id, _)| *id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(frame: &str, playing: bool, audible: bool) -> AudioReport {
        AudioReport {
            frame: frame.into(),
            playing,
            audible,
        }
    }

    #[test]
    fn a_report_reads_back_from_its_message() {
        assert_eq!(
            parse_report(r#"orbit-audio:{"frame":"a1","playing":true,"audible":true}"#),
            Some(report("a1", true, true))
        );
    }

    #[test]
    fn someone_else_s_message_is_not_a_report() {
        assert_eq!(parse_report(r#"orbit-call:{"mic":true}"#), None);
        assert_eq!(parse_report("orbit-audio:"), None);
    }

    #[test]
    fn a_report_that_does_not_add_up_is_dropped() {
        for message in [
            "orbit-audio:not json",
            "orbit-audio:[1,2]",
            r#"orbit-audio:{"frame":"a"}"#,
            r#"orbit-audio:{"frame":1,"playing":true,"audible":true}"#,
            r#"orbit-audio:{"frame":"","playing":true,"audible":true}"#,
            r#"orbit-audio:{"frame":"a","playing":"yes","audible":true}"#,
        ] {
            assert_eq!(parse_report(message), None, "{message}");
        }
    }

    #[test]
    fn an_oversized_report_is_not_even_read() {
        let frame = "a".repeat(MAX_FRAME_ID + 1);
        let message = format!(r#"orbit-audio:{{"frame":"{frame}","playing":true,"audible":true}}"#);
        assert_eq!(parse_report(&message), None);
        let message = format!("orbit-audio:{}", " ".repeat(MAX_REPORT + 1));
        assert_eq!(parse_report(&message), None);
    }

    #[test]
    fn nothing_is_heard_from_what_is_not_playing() {
        let message = r#"orbit-audio:{"frame":"a","playing":false,"audible":true}"#;
        assert_eq!(parse_report(message), Some(report("a", false, false)));
    }

    #[test]
    fn a_tab_is_heard_while_any_of_its_frames_is() {
        let mut audio = AudioState::default();
        assert!(audio.report(1, report("a", true, true)));
        assert!(audio.report(1, report("b", true, false)));
        assert!(audio.is_audible(1));
        assert!(audio.report(1, report("a", false, false)));
        assert!(!audio.is_audible(1));
        assert!(audio.is_playing(1));
        assert!(audio.report(1, report("b", false, false)));
        assert!(!audio.is_playing(1));
    }

    #[test]
    fn saying_the_same_thing_again_changes_nothing() {
        let mut audio = AudioState::default();
        assert!(audio.report(1, report("a", true, true)));
        assert!(!audio.report(1, report("a", true, true)));
        assert!(!audio.report(2, report("z", false, false)));
    }

    #[test]
    fn a_page_cannot_make_up_frames_without_end() {
        let mut audio = AudioState::default();
        for frame in 0..MAX_FRAMES * 3 {
            audio.report(1, report(&frame.to_string(), true, true));
        }
        assert_eq!(audio.tabs[&1].frames.len(), MAX_FRAMES);
        // One already known can still say it stopped.
        assert!(audio.report(1, report("0", false, false)));
    }

    #[test]
    fn a_video_without_sound_gets_no_controls() {
        let mut audio = AudioState::default();
        audio.report(1, report("a", true, false));
        assert_eq!(audio.player(|_| false), None);
        audio.report(1, report("a", true, true));
        assert_eq!(audio.player(|_| false), Some(1));
    }

    #[test]
    fn the_sidebar_follows_the_last_tab_to_start() {
        let mut audio = AudioState::default();
        audio.report(1, report("a", true, true));
        audio.report(2, report("b", true, true));
        assert_eq!(audio.player(|_| false), Some(2));
        assert_eq!(audio.player(|id| id == 2), Some(1));
        assert_eq!(audio.player(|_| true), None);
    }

    #[test]
    fn a_tab_paused_on_its_own_leaves_the_sidebar() {
        let mut audio = AudioState::default();
        audio.report(1, report("a", true, true));
        audio.report(1, report("a", false, false));
        assert_eq!(audio.player(|_| false), None);
    }

    #[test]
    fn a_tab_paused_from_the_sidebar_stays_there_to_be_resumed() {
        let mut audio = AudioState::default();
        audio.report(1, report("a", true, true));
        audio.paused_here(1);
        audio.report(1, report("a", false, false));
        assert_eq!(audio.player(|_| false), Some(1));
        audio.report(1, report("a", true, true));
        assert!(!audio.tabs[&1].paused_here);
    }

    #[test]
    fn something_playing_goes_ahead_of_something_paused() {
        let mut audio = AudioState::default();
        audio.report(1, report("a", true, true));
        audio.paused_here(1);
        audio.report(1, report("a", false, false));
        audio.report(2, report("b", true, true));
        audio.report(2, report("b", false, false));
        audio.report(3, report("c", true, true));
        assert_eq!(audio.player(|_| false), Some(3));
        audio.report(1, report("a", true, true));
        assert_eq!(audio.player(|_| false), Some(1));
    }

    #[test]
    fn going_to_a_paused_tab_takes_it_off_the_sidebar() {
        let mut audio = AudioState::default();
        audio.report(1, report("a", true, true));
        audio.paused_here(1);
        audio.report(1, report("a", false, false));
        audio.tab_shown(1);
        assert_eq!(audio.player(|_| false), None);
    }
}
