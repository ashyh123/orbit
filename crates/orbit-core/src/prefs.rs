//! Pure UI preference and space/pin/folder serialization logic shared across
//! crates (zero GPUI, zero image decoding).

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::theme::{theme_preset, SpaceTheme, ThemeColor, MAX_THEME_COLORS};

/// Points Chromium's `Local State` back to the `Default` profile so a space's
/// profile never silently becomes the main profile on restart. Returns whether
/// anything changed.
pub fn point_at_default(state: &mut Value) -> bool {
    let Some(profile) = state.get_mut("profile").and_then(|p| p.as_object_mut()) else {
        return false;
    };
    let mut changed = false;
    let last = profile.get("last_used").and_then(|last| last.as_str());
    if last.is_some_and(|last| last != "Default") {
        profile.insert("last_used".into(), "Default".into());
        changed = true;
    }
    let active = profile
        .get("last_active_profiles")
        .and_then(|a| a.as_array());
    if active.is_some_and(|active| !active.is_empty()) {
        profile.insert("last_active_profiles".into(), json!([]));
        changed = true;
    }
    changed
}

/// A pinned tab, as kept between launches.
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedPin<F = ()> {
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// What it was renamed to, if it was.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(skip)]
    pub favicon: Option<F>,
    /// The folder it is in, by the id in this file.
    #[serde(default)]
    pub folder: Option<u64>,
    /// The profile of a favorite, which has no space to take one from.
    #[serde(default)]
    pub profile: Option<String>,
}

/// A folder of pinned tabs, as kept between launches.
#[derive(Clone, Serialize, Deserialize)]
pub struct SavedFolder {
    pub id: u64,
    #[serde(default)]
    pub parent: Option<u64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
}

/// A space, as kept between launches: its look and its pinned tabs. Today's
/// tabs belong to a window, and are kept with its session.
#[derive(Clone)]
pub struct SavedSpace<F = ()> {
    /// The same in every window and across launches.
    pub id: u64,
    pub name: String,
    pub icon: String,
    pub theme: SpaceTheme,
    pub pins: Vec<SavedPin<F>>,
    /// Its favorites, the grid of icons above it.
    pub favorites: Vec<SavedPin<F>>,
    pub folders: Vec<SavedFolder>,
    /// Whether the pinned section is folded away.
    pub pins_collapsed: bool,
    /// Whether tabs in this space stay warm (exempt from idle sleep/freeze).
    pub keep_warm: bool,
    /// The profile its tabs sign in with. `None` is the main one.
    pub profile: Option<String>,
}

/// Canonical filename for a pinned site's cached favicon PNG.
pub fn favicon_filename(url: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    format!("{:016x}.png", hasher.finish())
}

/// A string in `value`, if it is there and not empty.
fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

pub fn read_pins_with<F>(
    pins: Option<&Value>,
    normalize_url: impl Fn(&str) -> String,
    mut load_icon: impl FnMut(&str) -> Option<F>,
) -> Vec<SavedPin<F>> {
    let Some(Value::Array(pins)) = pins else {
        return Vec::new();
    };
    pins.iter()
        .filter_map(|pin| {
            let saved = pin.get("url")?.as_str()?;
            let title = pin
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let favicon = load_icon(saved);
            let url = normalize_url(saved);
            Some(SavedPin {
                name: text(pin, "name"),
                url,
                title,
                favicon,
                folder: pin.get("folder").and_then(Value::as_u64),
                profile: text(pin, "profile"),
            })
        })
        .collect()
}

pub fn read_folders(folders: Option<&Value>) -> Vec<SavedFolder> {
    folders
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let mut f: SavedFolder = serde_json::from_value(v.clone()).ok()?;
            if f.name.is_empty() {
                f.name = "Folder".into();
            }
            Some(f)
        })
        .collect()
}

pub fn folders_json(folders: &[SavedFolder]) -> Vec<Value> {
    folders.iter().map(|f| json!(f)).collect()
}

pub fn pins_json<F>(pins: &[SavedPin<F>]) -> Vec<Value> {
    pins.iter().map(|pin| json!(pin)).collect()
}

