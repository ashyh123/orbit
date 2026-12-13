//! The session file: what was open, so it can come back after a quit or a
//! crash. This is only the format and the file. Taking a window's state and
//! putting it back is in `browser/session.rs`.
//!
//! Reading never fails. Whatever cannot be understood, from a newer version or
//! a damaged file, is left out and the rest is restored.

use std::{
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};

/// What this build writes.
const VERSION: u64 = 1;
/// How many closed tabs each window keeps for Cmd-Shift-T across a quit.
const CLOSED_KEPT: usize = 100;
/// How much of a window's title strip has to be on a display, in points, for
/// it to come back where it was. Less and it could not be dragged.
const MIN_VISIBLE: (f32, f32) = (120., 30.);

/// Seconds since the epoch, which survive a restart where an `Instant` does
/// not.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn deserialize_lenient_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let Ok(items) = Vec::<Value>::deserialize(deserializer) else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

fn deserialize_lenient_opt<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let v = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(v).ok())
}

fn deserialize_current_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let url = String::deserialize(deserializer)?;
    if url.is_empty() {
        return Err(serde::de::Error::custom("empty url"));
    }
    Ok(crate::extensions::current_address(&url))
}

fn deserialize_non_empty_opt<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.filter(|s| !s.is_empty()))
}

mod double_option {
    use super::*;
    pub fn serialize<S: Serializer>(
        value: &Option<Option<String>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => inner.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<String>>, D::Error> {
        Ok(Some(Option::<String>::deserialize(deserializer)?))
    }
}

/// A Today tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    #[serde(deserialize_with = "deserialize_current_url")]
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// What it was renamed to, if it was.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_empty_opt"
    )]
    pub name: Option<String>,
    /// When it was last showing, in seconds since the epoch.
    #[serde(default)]
    pub last_used: u64,
    /// The profile it was in, `Some(None)` being Main. `None` if the file is
    /// older than that, and it takes its space's.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub profile: Option<Option<String>>,
}

/// A tab that a window points at. Pins and favorites live in the preferences,
/// so they are named by where they are pinned; tab ids do not outlast a run.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabRef {
    /// A place in the space's Today list.
    Today(usize),
    Pin(#[serde(deserialize_with = "deserialize_current_url")] String),
    Favorite(#[serde(deserialize_with = "deserialize_current_url")] String),
    #[serde(rename = "pin_at")]
    PinAt(
        #[serde(deserialize_with = "deserialize_current_url")] String,
        usize,
    ),
    #[serde(rename = "favorite_at")]
    FavoriteAt(
        #[serde(deserialize_with = "deserialize_current_url")] String,
        usize,
    ),
}

impl Serialize for TabRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Today(index) => json!({ "today": index }).serialize(serializer),
            Self::Pin(url) => json!({ "pin": url }).serialize(serializer),
            Self::Favorite(url) => json!({ "favorite": url }).serialize(serializer),
            Self::PinAt(url, occurrence) => {
                json!({ "pin_at": [url, occurrence] }).serialize(serializer)
            }
            Self::FavoriteAt(url, occurrence) => {
                json!({ "favorite_at": [url, occurrence] }).serialize(serializer)
            }
        }
    }
}

fn default_share() -> f32 {
    0.5
}

fn deserialize_share<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    Ok(Option::<f64>::deserialize(deserializer)?
        .map(|n| n as f32)
        .filter(|n| n.is_finite())
        .unwrap_or(0.5))
}

/// Two or more tabs that showed together in a split or multi-pane layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedSplit {
    pub left: TabRef,
    pub right: TabRef,
    /// How much of the width the left one had, from 0 to 1.
    #[serde(default = "default_share", deserialize_with = "deserialize_share")]
    pub share: f32,
    /// Whether the two shared the right one's row in the sidebar.
    #[serde(default)]
    pub row_is_right: bool,
    /// Multi-pane layout kind (e.g. "cols2", "cols3", "main_stack", "grid2x2").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Additional panes beyond `left` and `right` in 3- or 4-pane layouts.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_lenient_vec"
    )]
    pub extra: Vec<TabRef>,
}

/// What a window had in one space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpaceTabs {
    pub space: u64,
    /// Which of its tabs showed together.
    #[serde(default, deserialize_with = "deserialize_lenient_vec")]
    pub splits: Vec<SavedSplit>,
    #[serde(default, deserialize_with = "deserialize_lenient_vec")]
    pub today: Vec<SavedTab>,
    /// The tab showing when the window last left the space.
    #[serde(default, deserialize_with = "deserialize_lenient_opt")]
    pub last_active: Option<TabRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowMode {
    Maximized,
    Fullscreen,
    #[default]
    #[serde(other)]
    Windowed,
}

