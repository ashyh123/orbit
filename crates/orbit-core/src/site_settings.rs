//! What each site has been allowed and blocked, kept next to the profile.
//!
//! The file maps an origin to what was decided for it, one kind at a time:
//! `{"https://meet.google.com/": {"camera": true, "location": false}}`. A kind
//! is `camera`, `microphone`, `location`, `notifications`, `clipboard`, or the
//! words of a rarer permission ("use MIDI devices"). Sharing the screen is
//! never kept: what is on it changes, so it is asked for each time.

use serde_json::{Map, Value};

/// What to do about a request, going by what was decided before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Block,
    Ask,
}

/// One thing decided for a site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePermission {
    pub kind: String,
    pub allowed: bool,
}

impl SitePermission {
    /// What to call this in a list of a site's permissions.
    pub fn label(&self) -> String {
        match self.kind.as_str() {
            "camera" => crate::i18n::t("摄像头", "Camera").into(),
            "microphone" => crate::i18n::t("麦克风", "Microphone").into(),
            "location" => crate::i18n::t("位置", "Location").into(),
            "notifications" => crate::i18n::t("通知", "Notifications").into(),
            "clipboard" => crate::i18n::t("剪贴板", "Clipboard").into(),
            words => {
                let mut letters = words.chars();
                letters.next().map_or_else(String::new, |first| {
                    first.to_uppercase().chain(letters).collect()
                })
            }
        }
    }
}

/// A site with something decided for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub origin: String,
    pub permissions: Vec<SitePermission>,
}

/// The origin decisions about `url` are kept under: lowercase scheme and host,
/// the port if it has one, and a slash, as Chromium reports an origin. `None`
/// for addresses that are not a site of their own: a `file:` page has no origin
/// to tell it from any other.
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "chrome-extension") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // Whatever comes before an @ is a name to sign in with, and proves nothing:
    // https://bank.com@evil.com/ is evil.com.
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    (!host.is_empty()).then(|| format!("{scheme}://{host}/"))
}

/// What to do about `wants`, going by what `site` has decided. One blocked
/// kind blocks the lot, because a request can only be answered as a whole.
pub fn verdict_for(site: Option<&Map<String, Value>>, kinds: &[&str], screen: bool) -> Verdict {
    if screen || kinds.is_empty() {
        return Verdict::Ask;
    }
    let decided = |kind: &str| site?.get(kind)?.as_bool();
    if kinds.iter().any(|kind| decided(kind) == Some(false)) {
        Verdict::Block
    } else if kinds.iter().all(|kind| decided(kind) == Some(true)) {
        Verdict::Allow
    } else {
        Verdict::Ask
    }
}

/// Puts `allowed` down for everything in `wants`. Says whether anything changed.
pub fn record(
    sites: &mut Map<String, Value>,
    origin: &str,
    kinds: &[&str],
    screen: bool,
    allowed: bool,
) -> bool {
    let Some(origin) = origin_of(origin).filter(|_| !screen && !kinds.is_empty()) else {
        return false;
    };
    let site = sites
        .entry(origin)
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(site) = site else {
        return false;
    };
    for kind in kinds {
        site.insert((*kind).into(), Value::Bool(allowed));
    }
    true
}

/// Takes away what was decided about `kind`, and the site with it if that was
/// the last thing. Says whether anything changed.
pub fn remove(sites: &mut Map<String, Value>, origin: &str, kind: &str) -> bool {
    let Some(Value::Object(site)) = sites.get_mut(origin) else {
        return false;
    };
    let removed = site.remove(kind).is_some();
    if site.is_empty() {
        sites.remove(origin);
    }
    removed
}

/// A permission no longer asked for, left out of what is shown.
const RETIRED: &str = "float videos";

pub fn permissions_of(site: &Value) -> Vec<SitePermission> {
    let mut permissions: Vec<_> = site
        .as_object()
        .into_iter()
        .flatten()
        // Kept by 0.1.3 and before, when a site had to float a video once
        // before its videos floated by themselves. Nothing asks it now.
        .filter(|(kind, _)| kind.as_str() != RETIRED)
        .filter_map(|(kind, allowed)| {
            Some(SitePermission {
                kind: kind.clone(),
                allowed: allowed.as_bool()?,
            })
        })
        .collect();
    permissions.sort_by(|a, b| a.kind.cmp(&b.kind));
    permissions
}

/// What a private window makes of a verdict. It keeps to itself both ways: a
/// block still holds, but a grant from a normal window is asked again.
pub fn in_private(verdict: Verdict) -> Verdict {
    match verdict {
        Verdict::Allow => Verdict::Ask,
        verdict => verdict,
    }
}

/// Every site with something decided for it, by origin.
pub fn list_sites(sites: &Map<String, Value>) -> Vec<Site> {
    sites
        .iter()
        .map(|(origin, site)| Site {
            origin: origin.clone(),
            permissions: permissions_of(site),
        })
        .filter(|site| !site.permissions.is_empty())
        .collect()
}