/// A theme as `{"colors": [[hue, saturation], ...], "intensity", "grain"}`.
/// Themes used to be saved as an index into a list; an index picks the
/// preset that took that place.
pub fn read_theme(value: Option<&Value>) -> SpaceTheme {
    let Some(value) = value else {
        return theme_preset(0);
    };
    if let Some(index) = value.as_u64() {
        return theme_preset(index as usize);
    }
    let colors: Vec<_> = value
        .get("colors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|color| {
            Some(ThemeColor {
                hue: color.get(0)?.as_f64()? as f32,
                saturation: (color.get(1)?.as_f64()? as f32).clamp(0., 1.),
            })
        })
        .take(MAX_THEME_COLORS)
        .collect();
    if colors.is_empty() {
        return theme_preset(0);
    }
    SpaceTheme {
        colors,
        intensity: value
            .get("intensity")
            .and_then(Value::as_f64)
            .map_or(0.6, |intensity| intensity as f32),
        grain: value.get("grain").and_then(Value::as_bool).unwrap_or(true),
    }
}

pub fn theme_json(theme: &SpaceTheme) -> Value {
    let colors: Vec<_> = theme
        .colors
        .iter()
        .map(|color| json!([color.hue, color.saturation]))
        .collect();
    json!({
        "colors": colors,
        "intensity": theme.intensity,
        "grain": theme.grain,
    })
}

/// A new space's id. Ids from the clock cannot meet the small ones older
/// spaces were given, or any from an earlier run.
pub fn new_space_id() -> u64 {
    static LAST: Mutex<u64> = Mutex::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *last = now.max(*last + 1);
    *last
}

/// An id for each space, from what was stored for it. Spaces saved before
/// they had ids, or whose id is taken, get one from their place in the list,
/// so that reading the same file twice gives the same ids.
pub fn space_ids(stored: &[Option<u64>]) -> Vec<u64> {
    let mut taken = HashSet::new();
    let kept: Vec<_> = stored
        .iter()
        .map(|id| id.filter(|id| *id != 0 && taken.insert(*id)))
        .collect();
    kept.iter()
        .enumerate()
        .map(|(index, id)| {
            id.unwrap_or_else(|| {
                let free = (index as u64 + 1..).find(|id| !taken.contains(id));
                let id = free.unwrap_or_default();
                taken.insert(id);
                id
            })
        })
        .collect()
}

