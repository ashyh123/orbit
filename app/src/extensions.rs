//! Built-in `orbit-core` internal pages and bridge asset embedding.
//!
//! Pure packaging, manifest parsing, staging, CRX verification, updates, and
//! profile membership live in the zero-GPUI `orbit-extensions` crate and are
//! re-exported here.

pub use orbit_extensions::*;

use std::{fs, path::Path, sync::OnceLock};

use serde_json::json;

const SHIM: &str = include_str!("extensions/shim.js");
const HOST_SCRIPT: &str = include_str!("extensions/host.js");
const HOST_PAGE: &str = concat!(
    "<!doctype html><title>",
    crate::brand::short_name!(),
    "</title><script src=\"host.js\"></script>\n"
);

const BRIDGE_ASSETS: BridgeAssets<'static> = BridgeAssets {
    shim: SHIM,
    host_script: HOST_SCRIPT,
    host_page: HOST_PAGE,
};

/// Orbit's own extension. `debugger` tells the browser which tab id each page
/// has, `management` turns extensions on and off, `history` and `browsingData`
/// are what Orbit's pages show and clear, and `privacy` is the Settings page's
/// switches. All of it is far too strong to hand to other extensions, so this
/// one has it, and does only that. A script of anyone else's in here would own
/// the browser, hence the policy.
///
/// `key` fixes its id at [`CORE_ID`]. Without one, Chromium makes the id of an
/// unpacked extension from its folder's path, and moving the profile would
/// give it a new id and leave its storage behind. Only the public half is
/// here: an unpacked extension is never signed, so the private one was thrown
/// away once the id was made.
fn core_manifest() -> String {
    json!({
        "manifest_version": 3,
        "name": crate::brand::SHORT_NAME,
        "version": "1",
        "key": CORE_KEY,
        "permissions": ["debugger", "management", "history", "browsingData", "privacy"],
        "content_security_policy": {
            "extension_pages": "script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
        },
    })
    .to_string()
}

/// The public key in [`core_manifest`], as base64 DER SubjectPublicKeyInfo.
const CORE_KEY: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAmPxl/SaCdNvy+XU+KF/wCAINPDfnDKrk+jHChRqtzrIrvIg4ViKDEMvtv8S/yKoPGUVYAUkinZLBpoARucSqMErSOSpyY54VFVR5m+8dp2JAmx0a6vw6T/mT8YTimdVvsoV/fKTx6Uilj+ISWL3WcPi1+4S6g3b0oPCwN9UqC1X3Xdg/BNq7yXxh7vyL4yCDWnG11FCppcrznsfD21jmHkgiS00cemnmKuH88tE1V9AaJw5gxoQBowLDGlFhbvU7hH+MUa/Z24njZv6xbcJIAtC0HMsdal0V9U1Vdl0pNL25ZeyFOAUs1/WpYT6tUj6JTkuRAM6cQwC5fImBamrbRQIDAQAB";

const CORE_SCRIPT: &str = include_str!("extensions/core.js");
/// A page with nothing in it but its title, which only an extension's own
/// origin can serve. It tells whether extensions reached a profile.
const PROBE_PAGE: &str = "<!doctype html><title>orbit-extensions-reached-here</title>\n";
/// Where that page is, within Orbit's own extension, and the title it shows.
pub const PROBE_PATH: &str = "orbit_bridge/probe.html";
pub const PROBE_TITLE: &str = "orbit-extensions-reached-here";

/// The files of Orbit's own pages, within its own extension.
const PAGE_FILES: &[(&str, &str)] = &[
    ("page.js", include_str!("extensions/page.js")),
    ("page.css", include_str!("extensions/page.css")),
    ("manage.html", include_str!("extensions/manage.html")),
    ("manage.js", include_str!("extensions/manage.js")),
    ("manage.css", include_str!("extensions/manage.css")),
    ("settings.html", include_str!("extensions/settings.html")),
    ("settings.js", include_str!("extensions/settings.js")),
    ("settings.css", include_str!("extensions/settings.css")),
    ("history.html", include_str!("extensions/history.html")),
    ("history.css", include_str!("extensions/history.css")),
    ("history.js", include_str!("extensions/history.js")),
    ("downloads.html", include_str!("extensions/downloads.html")),
    ("downloads.js", include_str!("extensions/downloads.js")),
    ("reader.html", include_str!("extensions/reader.html")),
    ("reader.js", include_str!("extensions/reader.js")),
    ("welcome.html", include_str!("extensions/welcome.html")),
    ("welcome.js", include_str!("extensions/welcome.js")),
    ("welcome.css", include_str!("extensions/welcome.css")),
    ("planet.js", include_str!("extensions/planet.js")),
    ("about.html", include_str!("extensions/about.html")),
    ("about.js", include_str!("extensions/about.js")),
    ("probe.html", PROBE_PAGE),
];