/// A rectangle on the screen, in points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    fn overlap(&self, other: &Rect) -> (f32, f32) {
        let width = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let height = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        (width, height)
    }
}

/// Where a window was. gpui gives a window's bounds relative to its display,
/// so they mean nothing without it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    #[serde(flatten)]
    pub bounds: Rect,
    #[serde(default)]
    pub mode: WindowMode,
    #[serde(default, deserialize_with = "deserialize_lenient_opt")]
    pub display: Option<u64>,
}

/// Whether a window at `bounds` can be reached on `display`, which can have
/// changed size since it was there. The top is what counts: it is what the
/// window is dragged by.
pub fn reachable(bounds: &Rect, display: &Rect) -> bool {
    let strip = Rect {
        height: MIN_VISIBLE.1,
        ..*bounds
    };
    let (width, height) = strip.overlap(display);
    width >= MIN_VISIBLE.0 && height >= MIN_VISIBLE.1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosedTab {
    #[serde(deserialize_with = "deserialize_current_url")]
    pub url: String,
    #[serde(default)]
    pub title: String,
}

/// One window, as it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    #[serde(default, deserialize_with = "deserialize_placement_opt")]
    pub placement: Option<Placement>,
    /// The space showing, by id.
    #[serde(default, deserialize_with = "deserialize_lenient_opt")]
    pub current_space: Option<u64>,
    /// The tab showing.
    #[serde(default, deserialize_with = "deserialize_lenient_opt")]
    pub active: Option<TabRef>,
    #[serde(default, deserialize_with = "deserialize_lenient_vec")]
    pub spaces: Vec<SpaceTabs>,
    /// Most recent last, for Cmd-Shift-T.
    #[serde(default, deserialize_with = "deserialize_lenient_vec")]
    pub closed: Vec<ClosedTab>,
}

impl SavedWindow {
    /// Whether there is anything to bring back. A window with nothing in it
    /// opens like a new one.
    pub fn has_tabs(&self) -> bool {
        self.active.is_some() || self.spaces.iter().any(|space| !space.today.is_empty())
    }

    /// Whether it is worth opening: with every tab closed, what was closed
    /// can still be reopened.
    pub fn worth_restoring(&self) -> bool {
        self.has_tabs() || !self.closed.is_empty()
    }
}

/// A tab that was dragged out of its window, into a little one of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedLittle {
    pub tab: SavedTab,
    #[serde(default, deserialize_with = "deserialize_placement_opt")]
    pub placement: Option<Placement>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// The last run saved this on its way out, rather than dying mid-run.
    #[serde(default = "default_true")]
    pub clean_exit: bool,
    #[serde(default, deserialize_with = "deserialize_lenient_vec")]
    pub windows: Vec<SavedWindow>,
    /// The tabs out in little windows.
    #[serde(default, deserialize_with = "deserialize_lenient_vec")]
    pub little: Vec<SavedLittle>,
}

impl Default for Session {
    /// A first launch: no windows, and nothing that went wrong.
    fn default() -> Self {
        Self {
            clean_exit: true,
            windows: Vec::new(),
            little: Vec::new(),
        }
    }
}

fn deserialize_placement_opt<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Placement>, D::Error> {
    let v = Value::deserialize(deserializer)?;
    let Ok(p) = serde_json::from_value::<Placement>(v) else {
        return Ok(None);
    };
    let b = &p.bounds;
    let valid = b.x.is_finite()
        && b.y.is_finite()
        && b.width.is_finite()
        && b.height.is_finite()
        && b.width > 0.
        && b.height > 0.;
    Ok(valid.then_some(p))
}

