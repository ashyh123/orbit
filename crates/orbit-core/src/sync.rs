//! Taking Spaces, pins and settings to another Mac, as a file.
//!
//! An imported file is treated like anything else from outside: pins only go
//! to the web, and settings go through the same reading as Orbit's own file.

use serde_json::{json, Value};

use crate::{
    prefs::{read_pins_with, read_spaces_with, SavedPin, SavedSpace},
    settings::Settings,
};

/// What marks a file as Orbit's, and which form it is in.
const FORMAT_KEY: &str = "orbit_export";
/// The same, in a file exported while the browser was Bark.
const OLD_FORMAT_KEY: &str = "bark_export";
const FORMAT: u64 = 1;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_SPACES: usize = 64;
const MAX_PINS: usize = 1000;
const MAX_NAME: usize = 64;
const MAX_TITLE: usize = 300;
const MAX_URL: usize = 2048;

/// The file's contents.
pub fn export(portable: Value, settings: &Settings) -> Value {
    json!({
        FORMAT_KEY: FORMAT,
        "spaces": portable["spaces"],
        "favorites": portable["favorites"],
        "settings": settings.to_json(),
    })
}

/// What a file brought.
pub struct Imported<F = ()> {
    pub spaces: Vec<SavedSpace<F>>,
    /// Favorites from a file made when every space shared them.
    pub favorites: Vec<SavedPin<F>>,
    /// The settings in the file, on top of the ones here.
    pub settings: Settings,
}