/// Sedna's pages: what follows `sedna://`, and the page's own file.
const PAGES: &[(&str, &str)] = &[
    ("extensions", "manage.html"),
    ("settings", "settings.html"),
    ("history", "history.html"),
    ("downloads", "downloads.html"),
    ("reader", "reader.html"),
    ("welcome", "welcome.html"),
    ("about", "about.html"),
];

/// Set once Chromium has loaded Orbit's own extension: before that its pages
/// have nothing to load from.
static CORE_LOADED: OnceLock<()> = OnceLock::new();

/// What the pages' `{{…}}` placeholders stand for: the browser's name, so it
/// is spelled out only in `brand.rs`, and what the About page shows.
fn placeholders() -> [(&'static str, String); 10] {
    let (cef, chromium) = gpui_cef::engine_version().unwrap_or(("unknown", "unknown"));
    [
        ("{{name}}", crate::brand::NAME.into()),
        ("{{short_name}}", crate::brand::SHORT_NAME.into()),
        ("{{version}}", env!("CARGO_PKG_VERSION").into()),
        ("{{cef_version}}", cef.into()),
        ("{{chromium_version}}", chromium.into()),
        ("{{license}}", crate::brand::LICENSE.into()),
        // Empty while there is none, and about.js hides its row.
        (
            "{{source_url}}",
            crate::brand::SOURCE_URL.unwrap_or_default().into(),
        ),
        ("{{website_url}}", crate::brand::WEBSITE_URL.into()),
        ("{{scheme}}", crate::brand::SCHEME.into()),
        ("{{ui_language}}", crate::i18n::code().into()),
    ]
}

/// A page file with its placeholders filled in.
fn filled_in(text: &str) -> String {
    placeholders()
        .iter()
        .fold(text.to_string(), |text, (placeholder, value)| {
            text.replace(placeholder, value)
        })
}

/// Copies an extension folder into the profile and adds the bridge, ready for
/// [`install`].
pub fn stage(source: &Path, key: Option<&str>) -> Result<Staged, String> {
    orbit_extensions::stage_with_assets(source, key, BRIDGE_ASSETS)
}

/// Downloads an extension from the Chrome Web Store and stages it.
pub fn stage_from_store(id: &str) -> Result<Staged, String> {
    orbit_extensions::stage_from_store_with_assets(id, BRIDGE_ASSETS)
}

/// Writes Orbit's own extension, in this version of Orbit's form.
pub fn write_core() -> Result<(), String> {
    let root = root().ok_or("no home folder")?;
    // Under its old name it is a second folder with this extension's id.
    // Nothing is kept in it: all of it is written again below.
    fs::remove_dir_all(root.join(OLD_CORE_DIR)).ok();
    let dir = root.join(CORE_DIR);
    let bridge = dir.join(BRIDGE_DIR);
    fs::create_dir_all(&bridge).map_err(|error| error.to_string())?;
    let page_files = PAGE_FILES
        .iter()
        .map(|(name, content)| (bridge.join(name), filled_in(content)));
    // The icons Settings offers, as pictures for it to show.
    let icons = crate::app_icon::ICONS.iter().map(|icon| {
        let file = bridge.join(crate::app_icon::page_file(icon.id));
        (file, icon.svg.to_string())
    });
    for (path, content) in [
        (dir.join("manifest.json"), core_manifest()),
        (bridge.join("host.html"), HOST_PAGE.to_string()),
        (bridge.join("host.js"), CORE_SCRIPT.to_string()),
    ]
    .into_iter()
    .chain(page_files)
    .chain(icons)
    {
        // Nearly always what is there already. Reading it is cheaper than
        // writing it, and a file left alone keeps its date, so nothing that
        // watches these takes them for changed at every start.
        if fs::read(&path).is_ok_and(|on_disk| on_disk == content.as_bytes()) {
            continue;
        }
        fs::write(path, content).map_err(|error| error.to_string())?;
    }
    refresh_bridges(BRIDGE_ASSETS);
    Ok(())
}

/// Notes that Chromium has loaded Orbit's own extension, under `id`. That is
/// always [`CORE_ID`], which its key decides; anything else means the key did
/// not take, and its pages will not open.
pub fn core_loaded(id: &str) {
    if id != CORE_ID {
        log::error!("Chromium gave the browser's own extension the id {id}, not {CORE_ID}");
    }
    CORE_LOADED.get_or_init(|| ());
}

/// Where Orbit's own extension's files are, once it has loaded.
pub fn core_base() -> Option<String> {
    CORE_LOADED.get()?;
    Some(format!("chrome-extension://{CORE_ID}/"))
}

fn page_url_in(core: &str, name: &str) -> Option<String> {
    let (page, query) = name
        .split_once('?')
        .map_or((name, None), |(a, b)| (a, Some(b)));
    let (_, file) = PAGES.iter().find(|(known, _)| *known == page)?;
    let query = query.map(|query| format!("?{query}")).unwrap_or_default();
    Some(format!(
        "chrome-extension://{core}/{BRIDGE_DIR}/{file}{query}"
    ))
}

/// The real address of one of Sedna's pages: `page_url("history")` is what
/// `sedna://history` shows. `None` until orbit-core has loaded, or if there is
/// no such page. A query after the name goes along with it.
pub fn page_url(name: &str) -> Option<String> {
    CORE_LOADED.get()?;
    page_url_in(CORE_ID, name)
}

/// The file and what follows it, of a page of Orbit's own extension at `url`,
/// whichever id that extension had: `("history.html", "?q")`. Only the
/// pages, never the hidden page or the bridge every extension has.
fn page_file_of(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("chrome-extension://")?;
    let (id, path) = rest.split_once('/')?;
    // Under either name: pins and sessions saved while the browser was Bark
    // have the old one.
    let path = [BRIDGE_DIR, OLD_BRIDGE_DIR]
        .iter()
        .find_map(|dir| path.strip_prefix(dir)?.strip_prefix('/'))?;
    let end = path.find(['?', '#']).unwrap_or(path.len());
    let (file, rest) = path.split_at(end);
    let known = PAGES.iter().any(|(_, page)| *page == file);
    (is_extension_id(id) && known).then_some((file, rest))
}

fn own_address_in(core: &str, url: &str) -> Option<String> {
    let path = url
        .strip_prefix("chrome-extension://")?
        .strip_prefix(core)?
        .strip_prefix('/')?
        .strip_prefix(BRIDGE_DIR)?
        .strip_prefix('/')?;
    let file = path.split(['?', '#']).next()?;
    let (name, _) = PAGES.iter().find(|(_, known)| *known == file)?;
    Some(format!("{}://{name}", crate::brand::SCHEME))
}

/// What to show for an address: the `sedna://` name of Sedna's own pages, and
/// anything else as it is.
pub fn display_url(url: &str) -> String {
    own_address_in(CORE_ID, url).unwrap_or_else(|| url.to_string())
}

/// An address saved by an earlier version, as this one would save it. Orbit's
/// own extension had an id made from its folder's path until it had a key,
/// so its pages' addresses in pins and sessions have the old id in them; and
/// a `sedna://` name stands for the page's real address.
/// Anything else is left as it is.
pub fn current_address(url: &str) -> String {
    let named = crate::url::own_page(url).and_then(|name| page_url_in(CORE_ID, name));
    let moved = || {
        let (file, rest) = page_file_of(url)?;
        Some(format!(
            "chrome-extension://{CORE_ID}/{BRIDGE_DIR}/{file}{rest}"
        ))
    };
    named.or_else(moved).unwrap_or_else(|| url.to_string())
}

/// Whether an address is the hidden page of Orbit's own extension, the only
/// page whose word the browser takes for what Orbit's pages ask.
pub fn is_core_host(url: &str) -> bool {
    CORE_LOADED.get().is_some()
        && url == format!("chrome-extension://{CORE_ID}/{BRIDGE_DIR}/host.html")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use base64::Engine as _;
    use serde_json::{json, Value};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("orbit-ext-{name}-{}-{n}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn own_pages_have_a_real_address_and_a_named_one() {
        let core = "a".repeat(32);
        let url = page_url_in(&core, "history").unwrap();
        assert_eq!(
            url,
            format!("chrome-extension://{core}/orbit_bridge/history.html")
        );
        assert_eq!(
            own_address_in(&core, &url).as_deref(),
            Some("sedna://history")
        );
        let url = page_url_in(&core, "extensions").unwrap();
        assert_eq!(
            own_address_in(&core, &url).as_deref(),
            Some("sedna://extensions")
        );
        assert_eq!(
            display_url(&page_url_in(CORE_ID, "about").unwrap()),
            "sedna://about"
        );
    }

    #[test]
    fn the_core_key_gives_the_core_id() {
        let der = base64::engine::general_purpose::STANDARD
            .decode(CORE_KEY)
            .unwrap();
        assert_eq!(crx::id_of_key(&der), CORE_ID);
        let manifest: Value = serde_json::from_str(&core_manifest()).unwrap();
        assert_eq!(manifest["key"], CORE_KEY);
    }

    #[test]
    fn nothing_else_may_take_the_core_id() {
        assert!(claims_core_id(Some(CORE_KEY)));
        let spaced = format!("{}\n{}", &CORE_KEY[..64], &CORE_KEY[64..]);
        assert!(claims_core_id(Some(&spaced)));
        assert!(!claims_core_id(None));
        assert!(!claims_core_id(Some("KEY")));
        let dir = scratch("impostor");
        fs::write(
            dir.join("manifest.json"),
            json!({ "name": "x", "version": "1", "key": CORE_KEY }).to_string(),
        )
        .unwrap();
        assert!(is_impostor(&dir));
        assert!(stage(&dir, None).is_err());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn saved_addresses_of_own_pages_move_to_the_current_id() {
        let old = "b".repeat(32);
        let current = |file: &str| format!("chrome-extension://{CORE_ID}/orbit_bridge/{file}");
        assert_eq!(
            current_address(&format!(
                "chrome-extension://{old}/orbit_bridge/settings.html"
            )),
            current("settings.html")
        );
        assert_eq!(
            current_address(&format!(
                "chrome-extension://{old}/orbit_bridge/reader.html?id=3#top"
            )),
            current("reader.html?id=3#top")
        );
        assert_eq!(current_address("sedna://history"), current("history.html"));
        assert_eq!(current_address("sedna://about"), current("about.html"));
        for kept in [
            format!("chrome-extension://{old}/orbit_bridge/host.html"),
            format!("chrome-extension://{old}/popup.html"),
            "chrome-extension://short/orbit_bridge/settings.html".to_string(),
            "https://example.com/orbit_bridge/settings.html".to_string(),
            "sedna://nonsense".to_string(),
            "orbit://history".to_string(),
        ] {
            assert_eq!(current_address(&kept), kept);
        }
    }

    #[test]
    fn pages_are_written_with_every_placeholder_filled_in() {
        for (name, content) in PAGE_FILES {
            let filled = filled_in(content);
            assert!(!filled.contains("{{"), "{name}");
            assert!(!filled.contains("Bark"), "{name} names the old name");
        }
        assert!(filled_in("About {{short_name}}").ends_with(crate::brand::SHORT_NAME));
    }

    #[test]
    fn a_query_stays_on_the_address_but_out_of_the_name() {
        let core = "a".repeat(32);
        let url = page_url_in(&core, "reader?id=3").unwrap();
        assert!(url.ends_with("reader.html?id=3"));
        assert_eq!(
            own_address_in(&core, &url).as_deref(),
            Some("sedna://reader")
        );
    }

    #[test]
    fn there_is_no_named_address_for_what_is_not_an_own_page() {
        let core = "a".repeat(32);
        assert_eq!(page_url_in(&core, "nonsense"), None);
        assert_eq!(page_url_in(&core, "../../etc/passwd"), None);
        assert_eq!(page_url_in(&core, "manage.html"), None);
        let other = "b".repeat(32);
        for url in [
            format!("chrome-extension://{other}/orbit_bridge/history.html"),
            format!("chrome-extension://{core}/orbit_bridge/host.html"),
            format!("chrome-extension://{core}/history.html"),
            "https://example.com/orbit_bridge/history.html".to_string(),
        ] {
            assert_eq!(own_address_in(&core, &url), None, "{url}");
        }
    }

    #[test]
    fn every_page_comes_with_its_files() {
        for (_, file) in PAGES {
            assert!(PAGE_FILES.iter().any(|(name, _)| name == file), "{file}");
            // It shows only what is filled in when it is written.
            if *file == "about.html" {
                continue;
            }
            let script = file.replace(".html", ".js");
            assert!(
                PAGE_FILES.iter().any(|(name, _)| *name == script),
                "{script}"
            );
        }
    }

    #[test]
    fn no_page_of_orbits_writes_markup() {
        for (name, content) in PAGE_FILES.iter().filter(|(name, _)| name.ends_with(".js")) {
            for sink in [
                "innerHTML",
                "outerHTML",
                "insertAdjacentHTML",
                "document.write",
            ] {
                assert!(!content.contains(sink), "{name} uses {sink}");
            }
        }
    }

    #[test]
    fn the_core_manifest_is_valid_and_asks_for_what_the_pages_use() {
        let manifest: Value = serde_json::from_str(&core_manifest()).unwrap();
        for permission in [
            "debugger",
            "management",
            "history",
            "browsingData",
            "privacy",
        ] {
            assert!(manifest["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == permission));
        }
    }

    #[test]
    fn orbit_core_s_host_page_speaks_only_through_its_own_script() {
        use gpui_cef::{trusted_payload, MESSAGE_PREFIX};
        let core = "a".repeat(32);
        let source = host_message_source(&core);
        let required = Some(source.as_str());
        let line = format!("{MESSAGE_PREFIX}{{\"page\":{{\"action\":\"run\"}}}}");
        let host = format!("chrome-extension://{core}/{BRIDGE_DIR}/host.html");
        assert!(trusted_payload(&line, &source, &host, required).is_some());
        // Sent to another extension's page, which names orbit-core's script.
        let rogue = format!(
            "chrome-extension://{}/{BRIDGE_DIR}/host.html",
            "b".repeat(32)
        );
        assert!(trusted_payload(&line, &source, &rogue, required).is_none());
        // Sent to one of Orbit's own pages: its scripts are not the host's.
        let settings = page_url_in(&core, "settings").unwrap();
        let script = format!("chrome-extension://{core}/{BRIDGE_DIR}/settings.js");
        assert!(trusted_payload(&line, &script, &settings, required).is_none());
        // `core.js` is what the host page runs, under the bound name.
        assert!(HOST_PAGE.contains("src=\"host.js\""));
        assert!(CORE_SCRIPT.contains(MESSAGE_PREFIX));
        // Orbit's pages go through it: none writes a message itself.
        for (name, content) in PAGE_FILES.iter().filter(|(name, _)| name.ends_with(".js")) {
            assert!(!content.contains(MESSAGE_PREFIX), "{name}");
        }
    }

    #[test]
    fn pages_saved_under_the_old_folder_name_still_open() {
        let old = format!("chrome-extension://{CORE_ID}/bark_bridge/history.html?q=a");
        assert_eq!(
            current_address(&old),
            format!("chrome-extension://{CORE_ID}/{BRIDGE_DIR}/history.html?q=a")
        );
    }

    #[test]
    fn secondary_keystrokes_match_cmd_on_macos() {
        for (chrome, mac) in [
            ("Ctrl+Shift+Y", "cmd-shift-y"),
            ("Command+Shift+X", "cmd-shift-x"),
            ("Ctrl+Comma", "cmd-,"),
            ("Ctrl+Shift+9", "cmd-shift-9"),
        ] {
            let parsed = gpui::Keystroke::parse(&commands::keystroke(chrome).unwrap()).unwrap();
            let expected = gpui::Keystroke::parse(mac).unwrap();
            assert_eq!(parsed.modifiers, expected.modifiers, "{chrome}");
            assert_eq!(parsed.key, expected.key, "{chrome}");
        }
    }

    #[test]
    fn history_builtin_page_map_matches_pages() {
        let history_js = include_str!("extensions/history.js");
        let start = history_js
            .find("const BUILTIN_PAGES = {")
            .expect("BUILTIN_PAGES map in history.js");
        let block = &history_js[start..];
        let end = block.find("};").expect("end of BUILTIN_PAGES");
        let map_body = &block[..end];

        let mut js_entries = 0usize;
        for line in map_body.lines().skip(1) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                js_entries += 1;
            }
        }
        assert_eq!(js_entries, PAGES.len());

        for (name, file) in PAGES {
            let expected = format!("'{file}': '{name}'");
            assert!(
                map_body.contains(&expected),
                "history.js BUILTIN_PAGES missing {expected}"
            );
        }
    }
}