pub fn read_spaces_with<F>(
    spaces: &[Value],
    normalize_url: impl Fn(&str) -> String + Copy,
    mut load_icon: impl FnMut(&str) -> Option<F>,
) -> Vec<SavedSpace<F>> {
    let stored: Vec<_> = spaces
        .iter()
        .map(|space| space.get("id").and_then(Value::as_u64))
        .collect();
    spaces
        .iter()
        .zip(space_ids(&stored))
        .map(|(space, id)| SavedSpace {
            id,
            name: space
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Space")
                .to_string(),
            icon: space
                .get("icon")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            theme: read_theme(space.get("theme")),
            pins: read_pins_with(space.get("pinned_tabs"), normalize_url, &mut load_icon),
            favorites: read_pins_with(space.get("favorites"), normalize_url, &mut load_icon),
            folders: read_folders(space.get("folders")),
            pins_collapsed: space
                .get("pins_collapsed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            keep_warm: space
                .get("keep_warm")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            profile: text(space, "profile"),
        })
        .collect()
}

/// Favorites were once one list for every space. Each goes to the first space
/// in its profile, or else the one showing, and keeps that profile.
pub fn adopt_shared_favorites<F>(
    spaces: &mut [SavedSpace<F>],
    favorites: Vec<SavedPin<F>>,
    current: usize,
) {
    if spaces.is_empty() {
        return;
    }
    for pin in favorites {
        let profile = pin.profile.as_deref().unwrap_or_default();
        let home = spaces
            .iter()
            .position(|space| space.profile.as_deref().unwrap_or_default() == profile)
            .unwrap_or(current.min(spaces.len() - 1));
        let space = &mut spaces[home];
        if !space.favorites.iter().any(|other| other.url == pin.url) {
            space.favorites.push(pin);
        }
    }
}

pub fn parse_spaces_only<F>(
    prefs: &Map<String, Value>,
    normalize_url: impl Fn(&str) -> String + Copy,
    mut load_icon: impl FnMut(&str) -> Option<F>,
) -> (Vec<SavedSpace<F>>, usize) {
    let Some(Value::Array(spaces)) = prefs.get("spaces") else {
        let pins = read_pins_with(prefs.get("pinned_tabs"), normalize_url, &mut load_icon);
        return (
            vec![SavedSpace {
                id: 1,
                name: "Personal".into(),
                icon: String::new(),
                theme: theme_preset(0),
                pins,
                favorites: Vec::new(),
                folders: Vec::new(),
                pins_collapsed: false,
                keep_warm: false,
                profile: None,
            }],
            0,
        );
    };
    let spaces = read_spaces_with(spaces, normalize_url, load_icon);
    let current = prefs
        .get("current_space")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    (spaces, current)
}

pub fn parse_spaces<F>(
    prefs: &Map<String, Value>,
    normalize_url: impl Fn(&str) -> String + Copy,
    mut load_icon: impl FnMut(&str) -> Option<F>,
) -> (Vec<SavedSpace<F>>, usize) {
    let (mut spaces, current) = parse_spaces_only(prefs, normalize_url, &mut load_icon);
    let shared = read_pins_with(prefs.get("favorites"), normalize_url, &mut load_icon);
    adopt_shared_favorites(&mut spaces, shared, current);
    (spaces, current)
}

/// Puts the spaces in the file's contents. Each space is merged into what the
/// file had for it, found by id as [`read_spaces_with`] gives them, so what a
/// newer build keeps in a space survives this one saving it.
pub fn put_spaces<F>(prefs: &mut Map<String, Value>, spaces: &[SavedSpace<F>], current: usize) {
    let stored: &[Value] = match prefs.get("spaces") {
        Some(Value::Array(stored)) => stored,
        _ => &[],
    };
    let ids: Vec<_> = stored
        .iter()
        .map(|space| space.get("id").and_then(Value::as_u64))
        .collect();
    let mut before: HashMap<u64, Map<String, Value>> = space_ids(&ids)
        .into_iter()
        .zip(stored)
        .filter_map(|(id, space)| Some((id, space.as_object()?.clone())))
        .collect();
    let list = spaces
        .iter()
        .map(|space| {
            let mut object = before.remove(&space.id).unwrap_or_default();
            let known = json!({
                "id": space.id,
                "name": space.name,
                "icon": space.icon,
                "theme": theme_json(&space.theme),
                "pinned_tabs": pins_json(&space.pins),
                "favorites": pins_json(&space.favorites),
                "folders": folders_json(&space.folders),
                "pins_collapsed": space.pins_collapsed,
                "keep_warm": space.keep_warm,
                "profile": space.profile,
            });
            if let Value::Object(known) = known {
                object.extend(known);
            }
            Value::Object(object)
        })
        .collect();
    prefs.insert("spaces".into(), Value::Array(list));
    // The favorites live in their spaces now.
    prefs.remove("favorites");
    prefs.insert("current_space".into(), Value::from(current as u64));
    // The pins live in their spaces now.
    prefs.remove("pinned_tabs");
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;
    use crate::store::{load_object, sibling, version_of, write_versioned};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("orbit-core-prefs-{}-{name}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("state.json")
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn identity(url: &str) -> String {
        url.to_string()
    }

    fn no_icon(_url: &str) -> Option<()> {
        None
    }

    fn parse(text: &str) -> (Vec<SavedSpace>, usize) {
        parse_spaces(&serde_json::from_str(text).unwrap(), identity, no_icon)
    }

    #[test]
    fn stored_ids_are_kept_and_spaces_without_one_get_a_stable_one() {
        assert_eq!(space_ids(&[None, None]), [1, 2]);
        assert_eq!(space_ids(&[Some(500), None]), [500, 2]);
        assert_eq!(space_ids(&[None, Some(1)]), [2, 1]);
    }

    #[test]
    fn a_repeated_or_empty_id_gets_replaced() {
        assert_eq!(space_ids(&[Some(7), Some(7)]), [7, 2]);
        assert_eq!(space_ids(&[Some(0)]), [1]);
    }

    #[test]
    fn new_space_ids_do_not_repeat() {
        let first = new_space_id();
        let second = new_space_id();
        assert!(second > first);
        assert!(first > 1 << 32, "well clear of ids from a list position");
    }

    #[test]
    fn a_file_with_flat_pins_keeps_loading() {
        let (spaces, current) = parse(
            r#"{"spaces":[{"name":"Work","icon":"","pinned_tabs":[
                {"url":"https://a.example/","title":"A"},
                {"url":"https://b.example/","title":"B"}]}],"current_space":0}"#,
        );
        assert_eq!(current, 0);
        let urls: Vec<_> = spaces[0].pins.iter().map(|pin| pin.url.as_str()).collect();
        assert_eq!(urls, ["https://a.example/", "https://b.example/"]);
        assert!(spaces[0].pins.iter().all(|pin| pin.folder.is_none()));
        assert!(spaces[0].folders.is_empty());
        assert_eq!(spaces[0].profile, None);
    }

    #[test]
    fn each_space_keeps_its_own_favorites() {
        let (spaces, _) = parse(
            r#"{"spaces":[
                {"name":"Personal","favorites":[{"url":"https://home.example/"}]},
                {"name":"Work","profile":"work","favorites":[{"url":"https://work.example/"}]}
            ],"current_space":0}"#,
        );
        assert_eq!(spaces[0].favorites[0].url, "https://home.example/");
        assert_eq!(spaces[1].favorites[0].url, "https://work.example/");
        assert_eq!(spaces[0].favorites.len() + spaces[1].favorites.len(), 2);
    }

    #[test]
    fn favorites_once_shared_go_to_a_space_in_their_profile() {
        let (spaces, _) = parse(
            r#"{"spaces":[
                {"name":"Personal"},
                {"name":"Work","profile":"work"},
                {"name":"Other","profile":"other"}
            ],"current_space":2,"favorites":[
                {"url":"https://work.example/","profile":"work"},
                {"url":"https://home.example/"},
                {"url":"https://gone.example/","profile":"gone"}
            ]}"#,
        );
        let urls = |index: usize| -> Vec<&str> {
            spaces[index]
                .favorites
                .iter()
                .map(|pin| pin.url.as_str())
                .collect()
        };
        assert_eq!(urls(0), ["https://home.example/"]);
        assert_eq!(urls(1), ["https://work.example/"]);
        assert_eq!(urls(2), ["https://gone.example/"]);
    }

    #[test]
    fn a_file_from_before_spaces_keeps_loading() {
        let (spaces, _) = parse(r#"{"pinned_tabs":[{"url":"https://a.example/"}]}"#);
        assert_eq!(spaces.len(), 1);
        assert_eq!(spaces[0].pins[0].url, "https://a.example/");
        assert!(spaces[0].folders.is_empty());
    }

    #[test]
    fn folders_and_profiles_come_back_as_saved() {
        let folders = folders_json(&[SavedFolder {
            id: 7,
            parent: None,
            name: "Reading".into(),
            collapsed: true,
        }]);
        let pins = pins_json(&[SavedPin::<()> {
            url: "https://a.example/".into(),
            title: "A".into(),
            name: Some("Mail".into()),
            favicon: None,
            folder: Some(7),
            profile: None,
        }]);
        let file = json!({ "spaces": [{
            "name": "Work",
            "folders": folders,
            "pinned_tabs": pins,
            "profile": "Work",
        }]});
        let (spaces, _) = parse(&file.to_string());
        let space = &spaces[0];
        assert_eq!(space.pins[0].folder, Some(7));
        assert_eq!(space.pins[0].name.as_deref(), Some("Mail"));
        assert_eq!(space.profile.as_deref(), Some("Work"));
        let folder = &space.folders[0];
        assert_eq!((folder.id, folder.collapsed), (7, true));
        assert_eq!(folder.name, "Reading");
    }

    #[test]
    fn a_favorite_keeps_its_profile() {
        let pins = pins_json(&[SavedPin::<()> {
            url: "https://a.example/".into(),
            title: String::new(),
            name: None,
            favicon: None,
            folder: None,
            profile: Some("Work".into()),
        }]);
        let read = read_pins_with(Some(&Value::Array(pins)), identity, no_icon);
        assert_eq!(read[0].profile.as_deref(), Some("Work"));
    }

    #[test]
    fn a_file_without_a_version_is_version_1() {
        assert_eq!(version_of(&object(json!({ "spaces": [] }))), 1);
        assert_eq!(version_of(&object(json!({ "version": 3 }))), 3);
    }

    #[test]
    fn saving_spaces_keeps_what_this_build_does_not_know() {
        let mut prefs = object(json!({
            "version": 1,
            "sidebar_width": 240,
            "from_the_future": { "a": 1 },
            "spaces": [
                { "id": 5, "name": "Work", "glyph": "star", "pinned_tabs": [] },
                { "name": "Old", "layout": "grid" },
            ],
        }));
        let (mut spaces, current) = parse_spaces(&prefs, identity, no_icon);
        spaces[0].name = "Job".into();
        put_spaces(&mut prefs, &spaces, current);
        assert_eq!(prefs["from_the_future"], json!({ "a": 1 }));
        assert_eq!(prefs["sidebar_width"], json!(240));
        prefs.insert(
            "extension_panel_width".into(),
            Value::from(420.4_f32.round() as f64),
        );
        assert_eq!(prefs["extension_panel_width"], json!(420.0));
        let saved = prefs["spaces"].as_array().unwrap();
        assert_eq!(saved[0]["name"], "Job");
        assert_eq!(saved[0]["glyph"], "star");
        assert_eq!(saved[1]["layout"], "grid");
        assert_eq!(saved[1]["id"], json!(spaces[1].id));
        let (again, _) = parse_spaces(&prefs, identity, no_icon);
        assert_eq!(again[0].name, "Job");
        assert_eq!(again[1].name, "Old");
    }

    #[test]
    fn a_space_taken_away_takes_its_unknown_fields_with_it() {
        let mut prefs = object(json!({
            "spaces": [{ "id": 1, "name": "A", "x": 1 }, { "id": 2, "name": "B", "y": 2 }],
        }));
        let (spaces, _) = parse_spaces(&prefs, identity, no_icon);
        put_spaces(&mut prefs, &spaces[1..], 0);
        let saved = prefs["spaces"].as_array().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0]["y"], 2);
        assert!(saved[0].get("x").is_none());
    }

    #[test]
    fn a_versioned_save_stamps_the_version_and_keeps_unknown_keys() {
        let folder = Folder::new("versioned");
        let path = folder.file();
        fs::write(&path, r#"{"unknown":[1,2],"sidebar_width":200}"#).unwrap();
        let mut prefs = load_object(&path).into_map();
        prefs.insert("sidebar_width".into(), json!(300));
        write_versioned(&path, prefs, 1).unwrap();
        let saved = load_object(&path).into_map();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["unknown"], json!([1, 2]));
        assert_eq!(saved["sidebar_width"], 300);
        assert!(!folder.names().iter().any(|name| name.ends_with(".v1")));
    }

    #[test]
    fn a_file_from_a_newer_version_is_copied_aside_before_it_is_saved_over() {
        let folder = Folder::new("newer");
        let path = folder.file();
        let newer = r#"{"version":7,"renamed_field":"precious"}"#;
        fs::write(&path, newer).unwrap();
        let mut prefs = load_object(&path).into_map();
        prefs.insert("sidebar_width".into(), json!(300));
        write_versioned(&path, prefs, 1).unwrap();
        let aside = sibling(&path, ".v7");
        assert_eq!(fs::read_to_string(&aside).unwrap(), newer);
        let saved = load_object(&path).into_map();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["renamed_field"], "precious");
        write_versioned(&path, saved, 1).unwrap();
        assert_eq!(fs::read_to_string(&aside).unwrap(), newer);
    }

    #[test]
    fn a_space_s_look_is_read_without_its_icons() {
        let prefs = object(json!({
            "spaces": [{ "id": 4, "name": "Work", "theme": 2, "pinned_tabs": [{"url": "https://a.example/"}] }],
            "current_space": 0,
        }));
        let (spaces, current) = parse_spaces_only(&prefs, identity, no_icon);
        assert_eq!((spaces[0].id, current), (4, 0));
        assert!(spaces[0].theme == theme_preset(2));
        assert!(spaces[0].pins[0].favicon.is_none());
    }

    #[test]
    fn chromium_s_last_profile_goes_back_to_default() {
        let mut state = json!({
            "profile": { "last_used": "profile-shace", "last_active_profiles": ["profile-shace"], "info_cache": {} }
        });
        assert!(point_at_default(&mut state));
        assert_eq!(state["profile"]["last_used"], "Default");
        assert_eq!(state["profile"]["last_active_profiles"], json!([]));
        assert_eq!(state["profile"]["info_cache"], json!({}));
        assert!(!point_at_default(&mut state));
        assert!(!point_at_default(&mut json!({})));
    }

    #[test]
    fn saved_space_keep_warm_round_trips_and_defaults_false() {
        let mut prefs = object(json!({
            "spaces": [
                { "id": 1, "name": "DefaultWarmMissing" },
                { "id": 2, "name": "ExplicitWarm", "keep_warm": true },
            ],
        }));
        let (mut spaces, current) = parse_spaces(&prefs, identity, no_icon);
        assert!(!spaces[0].keep_warm);
        assert!(spaces[1].keep_warm);

        spaces[0].keep_warm = true;
        spaces[1].keep_warm = false;
        put_spaces(&mut prefs, &spaces, current);

        let saved = prefs["spaces"].as_array().unwrap();
        assert_eq!(saved[0]["keep_warm"], json!(true));
        assert_eq!(saved[1]["keep_warm"], json!(false));

        let (again, _) = parse_spaces(&prefs, identity, no_icon);
        assert!(again[0].keep_warm);
        assert!(!again[1].keep_warm);
    }
}