#[cfg(test)]
impl SavedSplit {
    fn to_json(&self) -> Value {
        json!(self)
    }
    fn from_json(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}

#[cfg(test)]
fn placement_from_json(value: &Value) -> Option<Placement> {
    serde_json::from_value(json!({ "placement": value }))
        .ok()
        .and_then(|w: SavedWindow| w.placement)
}

#[cfg(test)]
fn window_to_json(window: &SavedWindow) -> Value {
    let kept_from = window.closed.len().saturating_sub(CLOSED_KEPT);
    let mut w = window.clone();
    w.closed = w.closed[kept_from..].to_vec();
    json!(w)
}

#[cfg(test)]
fn window_from_json(value: &Value) -> Option<SavedWindow> {
    value
        .is_object()
        .then(|| serde_json::from_value(value.clone()).ok())
        .flatten()
}

#[cfg(test)]
fn tab_from_json(value: &Value) -> Option<SavedTab> {
    serde_json::from_value(value.clone()).ok()
}

#[cfg(test)]
fn tab_to_json(tab: &SavedTab) -> Value {
    json!(tab)
}

/// The session as JSON.
pub fn to_json(session: &Session) -> Value {
    let windows: Vec<SavedWindow> = session
        .windows
        .iter()
        .map(|w| {
            let kept_from = w.closed.len().saturating_sub(CLOSED_KEPT);
            SavedWindow {
                closed: w.closed[kept_from..].to_vec(),
                ..w.clone()
            }
        })
        .collect();
    json!({
        "version": VERSION,
        "clean_exit": session.clean_exit,
        "windows": windows,
        "little": session.little,
    })
}

/// What can be understood of a session. Fields a newer version added are
/// ignored; a file without the mark of a clean exit is taken to have had one,
/// as there is no telling.
pub fn from_json(value: &Value) -> Session {
    let version = value.get("version").and_then(Value::as_u64);
    if version.is_some_and(|version| version > VERSION) {
        log::warn!("the session file is from a newer Orbit; restoring what can be read");
    }
    serde_json::from_value(value.clone()).unwrap_or_default()
}

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("session.json"))
}

/// The session the last run left, for the launch that is going to run: the
/// file is marked as a run that has not quit before anything of it is
/// restored. A window's first save comes a moment after it opens, and a page
/// that takes the browser down sooner than that would otherwise leave the
/// file saying the run before had quit, and be loaded again every launch.
/// Only for the copy that stays: one that hands over to a copy already
/// running must leave the file alone.
pub fn load_to_run() -> Session {
    match path() {
        Some(path) => load_to_run_at(&path),
        None => Session::default(),
    }
}

fn load_to_run_at(path: &std::path::Path) -> Session {
    let mut file = crate::prefs::load_object(path).into_map();
    let session = from_json(&Value::Object(file.clone()));
    if session.clean_exit {
        // The file as it is, fields of a newer version included, with only
        // the mark changed. Under the lock the saves take, though none can
        // be on its way this early.
        let _written = WRITTEN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        file.insert("clean_exit".into(), Value::Bool(false));
        let bytes = Value::Object(file).to_string();
        if let Err(error) = crate::prefs::write_atomic(path, bytes.as_bytes()) {
            log::warn!("could not mark the session as running: {error}");
        }
    }
    session
}

/// Sets the session file aside, for when restoring it is what went wrong.
/// Says where it went: it is renamed, not deleted.
pub fn set_aside() -> Option<PathBuf> {
    crate::prefs::set_aside(&path()?)
}

/// The newest generation written so far.
static WRITTEN: Mutex<u64> = Mutex::new(0);

