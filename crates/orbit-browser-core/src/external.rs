//! Pure rules for handing external URL schemes (`mailto:`, `tel:`, `zoommtg:`,
//! etc.) to other applications.

use serde_json::{Map, Value};

/// Schemes that are local files, code, or ways of reaching into the system
/// rather than an app the user would recognize. Browser schemes do not get
/// here from a page, but an address can come from elsewhere than a click.
pub const NEVER_HANDED_OVER: &[&str] = &[
    "about",
    "afp",
    "applescript",
    "blob",
    "chrome",
    "chrome-extension",
    "data",
    "disk",
    "disks",
    "file",
    "filesystem",
    "ftp",
    "help",
    "hcp",
    "http",
    "https",
    "javascript",
    "jar",
    "livescript",
    "mhtml",
    "mocha",
    "ms-help",
    "nfs",
    "nntp",
    "shell",
    "smb",
    "vbscript",
    "view-source",
    "vnc",
    "ws",
    "wss",
    "x-apple-diskimage",
    "x-man-page",
];

/// Longer than this is no link anyone meant. Chrome stops at the same place.
pub const MAX_URL_LENGTH: usize = 2048;

/// What to do with an address a page asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Open,
    Ask,
    Ignore,
}

/// The scheme of `url`, if `url` may ever be handed to another app.
pub fn app_scheme(url: &str) -> Option<String> {
    if url.len() > MAX_URL_LENGTH {
        return None;
    }
    let (scheme, _) = url.split_once(':')?;
    // Whatever parsers do with stray characters, `java\nscript:` is out.
    let valid = scheme.starts_with(|first: char| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    let scheme = scheme.to_ascii_lowercase();
    (valid && !NEVER_HANDED_OVER.contains(&scheme.as_str())).then_some(scheme)
}

/// Whether an address from a page goes to its app, given what the site was
/// told before (`Some(true)` for allowed) and how the page came to ask.
///
/// - Allowed stays allowed: a meeting page sends its `zoommtg:` link by
///   itself, with no click to go on.
/// - Blocked stays blocked until someone clicks such a link again, so that
///   one wrong answer does not need a settings page to undo, and a script can
///   not bring the question back.
/// - A frame inside the page, an ad say, needs a click to be heard at all.
pub fn decide(remembered: Option<bool>, user_gesture: bool, main_frame: bool) -> Verdict {
    match remembered {
        Some(true) if main_frame || user_gesture => Verdict::Open,
        Some(false) if !user_gesture => Verdict::Ignore,
        _ if main_frame || user_gesture => Verdict::Ask,
        _ => Verdict::Ignore,
    }
}

/// Origin calculation matching `site_settings::origin_of`: lowercase scheme
/// and host, optional port, and trailing slash. Allows `http`, `https`, and
/// `chrome-extension`.
pub fn site_of(url: &str) -> Option<String> {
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

/// The address whose site is asking: the frame's, or the page's when CEF did
/// not say which frame and it was the page itself.
pub fn asker<'a>(page_url: &'a str, frame_url: &'a str, main_frame: bool) -> &'a str {
    match frame_url {
        "" if main_frame => page_url,
        frame_url => frame_url,
    }
}

/// A site as the question names it: the host for `https:`, the whole origin
/// for anything less, so a plain-http page does not pass for its secure twin.
pub fn shown_site(site: &str) -> &str {
    match site.strip_prefix("https://") {
        Some(host) => host.trim_end_matches('/'),
        None => site.trim_end_matches('/'),
    }
}

pub fn question(app: &str) -> String {
    format!("Open in {app}?")
}

pub fn recorded(choices: &Map<String, Value>, site: &str, scheme: &str) -> Option<bool> {
    choices.get(site)?.get(scheme)?.as_bool()
}

pub fn record(choices: &mut Map<String, Value>, site: &str, scheme: &str, open: bool) {
    let entry = choices
        .entry(site.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(entry) = entry {
        entry.insert(scheme.to_string(), Value::Bool(open));
    }
}

/// Answers kept before they were per origin were per host, with `www.` cut
/// off and the scheme ignored. Each moves to the `https:` origin of that host,
/// which it covered too: it no longer reaches the plain-http page or the
/// `www.` one, so nothing gains an answer it was not given. A key that is not
/// a host is dropped.
pub fn migrate(choices: Map<String, Value>) -> Map<String, Value> {
    let (current, old): (Map<String, Value>, Map<String, Value>) = choices
        .into_iter()
        .partition(|(site, _)| site.contains("://"));
    let mut migrated = current;
    for (host, answers) in old {
        let is_host = !host.is_empty()
            && host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
            });
        let Some(site) = is_host
            .then(|| site_of(&format!("https://{host}/")))
            .flatten()
        else {
            continue;
        };
        migrated.entry(site).or_insert(answers);
    }
    migrated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_links_are_recognized_by_their_scheme() {
        for (url, scheme) in [
            ("mailto:a@example.com", "mailto"),
            ("TEL:+4670123", "tel"),
            ("zoommtg://zoom.us/join?confno=1", "zoommtg"),
            ("slack://open", "slack"),
            ("notion://www.notion.so/page", "notion"),
            ("ms-teams:/l/meetup", "ms-teams"),
        ] {
            assert_eq!(app_scheme(url).as_deref(), Some(scheme));
        }
    }

    #[test]
    fn local_files_and_scripts_are_never_handed_over() {
        for url in [
            "file:///etc/passwd",
            "FILE:///etc/passwd",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "java\nscript:alert(1)",
            " javascript:alert(1)",
            "vbscript:x",
            "data:text/html,hi",
            "blob:https://example.com/1",
            "about:blank",
            "view-source:https://example.com",
            "chrome://settings",
            "applescript://com.apple.scripteditor?action=new",
            "smb://server/share",
            "x-apple-diskimage:thing",
            "https://example.com",
            "no-colon-here",
            ":mailto",
            "1mail:x",
        ] {
            assert_eq!(app_scheme(url), None, "{url:?}");
        }
    }

    #[test]
    fn an_address_too_long_to_read_is_not_handed_over() {
        let url = format!("mailto:{}", "a".repeat(MAX_URL_LENGTH));
        assert_eq!(app_scheme(&url), None);
    }

    #[test]
    fn a_new_site_is_asked_once_it_acts() {
        assert_eq!(decide(None, true, true), Verdict::Ask);
        assert_eq!(decide(None, false, true), Verdict::Ask);
        assert_eq!(decide(None, true, false), Verdict::Ask);
    }

    #[test]
    fn a_frame_nobody_clicked_is_not_heard() {
        assert_eq!(decide(None, false, false), Verdict::Ignore);
        assert_eq!(decide(Some(true), false, false), Verdict::Ignore);
        assert_eq!(decide(Some(false), false, false), Verdict::Ignore);
    }

    #[test]
    fn an_allowed_site_needs_no_click() {
        assert_eq!(decide(Some(true), false, true), Verdict::Open);
        assert_eq!(decide(Some(true), true, true), Verdict::Open);
        assert_eq!(decide(Some(true), true, false), Verdict::Open);
    }

    #[test]
    fn a_blocked_site_stays_quiet_until_someone_clicks() {
        assert_eq!(decide(Some(false), false, true), Verdict::Ignore);
        assert_eq!(decide(Some(false), true, true), Verdict::Ask);
    }

    #[test]
    fn answers_are_kept_per_site_and_scheme() {
        let gh = "https://github.com/";
        let mut choices = Map::new();
        record(&mut choices, gh, "mailto", true);
        record(&mut choices, gh, "slack", false);
        assert_eq!(recorded(&choices, gh, "mailto"), Some(true));
        assert_eq!(recorded(&choices, gh, "slack"), Some(false));
        assert_eq!(recorded(&choices, gh, "tel"), None);
        assert_eq!(recorded(&choices, "https://example.com/", "mailto"), None);
        record(&mut choices, gh, "mailto", false);
        assert_eq!(recorded(&choices, gh, "mailto"), Some(false));
    }

    #[test]
    fn a_site_is_its_whole_origin() {
        assert_eq!(
            site_of("https://www.GitHub.com/a/b").as_deref(),
            Some("https://www.github.com/")
        );
        assert_eq!(
            site_of("http://localhost:3000/").as_deref(),
            Some("http://localhost:3000/")
        );
        assert_eq!(
            site_of("https://bank.com@evil.example/").as_deref(),
            Some("https://evil.example/")
        );
        assert_eq!(site_of("about:blank"), None);
        assert_eq!(site_of("file:///Users/me/a.html"), None);
        assert_eq!(site_of(""), None);
    }

    #[test]
    fn plain_http_and_www_do_not_share_an_https_answer() {
        let mut choices = Map::new();
        record(&mut choices, "https://zoom.us/", "zoommtg", true);
        for other in [
            "http://zoom.us/",
            "https://www.zoom.us/",
            "https://zoom.us:8443/",
        ] {
            let site = site_of(other).unwrap();
            assert_eq!(recorded(&choices, &site, "zoommtg"), None, "{other}");
        }
        let site = site_of("https://zoom.us/j/123").unwrap();
        assert_eq!(recorded(&choices, &site, "zoommtg"), Some(true));
    }

    #[test]
    fn the_frame_that_asked_is_the_one_answered_for() {
        let page = "https://news.example/story";
        let ad = "https://ads.example/frame";
        assert_eq!(asker(page, ad, false), ad);
        assert_eq!(asker(page, page, true), page);
        // CEF did not say: the page itself only if it was the main frame.
        assert_eq!(asker(page, "", true), page);
        assert_eq!(asker(page, "", false), "");
        assert_eq!(site_of(asker(page, "", false)), None);
    }

    #[test]
    fn the_question_names_https_sites_by_host_and_others_in_full() {
        assert_eq!(shown_site("https://zoom.us/"), "zoom.us");
        assert_eq!(shown_site("http://zoom.us/"), "http://zoom.us");
        assert_eq!(shown_site("https://localhost:3000/"), "localhost:3000");
    }

    #[test]
    fn answers_kept_per_host_move_to_the_https_origin() {
        let old = serde_json::json!({
            "zoom.us": {"zoommtg": true},
            "localhost:3000": {"slack": false},
            "https://slack.com/": {"slack": true},
            "slack.com": {"slack": false},
            "not a host/": {"tel": true},
            "": {"tel": true},
        });
        let Value::Object(old) = old else {
            unreachable!()
        };
        let migrated = migrate(old);
        assert_eq!(
            recorded(&migrated, "https://zoom.us/", "zoommtg"),
            Some(true)
        );
        assert_eq!(
            recorded(&migrated, "https://localhost:3000/", "slack"),
            Some(false)
        );
        // An answer already kept per origin wins over an old one.
        assert_eq!(
            recorded(&migrated, "https://slack.com/", "slack"),
            Some(true)
        );
        assert_eq!(migrated.len(), 3, "{migrated:?}");
        assert_eq!(recorded(&migrated, "http://zoom.us/", "zoommtg"), None);
        assert_eq!(recorded(&migrated, "https://www.zoom.us/", "zoommtg"), None);
    }

    #[test]
    fn the_question_names_the_app() {
        assert_eq!(question("Mail"), "Open in Mail?");
    }
}