fn clipped(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Rejects internal (`\0`-prefixed) or control-character profile names from an
/// import, trims surrounding whitespace, and clamps length to `MAX_NAME`.
fn sanitize_profile(profile: Option<String>) -> Option<String> {
    let raw = profile?;
    if raw.starts_with('\0') || raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bounded = clipped(trimmed, MAX_NAME);
    Some(bounded.trim_end().to_string())
}

/// Only pins that go to the web, and only so many of them.
fn usable<F>(pins: Vec<SavedPin<F>>) -> Vec<SavedPin<F>> {
    pins.into_iter()
        .filter(|pin| {
            pin.url.len() <= MAX_URL
                && (pin.url.starts_with("https://") || pin.url.starts_with("http://"))
        })
        .take(MAX_PINS)
        .map(|pin| SavedPin {
            title: clipped(&pin.title, MAX_TITLE),
            name: pin.name.map(|name| clipped(&name, MAX_TITLE)),
            profile: sanitize_profile(pin.profile),
            ..pin
        })
        .collect()
}

/// Whether a file is small enough to read at all.
pub fn is_reasonable_size(bytes: u64) -> bool {
    bytes <= MAX_FILE
}

const NOT_AN_EXPORT: &str = concat!(
    "That file was not exported from ",
    crate::brand::short_name!()
);

/// Reads a file. Things specific to this Mac stay as `here` has them.
pub fn parse(text: &str, here: &Settings) -> Result<Imported<()>, String> {
    parse_with(text, here, |u| u.to_string(), |_| None)
}

pub fn parse_with<F>(
    text: &str,
    here: &Settings,
    normalize_url: impl Fn(&str) -> String + Copy,
    mut load_icon: impl FnMut(&str) -> Option<F>,
) -> Result<Imported<F>, String> {
    let file: Value = serde_json::from_str(text).map_err(|_| NOT_AN_EXPORT)?;
    if file[FORMAT_KEY] != FORMAT && file[OLD_FORMAT_KEY] != FORMAT {
        return Err(NOT_AN_EXPORT.into());
    }
    let spaces = file["spaces"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let spaces = spaces
        .get(..MAX_SPACES.min(spaces.len()))
        .unwrap_or_default();
    let spaces = read_spaces_with(spaces, normalize_url, &mut load_icon)
        .into_iter()
        .map(|space| SavedSpace {
            name: clipped(&space.name, MAX_NAME),
            icon: clipped(&space.icon, MAX_NAME),
            pins: usable(space.pins),
            favorites: usable(space.favorites),
            profile: sanitize_profile(space.profile),
            ..space
        })
        .collect();
    let mut settings = Settings::from_json(&file["settings"]);
    settings.downloads_dir.clone_from(&here.downloads_dir);
    settings.onboarded = here.onboarded;
    // Whether to send usage counts was asked on this Mac, of whoever uses it.
    settings.usage_counts = here.usage_counts;
    // A route names a space by an id only this Mac knows it by.
    settings.link_routes.clone_from(&here.link_routes);
    // Something experimental, such as letting agents in, is turned on here
    // by the person, never by a file.
    settings.keep_experimental(here);
    Ok(Imported {
        spaces,
        favorites: usable(read_pins_with(
            Some(&file["favorites"]),
            normalize_url,
            &mut load_icon,
        )),
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_out_comes_back() {
        let settings = Settings {
            suggestions: false,
            ..Settings::default()
        };
        let portable = json!({
            "spaces": [{
                "name": "Work",
                "icon": "briefcase",
                "pinned_tabs": [{ "url": "https://example.com/", "title": "Example" }],
            }],
            "favorites": [{ "url": "https://example.org/", "title": "Org" }],
        });
        let file = export(portable, &settings).to_string();
        let imported = parse(&file, &Settings::default()).unwrap();
        assert_eq!(imported.spaces.len(), 1);
        assert_eq!(imported.spaces[0].name, "Work");
        assert_eq!(imported.spaces[0].pins[0].title, "Example");
        assert_eq!(imported.favorites[0].url, "https://example.org/");
        assert!(!imported.settings.suggestions);
    }

    #[test]
    fn a_file_that_is_not_orbits_is_turned_away() {
        let here = Settings::default();
        assert!(parse("not json", &here).is_err());
        assert!(parse("{}", &here).is_err());
        assert!(parse(r#"{"orbit_export":2}"#, &here).is_err());
    }

    #[test]
    fn a_file_exported_under_the_old_name_is_still_read() {
        let here = Settings::default();
        assert!(parse(r#"{"bark_export":1,"spaces":[]}"#, &here).is_ok());
        assert!(parse(r#"{"bark_export":2,"spaces":[]}"#, &here).is_err());
    }

    #[test]
    fn pins_that_do_not_go_to_the_web_stay_out() {
        let file = json!({
            "orbit_export": 1,
            "spaces": [{ "name": "S", "pinned_tabs": [
                { "url": "javascript:alert(1)" },
                { "url": "file:///etc/passwd" },
                { "url": "https://ok.example/" },
            ]}],
            "favorites": [{ "url": "chrome://settings" }],
        })
        .to_string();
        let imported = parse(&file, &Settings::default()).unwrap();
        assert_eq!(imported.spaces[0].pins.len(), 1);
        assert!(imported.favorites.is_empty());
    }

    #[test]
    fn this_macs_own_settings_are_not_replaced() {
        let here = Settings {
            downloads_dir: Some("/Users/me/Here".into()),
            onboarded: true,
            ..Settings::default()
        };
        let file = json!({
            "orbit_export": 1,
            "settings": { "downloads_dir": "/Users/them/There", "onboarded": false },
        })
        .to_string();
        let imported = parse(&file, &here).unwrap();
        assert_eq!(imported.settings.downloads_dir, here.downloads_dir);
        assert!(imported.settings.onboarded);
    }

    #[test]
    fn a_file_never_turns_agents_on() {
        let here_off = Settings {
            agents: false,
            ..Settings::default()
        };
        let file = json!({
            "orbit_export": 1,
            "settings": { "agents": true, "suggestions": false },
        })
        .to_string();
        let imported = parse(&file, &here_off).unwrap();
        assert!(!imported.settings.agents);
        // The rest of the file's settings still come.
        assert!(!imported.settings.suggestions);
        // Nor off, where they are on here.
        let here_on = Settings {
            agents: true,
            ..Settings::default()
        };
        let file = json!({ "orbit_export": 1, "settings": { "agents": false } }).to_string();
        assert!(parse(&file, &here_on).unwrap().settings.agents);
    }

    #[test]
    fn names_and_counts_are_kept_within_reason() {
        let spaces: Vec<_> = (0..MAX_SPACES + 5)
            .map(|_| json!({ "name": "x".repeat(MAX_NAME * 2) }))
            .collect();
        let file = json!({ "orbit_export": 1, "spaces": spaces }).to_string();
        let imported = parse(&file, &Settings::default()).unwrap();
        assert_eq!(imported.spaces.len(), MAX_SPACES);
        assert_eq!(imported.spaces[0].name.len(), MAX_NAME);
    }

    #[test]
    fn internal_and_control_char_profiles_are_rejected() {
        let long_profile = "p".repeat(MAX_NAME * 2);
        let file = json!({
            "orbit_export": 1,
            "spaces": [
                {
                    "name": "Agents Spoof",
                    "profile": "\u{0000}agents",
                    "pinned_tabs": [
                        { "url": "https://a.example/", "profile": "\u{0000}agents" },
                        { "url": "https://b.example/", "profile": "\u{0000}agent-clone-1-2-3" },
                        { "url": "https://c.example/", "profile": "Work\nInjected" },
                        { "url": "https://d.example/", "profile": "  Client Work  " },
                    ],
                    "favorites": [
                        { "url": "https://e.example/", "profile": "\u{0000}agents" },
                        { "url": "https://f.example/", "profile": "Bad\u{007f}Del" },
                        { "url": "https://g.example/", "profile": "   " },
                        { "url": "https://h.example/", "profile": long_profile },
                    ],
                },
                {
                    "name": "Clone Spoof",
                    "profile": "\u{0000}agent-clone-42-1-1",
                },
                {
                    "name": "Control Space",
                    "profile": "Work\tTab",
                },
                {
                    "name": "Normal Space",
                    "profile": "  Personal  ",
                },
                {
                    "name": "Long Profile Space",
                    "profile": "q".repeat(MAX_NAME * 2),
                },
            ],
            "favorites": [
                { "url": "https://top1.example/", "profile": "\u{0000}agents" },
                { "url": "https://top2.example/", "profile": "Evil\r\nName" },
                { "url": "https://top3.example/", "profile": "  Shared  " },
            ],
        })
        .to_string();

        let imported = parse(&file, &Settings::default()).unwrap();
        assert_eq!(imported.spaces[0].profile, None);
        assert_eq!(imported.spaces[0].pins[0].profile, None);
        assert_eq!(imported.spaces[0].pins[1].profile, None);
        assert_eq!(imported.spaces[0].pins[2].profile, None);
        assert_eq!(
            imported.spaces[0].pins[3].profile.as_deref(),
            Some("Client Work")
        );
        assert_eq!(imported.spaces[0].favorites[0].profile, None);
        assert_eq!(imported.spaces[0].favorites[1].profile, None);
        assert_eq!(imported.spaces[0].favorites[2].profile, None);
        assert_eq!(
            imported.spaces[0].favorites[3].profile,
            Some("p".repeat(MAX_NAME))
        );
        assert_eq!(imported.spaces[1].profile, None);
        assert_eq!(imported.spaces[2].profile, None);
        assert_eq!(imported.spaces[3].profile.as_deref(), Some("Personal"));
        assert_eq!(imported.spaces[4].profile, Some("q".repeat(MAX_NAME)));
        assert_eq!(imported.favorites[0].profile, None);
        assert_eq!(imported.favorites[1].profile, None);
        assert_eq!(imported.favorites[2].profile.as_deref(), Some("Shared"));
    }
}