/// Saves a session, unless a later `generation` got there first. Background
/// saves can finish out of order, and the last one has to win.
pub fn write(generation: u64, session: &Session) {
    let Some(path) = path() else {
        return;
    };
    let mut written = WRITTEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if generation >= *written {
        *written = generation;
        let bytes = to_json(session).to_string();
        if let Err(error) = crate::prefs::write_atomic(&path, bytes.as_bytes()) {
            log::warn!("could not save the session: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(url: &str) -> SavedTab {
        SavedTab {
            url: url.into(),
            title: format!("Title of {url}"),
            name: None,
            last_used: 1_700_000_000,
            profile: None,
        }
    }

    #[test]
    fn a_tab_keeps_its_profile_main_included() {
        for profile in [None, Some(None), Some(Some("Work".to_string()))] {
            let saved = SavedTab {
                profile,
                ..tab("https://a/")
            };
            assert_eq!(tab_from_json(&tab_to_json(&saved)), Some(saved));
        }
    }

    #[test]
    fn a_tab_keeps_the_name_it_was_given() {
        let saved = SavedTab {
            name: Some("Mail".into()),
            ..tab("https://a/")
        };
        assert_eq!(tab_from_json(&tab_to_json(&saved)), Some(saved));
    }

    fn session() -> Session {
        Session {
            clean_exit: false,
            windows: vec![
                SavedWindow {
                    placement: Some(Placement {
                        bounds: Rect {
                            x: -1440.,
                            y: 25.5,
                            width: 1280.,
                            height: 860.,
                        },
                        mode: WindowMode::Fullscreen,
                        display: Some(69_734_208),
                    }),
                    current_space: Some(1_730_000_000_000),
                    active: Some(TabRef::Today(1)),
                    spaces: vec![
                        SpaceTabs {
                            space: 1_730_000_000_000,
                            today: vec![tab("https://a.test/"), tab("https://b.test/?q=å")],
                            last_active: Some(TabRef::Pin("https://pin.test/".into())),
                            splits: vec![SavedSplit {
                                left: TabRef::Today(1),
                                right: TabRef::Pin("https://pin.test/".into()),
                                share: 0.25,
                                row_is_right: true,
                                layout: None,
                                extra: Vec::new(),
                            }],
                        },
                        SpaceTabs {
                            space: 2,
                            today: Vec::new(),
                            last_active: Some(TabRef::Favorite("https://fav.test/".into())),
                            splits: Vec::new(),
                        },
                    ],
                    closed: vec![ClosedTab {
                        url: "https://closed.test/".into(),
                        title: "Closed".into(),
                    }],
                },
                SavedWindow {
                    placement: None,
                    current_space: None,
                    active: None,
                    spaces: Vec::new(),
                    closed: Vec::new(),
                },
            ],
            little: vec![
                SavedLittle {
                    tab: tab("https://out.test/"),
                    placement: Some(Placement {
                        bounds: Rect {
                            x: 40.,
                            y: 60.,
                            width: 900.,
                            height: 700.,
                        },
                        mode: WindowMode::Windowed,
                        display: Some(1),
                    }),
                },
                SavedLittle {
                    tab: tab("https://nowhere.test/"),
                    placement: None,
                },
            ],
        }
    }

    #[test]
    fn a_session_survives_the_round_trip() {
        let session = session();
        let text = to_json(&session).to_string();
        let read = from_json(&serde_json::from_str(&text).unwrap());
        assert_eq!(read, session);
    }

    #[test]
    fn a_multipane_split_survives_the_round_trip() {
        let split = SavedSplit {
            left: TabRef::Today(0),
            right: TabRef::Today(1),
            share: 0.58,
            row_is_right: false,
            layout: Some("grid2x2".into()),
            extra: vec![
                TabRef::Pin("https://pin.test/".into()),
                TabRef::Favorite("https://fav.test/".into()),
            ],
        };
        let encoded = split.to_json();
        let decoded = SavedSplit::from_json(&encoded).unwrap();
        assert_eq!(decoded, split);

        // Legacy JSON without layout/extra fields stays backward compatible.
        let legacy = json!({
            "left": { "today": 0 },
            "right": { "today": 1 },
            "share": 0.4,
            "row_is_right": true,
        });
        let legacy_decoded = SavedSplit::from_json(&legacy).unwrap();
        assert_eq!(legacy_decoded.layout, None);
        assert!(legacy_decoded.extra.is_empty());
        assert_eq!(legacy_decoded.share, 0.4);
        assert!(legacy_decoded.row_is_right);
    }

    #[test]
    fn duplicate_pin_and_favorite_refs_round_trip_and_keep_legacy_json() {
        let legacy_pin: TabRef =
            serde_json::from_value(json!({ "pin": "https://a.test" })).unwrap();
        let legacy_fav: TabRef =
            serde_json::from_value(json!({ "favorite": "https://a.test" })).unwrap();
        assert_eq!(legacy_pin, TabRef::Pin("https://a.test".into()));
        assert_eq!(legacy_fav, TabRef::Favorite("https://a.test".into()));

        for tab_ref in [
            TabRef::Pin("https://a.test".into()),
            TabRef::PinAt("https://a.test".into(), 1),
            TabRef::Favorite("https://a.test".into()),
            TabRef::FavoriteAt("https://a.test".into(), 2),
        ] {
            let encoded = serde_json::to_value(&tab_ref).unwrap();
            let decoded: TabRef = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, tab_ref);
        }

        // Empty URLs are rejected for occurrence-aware variants too.
        assert!(serde_json::from_value::<TabRef>(json!({ "pin_at": ["", 1] })).is_err());
        assert!(serde_json::from_value::<TabRef>(json!({ "favorite_at": ["", 1] })).is_err());
    }

    #[test]
    fn a_launch_marks_the_session_as_not_having_quit_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("orbit-session-run-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let saved = json!({
            "version": 99,
            "clean_exit": true,
            "from_the_future": [1, 2],
            "windows": [{"spaces": [{"space": 3, "today": [{"url": "https://a.test/"}]}]}],
        });
        std::fs::write(&path, saved.to_string()).unwrap();
        // This launch is told the last run quit, and the next one that this
        // one did not, unless it saves on its way out.
        let first = load_to_run_at(&path);
        assert!(first.clean_exit);
        assert_eq!(first.windows.len(), 1);
        let kept: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(kept["clean_exit"], json!(false));
        assert_eq!(kept["from_the_future"], json!([1, 2]));
        assert_eq!(kept["windows"], saved["windows"]);
        let second = load_to_run_at(&path);
        assert!(!second.clean_exit);
        assert_eq!(second.windows, first.windows);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn nothing_saved_means_a_clean_first_launch() {
        assert_eq!(from_json(&json!({})), Session::default());
    }

    #[test]
    fn a_file_from_a_future_version_gives_what_it_can() {
        let read = from_json(&json!({
            "version": 99,
            "clean_exit": false,
            "profiles": {"new": "thing"},
            "windows": [{
                "tiling": "left",
                "active": {"split": [1, 2]},
                "spaces": [{
                    "space": 3,
                    "group": "unknown",
                    "today": [{"url": "https://a.test/", "pinned_by": "x"}],
                }],
            }],
        }));
        assert!(!read.clean_exit);
        assert_eq!(read.windows.len(), 1);
        let window = &read.windows[0];
        assert_eq!(window.active, None);
        assert_eq!(window.spaces[0].today[0].url, "https://a.test/");
    }

    #[test]
    fn a_damaged_file_loses_only_the_damaged_parts() {
        let read = from_json(&json!({
            "windows": [
                7,
                {
                    "placement": {"x": "left", "y": 0, "width": 800, "height": 600},
                    "current_space": "work",
                    "active": {"today": "first"},
                    "closed": [{"title": "no url"}, {"url": "https://kept.test/"}],
                    "spaces": [
                        "not a space",
                        {"today": [{"url": "https://no-space.test/"}]},
                        {
                            "space": 1,
                            "today": [{"url": ""}, {}, 3, {"url": "https://ok.test/"}],
                            "last_active": 12,
                        },
                    ],
                },
            ],
            "little": [3, {"placement": {}}, {"tab": {"url": "https://out.test/"}}],
        }));
        assert_eq!(read.little.len(), 1);
        assert_eq!(read.little[0].tab.url, "https://out.test/");
        assert_eq!(read.windows.len(), 1);
        let window = &read.windows[0];
        assert_eq!(window.placement, None);
        assert_eq!(window.current_space, None);
        assert_eq!(window.active, None);
        assert_eq!(window.closed.len(), 1);
        assert_eq!(window.spaces.len(), 1);
        assert_eq!(window.spaces[0].today.len(), 1);
        assert_eq!(window.spaces[0].today[0].url, "https://ok.test/");
        assert_eq!(window.spaces[0].last_active, None);
    }

    #[test]
    fn files_of_the_wrong_shape_are_empty_sessions() {
        for value in [json!(null), json!([1, 2]), json!({"windows": "many"})] {
            assert!(from_json(&value).windows.is_empty());
        }
    }

    #[test]
    fn impossible_window_sizes_are_dropped() {
        let value = json!({"x": 0, "y": 0, "width": 0, "height": 600});
        assert_eq!(placement_from_json(&value), None);
    }

    #[test]
    fn the_closed_list_keeps_the_most_recent() {
        let mut window = session().windows.remove(0);
        window.closed = (0..150)
            .map(|index| ClosedTab {
                url: format!("https://{index}.test/"),
                title: String::new(),
            })
            .collect();
        let read = window_from_json(&window_to_json(&window)).unwrap();
        assert_eq!(read.closed.len(), CLOSED_KEPT);
        assert_eq!(read.closed.last().unwrap().url, "https://149.test/");
    }

    #[test]
    fn a_window_with_nothing_in_it_is_not_worth_restoring() {
        let mut window = session().windows.remove(0);
        assert!(window.has_tabs());
        window.active = None;
        window
            .spaces
            .iter_mut()
            .for_each(|space| space.today.clear());
        assert!(!window.has_tabs());
    }

    const SCREEN: Rect = Rect {
        x: 0.,
        y: 0.,
        width: 1440.,
        height: 900.,
    };

    fn at(x: f32, y: f32) -> Rect {
        Rect {
            x,
            y,
            width: 800.,
            height: 600.,
        }
    }

    #[test]
    fn a_window_on_a_display_that_is_there_stays_put() {
        assert!(reachable(&at(100., 100.), &SCREEN));
        // Mostly off the side, but still something to grab.
        assert!(reachable(&at(1200., 100.), &SCREEN));
    }

    #[test]
    fn a_window_past_the_edge_of_a_smaller_display_is_not_reachable() {
        assert!(!reachable(&at(2000., 100.), &SCREEN));
        assert!(!reachable(&at(100., -700.), &SCREEN));
        assert!(!reachable(&at(100., 880.), &SCREEN));
    }

    #[test]
    fn unix_time_moves_forward_from_the_present() {
        assert!(unix_now() > 1_700_000_000);
    }
}