/// What has been decided for the site at `url`.
pub fn permissions_in(sites: &Map<String, Value>, url: &str) -> Vec<SitePermission> {
    let Some(origin) = origin_of(url) else {
        return Vec::new();
    };
    list_sites(sites)
        .into_iter()
        .find(|site| site.origin == origin)
        .map_or_else(Vec::new, |site| site.permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_window_keeps_blocks_but_asks_again_for_grants() {
        assert_eq!(in_private(Verdict::Allow), Verdict::Ask);
        assert_eq!(in_private(Verdict::Block), Verdict::Block);
        assert_eq!(in_private(Verdict::Ask), Verdict::Ask);
    }
    use serde_json::json;

    fn site(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_remembered_site_gets_what_it_was_allowed_and_no_more() {
        let allowed = site(json!({ "camera": true, "microphone": true }));
        assert_eq!(
            verdict_for(Some(&allowed), &["camera", "microphone"], false),
            Verdict::Allow
        );
        assert_eq!(
            verdict_for(Some(&allowed), &["microphone"], false),
            Verdict::Allow
        );
        let microphone_only = site(json!({ "microphone": true }));
        assert_eq!(
            verdict_for(Some(&microphone_only), &["camera", "microphone"], false),
            Verdict::Ask
        );
    }

    #[test]
    fn a_site_that_was_told_no_is_not_asked_about_again() {
        let blocked = site(json!({ "location": false, "microphone": true }));
        assert_eq!(
            verdict_for(Some(&blocked), &["location"], false),
            Verdict::Block
        );
    }

    #[test]
    fn one_blocked_kind_blocks_the_whole_request() {
        let mixed = site(json!({ "camera": false, "microphone": true }));
        assert_eq!(
            verdict_for(Some(&mixed), &["camera", "microphone"], false),
            Verdict::Block
        );
    }

    #[test]
    fn the_screen_is_always_asked_for() {
        let allowed = site(json!({ "camera": true, "microphone": true }));
        assert_eq!(verdict_for(Some(&allowed), &[], true), Verdict::Ask);
        let mut sites = Map::new();
        assert!(!record(&mut sites, "https://a.com/", &[], true, true));
        assert!(sites.is_empty());
    }

    #[test]
    fn a_rarer_permission_is_kept_by_its_words() {
        let midi = &["use MIDI devices"];
        let mut sites = Map::new();
        assert!(record(&mut sites, "https://a.com/", midi, false, true));
        let saved = sites["https://a.com/"].as_object();
        assert_eq!(verdict_for(saved, midi, false), Verdict::Allow);
        let permissions = permissions_of(&sites["https://a.com/"]);
        assert_eq!(permissions[0].label(), "Use MIDI devices");
    }

    #[test]
    fn known_permission_labels_localize_with_language() {
        let camera = SitePermission {
            kind: "camera".into(),
            allowed: true,
        };
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            assert_eq!(camera.label(), "摄像头");
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(camera.label(), "Camera");
        });
    }

    #[test]
    fn what_was_saved_comes_back_sorted() {
        let saved = json!({ "location": false, "camera": true, "nonsense": "yes" });
        assert_eq!(
            permissions_of(&saved),
            vec![
                SitePermission {
                    kind: "camera".into(),
                    allowed: true
                },
                SitePermission {
                    kind: "location".into(),
                    allowed: false
                },
            ]
        );
    }

    #[test]
    fn revoking_the_last_permission_forgets_the_site() {
        let mut sites = site(json!({ "https://a.com/": { "camera": true, "location": false } }));
        assert!(remove(&mut sites, "https://a.com/", "camera"));
        assert!(sites.contains_key("https://a.com/"));
        assert!(!remove(&mut sites, "https://a.com/", "camera"));
        assert!(remove(&mut sites, "https://a.com/", "location"));
        assert!(sites.is_empty());
    }

    #[test]
    fn an_origin_is_written_the_way_chromium_writes_it() {
        assert_eq!(
            origin_of("https://Meet.Google.com/abc?x=1").as_deref(),
            Some("https://meet.google.com/")
        );
        assert_eq!(
            origin_of("http://localhost:3000").as_deref(),
            Some("http://localhost:3000/")
        );
    }

    #[test]
    fn a_name_before_the_at_sign_does_not_make_it_that_site() {
        assert_eq!(
            origin_of("https://bank.com@evil.com/login").as_deref(),
            Some("https://evil.com/")
        );
    }

    #[test]
    fn pages_without_a_site_of_their_own_are_never_remembered() {
        assert_eq!(origin_of("file:///Users/me/a.html"), None);
        assert_eq!(origin_of("about:blank"), None);
        assert_eq!(origin_of("data:text/html,hi"), None);
        assert_eq!(origin_of(""), None);
        let mut sites = Map::new();
        assert!(!record(&mut sites, "file:///", &["camera"], false, true));
    }
}
