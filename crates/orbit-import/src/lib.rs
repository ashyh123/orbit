//! Moving in from another browser: finding the Chromium-family browsers, and
//! Firefox and Zen, on this Mac, saying what each profile has, and reading
//! what the user picks.
//!
//! What is read here becomes, once the user asks for it:
//! - cookies: login sessions decrypted from Chromium's `Cookies` (via its
//!   macOS Login Keychain Safe Storage secret) or read from Firefox / Zen's
//!   `cookies.sqlite`, then hot-injected into the target profile ([`cookies`]).
//! - bookmarks: one pinned folder per profile, in the space showing, with the
//!   bookmark folders inside it ([`bookmarks`]). Arc has no bookmarks to speak
//!   of, so its sidebar comes instead, as spaces, pins, folders and favorites
//!   ([`arc`]).
//! - history: a database of the browser's own that the command bar searches
//!   ([`history`]).
//! - extensions: the ids of those that came from the Chrome Web Store, to be
//!   fetched from there again ([`extensions`]).
//!
//! Firefox and Zen keep bookmarks and history in one database, read in
//! [`firefox`] into the same shapes, and have no extensions that can come.
//!
//! Safari's folder is closed to other apps, so it is always offered and read
//! from the file Safari exports when asked ([`safari`]).
//!
//! These files are private to each browser and change between versions, so
//! everything here expects the unexpected: what it cannot read becomes a
//! warning, and the rest carries on. Reading these folders needs no Full Disk
//! Access. A browser's Keychain Safe Storage item is read only when the user
//! asks to import cookies from that browser; passwords stay where they are.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

pub mod arc;
pub mod bookmarks;
pub mod cookies;
pub mod extensions;
pub mod firefox;
pub mod history;
pub mod plan;
pub mod safari;

/// How much of a title is worth keeping.
const MAX_TITLE: usize = 300;
/// How big a browser's icon is asked for, in pixels, and the most it may
/// weigh: it is shown at well under half of that.
const ICON_SIZE: &str = "128";
const MAX_ICON: usize = 256 * 1024;
/// The biggest `Bookmarks`, `Local State`, preferences or `profiles.ini` file
/// worth reading.
/// Real ones are a few megabytes at most.
const MAX_FILE: u64 = 64 * 1024 * 1024;

/// A browser this can import from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Browser {
    /// The start of a source's id.
    pub key: &'static str,
    /// What the user knows it as.
    pub name: &'static str,
    /// Its user data folder, under `~/Library/Application Support`.
    pub dir: &'static str,
    /// Arc keeps its sidebar beside the user data folder, and that is what
    /// comes over from it in place of bookmarks.
    pub is_arc: bool,
    /// Firefox, or a browser built on it: its profiles are listed in
    /// `profiles.ini` and keep everything in `places.sqlite` ([`firefox`]).
    pub is_firefox: bool,
}

const fn browser(
    key: &'static str,
    name: &'static str,
    dir: &'static str,
    is_arc: bool,
    is_firefox: bool,
) -> Browser {
    Browser {
        key,
        name,
        dir,
        is_arc,
        is_firefox,
    }
}

const fn chromium(key: &'static str, name: &'static str, dir: &'static str) -> Browser {
    browser(key, name, dir, false, false)
}

const CHROME_KC: (&str, &str) = ("Chrome Safe Storage", "Chrome");
const BRAVE_KC: (&str, &str) = ("Brave Safe Storage", "Brave");
const EDGE_KC: (&str, &str) = ("Microsoft Edge Safe Storage", "Microsoft Edge");
const OPERA_KC: (&str, &str) = ("Opera Safe Storage", "Opera");
const CHROMIUM_KC: (&str, &str) = ("Chromium Safe Storage", "Chromium");

macro_rules! browser_table {
    ($(($ctor:ident, $key:literal, $name:literal, $dir:literal, $app:literal, $kc:expr)),* $(,)?) => {
        /// The browsers looked for, in the order they are offered.
        pub const BROWSERS: &[Browser] = &[
            $($ctor($key, $name, $dir),)*
        ];

        impl Browser {
            /// macOS Login Keychain `(service, account)` used by this Chromium-family
            /// browser to protect cookies. `None` for Gecko browsers (which store
            /// cookies unencrypted in `cookies.sqlite`) and Safari.
            pub fn keychain_item(&self) -> Option<(&'static str, &'static str)> {
                if self.is_firefox || self.key == "safari" {
                    return None;
                }
                Some(match self.key {
                    $($key => $kc,)*
                    _ => CHROMIUM_KC,
                })
            }

            /// The app's name in an Applications folder.
            fn app(&self) -> &'static str {
                match self.key {
                    "safari" => "Safari.app",
                    $($key => $app,)*
                    _ => "Zen.app",
                }
            }
        }
    };
}

const fn arc_browser(key: &'static str, name: &'static str, dir: &'static str) -> Browser {
    browser(key, name, dir, true, false)
}

const fn firefox_browser(key: &'static str, name: &'static str, dir: &'static str) -> Browser {
    browser(key, name, dir, false, true)
}

browser_table! {
    (arc_browser, "arc", "Arc", "Arc/User Data", "Arc.app", ("Arc Safe Storage", "Arc")),
    (chromium, "chrome", "Google Chrome", "Google/Chrome", "Google Chrome.app", CHROME_KC),
    (chromium, "dia", "Dia", "Dia/User Data", "Dia.app", ("Dia Safe Storage", "Dia")),
    (chromium, "ego-lite", "ego lite", "Citro Labs/ego lite", "ego lite.app", ("ego safe storage", "ego")),
    (chromium, "brave", "Brave", "BraveSoftware/Brave-Browser", "Brave Browser.app", BRAVE_KC),
    (chromium, "edge", "Microsoft Edge", "Microsoft Edge", "Microsoft Edge.app", EDGE_KC),
    (chromium, "vivaldi", "Vivaldi", "Vivaldi", "Vivaldi.app", ("Vivaldi Safe Storage", "Vivaldi")),
    (chromium, "helium", "Helium", "net.imput.helium", "Helium.app", CHROMIUM_KC),
    (chromium, "chromium", "Chromium", "Chromium", "Chromium.app", CHROMIUM_KC),
    // Opera keeps its one profile in the user data folder itself.
    (chromium, "opera", "Opera", "com.operasoftware.Opera", "Opera.app", OPERA_KC),
    (chromium, "opera-gx", "Opera GX", "com.operasoftware.OperaGX", "Opera GX.app", OPERA_KC),
    // The less common of Chromium's family, and the early releases of the
    // common ones. Where each keeps its data is from what is known of it, not
    // from a copy on a Mac here: one that is somewhere else is never found,
    // and so never offered.
    (chromium, "chrome-beta", "Chrome Beta", "Google/Chrome Beta", "Google Chrome Beta.app", CHROME_KC),
    (chromium, "chrome-dev", "Chrome Dev", "Google/Chrome Dev", "Google Chrome Dev.app", CHROME_KC),
    (chromium, "chrome-canary", "Chrome Canary", "Google/Chrome Canary", "Google Chrome Canary.app", CHROME_KC),
    (chromium, "comet", "Comet", "Comet", "Comet.app", ("Comet Safe Storage", "Comet")),
    (chromium, "brave-beta", "Brave Beta", "BraveSoftware/Brave-Browser-Beta", "Brave Browser Beta.app", BRAVE_KC),
    (chromium, "brave-nightly", "Brave Nightly", "BraveSoftware/Brave-Browser-Nightly", "Brave Browser Nightly.app", BRAVE_KC),
    (chromium, "edge-beta", "Edge Beta", "Microsoft Edge Beta", "Microsoft Edge Beta.app", EDGE_KC),
    (chromium, "edge-dev", "Edge Dev", "Microsoft Edge Dev", "Microsoft Edge Dev.app", EDGE_KC),
    (chromium, "edge-canary", "Edge Canary", "Microsoft Edge Canary", "Microsoft Edge Canary.app", EDGE_KC),
    (chromium, "sidekick", "Sidekick", "Sidekick", "Sidekick.app", CHROMIUM_KC),
    (chromium, "thorium", "Thorium", "Thorium", "Thorium.app", CHROMIUM_KC),
    (chromium, "yandex", "Yandex", "Yandex/YandexBrowser", "Yandex.app", ("Yandex Safe Storage", "Yandex")),
    (chromium, "whale", "Whale", "Naver/Whale", "Whale.app", CHROMIUM_KC),
    (chromium, "wavebox", "Wavebox", "WaveboxApp", "Wavebox.app", CHROMIUM_KC),
    (firefox_browser, "firefox", "Firefox", "Firefox", "Firefox.app", CHROMIUM_KC),
    (firefox_browser, "zen", "Zen", "zen", "Zen.app", CHROMIUM_KC),
    // And of Firefox's.
    (firefox_browser, "librewolf", "LibreWolf", "librewolf", "LibreWolf.app", CHROMIUM_KC),
    (firefox_browser, "waterfox", "Waterfox", "Waterfox", "Waterfox.app", CHROMIUM_KC),
    (firefox_browser, "floorp", "Floorp", "Floorp", "Floorp.app", CHROMIUM_KC),
    (firefox_browser, "mullvad", "Mullvad Browser", "MullvadBrowser", "Mullvad Browser.app", CHROMIUM_KC),
}

/// Safari, which is not looked for: it is on every Mac, and its own folder
/// cannot be read, so it is offered as a step of its own ([`safari`]).
pub const SAFARI: Browser = chromium("safari", "Safari", "");

/// A custom Chromium user-data folder picked by the user or passed via `--data-path`.
pub const CUSTOM_CHROMIUM: Browser = chromium("custom", "Custom Chromium", "");

impl Browser {
    /// The browser's own icon as this Mac has it, a small PNG in a `data:`
    /// address, to show beside its name. Nothing if the app is not in an
    /// Applications folder, or its icon cannot be read: the name will do.
    /// It runs two of macOS's tools, so not on the main thread.
    pub fn icon(&self) -> Option<String> {
        use base64::Engine as _;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // Safari is part of macOS, and lives in its cryptex rather than in
        // `/Applications` on newer versions.
        let folders = [
            Some(PathBuf::from("/Applications")),
            home.map(|home| home.join("Applications")),
            Some(PathBuf::from(
                "/System/Volumes/Preboot/Cryptexes/App/System/Applications",
            )),
        ];
        let app = folders
            .into_iter()
            .flatten()
            .map(|folder| folder.join(self.app()))
            .find(|app| app.is_dir())?;
        let run = |tool: &str, args: &[&std::ffi::OsStr]| {
            let output = std::process::Command::new(tool).args(args).output().ok()?;
            output.status.success().then_some(output.stdout)
        };
        let info = app.join("Contents/Info.plist");
        let named = run(
            "/usr/bin/plutil",
            &[
                "-extract".as_ref(),
                "CFBundleIconFile".as_ref(),
                "raw".as_ref(),
                info.as_os_str(),
            ],
        )?;
        let named = String::from_utf8(named).ok()?;
        let named = named.trim();
        // A name from someone else's file: only a file name, nothing with a way out of the folder.
        if named.is_empty() || named.contains(['/', '\\']) || named.starts_with('.') {
            return None;
        }
        let mut art = app.join("Contents/Resources").join(named);
        if art.extension().is_none() {
            art.set_extension("icns");
        }
        let small = std::env::temp_dir().join(format!(
            "orbit-icon-{}-{}.png",
            std::process::id(),
            self.key
        ));
        run(
            "/usr/bin/sips",
            &[
                "-s".as_ref(),
                "format".as_ref(),
                "png".as_ref(),
                "-Z".as_ref(),
                ICON_SIZE.as_ref(),
                art.as_os_str(),
                "--out".as_ref(),
                small.as_os_str(),
            ],
        )?;
        let bytes = std::fs::read(&small).ok();
        std::fs::remove_file(&small).ok();
        let bytes =
            bytes.filter(|bytes| bytes.len() <= MAX_ICON && bytes.starts_with(b"\x89PNG"))?;
        Some(format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }
}

/// The icons of the browsers these sources are of, by the browser's key.
pub fn icons(sources: &[Source]) -> HashMap<&'static str, String> {
    let mut icons = HashMap::new();
    for source in sources {
        let key = source.browser.key;
        if !icons.contains_key(key) {
            if let Some(icon) = source.browser.icon() {
                icons.insert(key, icon);
            }
        }
    }
    icons
}

/// One profile of one browser, and what it has to bring.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// `chrome:Default`: the browser's key and the profile's folder.
    pub id: String,
    pub browser: Browser,
    /// The profile's name in that browser.
    pub profile: String,
    /// The profile's folder.
    pub dir: PathBuf,
    /// Bookmarks, or for Arc the pinned tabs and favorites.
    pub bookmarks: usize,
    pub history: bool,
    /// Whether this profile has a cookies database to import. Checked by file
    /// presence only — Keychain is never touched during scanning.
    pub cookies: bool,
    /// Extensions from the Web Store, which can come along. Always 0 for
    /// Firefox and Zen, whose add-ons are not Chrome extensions.
    pub extensions: usize,
    /// Arc's spaces in this profile. Always 0 for the others.
    pub spaces: usize,
    /// True when macOS App Data privacy (`EPERM`) blocked reading this
    /// browser's folder so the UI/CLI can prompt the user to grant access.
    pub permission_denied: bool,
}

impl Source {
    /// Safari: offered, but read from a file the user picks, never from here.
    pub fn is_guided(&self) -> bool {
        self.browser == SAFARI
    }

    /// What the onboarding page gets. The id is all it sends back, except
    /// for a guided source, which the page leads through its own step.
    pub fn to_json(&self) -> Value {
        let mut row = json!({
            "id": self.id,
            "key": self.browser.key,
            "browser": self.browser.name,
            "profile": self.profile,
            "bookmarks": self.bookmarks,
            "history": self.history,
            "cookies": self.cookies,
            "extensions": self.extensions,
            "spaces": self.spaces,
        });
        if self.is_guided() {
            row["guided"] = true.into();
        }
        if self.permission_denied {
            row["permissionDenied"] = true.into();
        }
        row
    }

    /// "Google Chrome", or "Google Chrome (Work)" when there is more than one
    /// profile to tell apart.
    pub fn label(&self, alone: bool) -> String {
        if alone {
            self.browser.name.to_string()
        } else {
            format!("{} ({})", self.browser.name, self.profile)
        }
    }
}

/// A title for showing: no control characters, and not endless.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Only the web comes over: a browser's own pages, scripts and files stay.
pub(crate) fn is_web_address(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let spotless = !url
        .trim()
        .chars()
        .any(|c| c.is_whitespace() || c.is_control());
    (lower.starts_with("https://") || lower.starts_with("http://")) && spotless
}

/// Reads a small file as text, or nothing if it is missing or far too big.
pub(crate) fn read_small(path: &Path) -> Option<String> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MAX_FILE {
        log::warn!("{} is too big to import", path.display());
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// The names a browser's profiles go by, by folder, from Chromium's `Local
/// State`.
pub fn profile_names(local_state: &str) -> HashMap<String, String> {
    let Ok(root) = serde_json::from_str::<Value>(local_state) else {
        return HashMap::new();
    };
    let cache = root
        .get("profile")
        .and_then(|profile| profile.get("info_cache"))
        .and_then(Value::as_object);
    cache
        .into_iter()
        .flatten()
        .filter_map(|(dir, info)| Some((dir.clone(), clean(info.get("name")?.as_str()?))))
        .filter(|(_, name)| !name.is_empty())
        .collect()
}

/// The profile folders in a user data folder, in a steady order: `Default`
/// first, then `Profile 1`, `Profile 2` and so on by number. Guest and system
/// profiles hold nothing anyone chose to keep.
fn profile_dirs(user_data: &Path, names: &HashMap<String, String>) -> Vec<String> {
    let mut dirs: Vec<String> = names.keys().cloned().collect();
    for entry in std::fs::read_dir(user_data).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_profile = name == "Default" || name.starts_with("Profile ");
        if is_profile && entry.path().is_dir() && !dirs.contains(&name) {
            dirs.push(name);
        }
    }
    dirs.retain(|dir| {
        !dir.contains(['/', '\\'])
            && dir != ".."
            && dir != "Guest Profile"
            && dir != "System Profile"
            && user_data.join(dir).is_dir()
    });
    let order = |dir: &String| match dir.as_str() {
        "Default" => (0, 0, String::new()),
        other => match other.strip_prefix("Profile ").and_then(|n| n.parse().ok()) {
            Some(number) => (1, number, String::new()),
            None => (2, 0, other.to_string()),
        },
    };
    dirs.sort_by_key(order);
    dirs
}

/// Every profile of every browser found under `support`, which is
/// `~/Library/Application Support` outside tests. Profiles with nothing to
/// bring are left out. This reads bookmarks and preferences, which are small,
/// and only looks at whether there is a history, so it is quick.
pub fn scan_in(support: &Path) -> Vec<Source> {
    let mut sources = Vec::new();
    for browser in BROWSERS {
        let user_data = support.join(browser.dir);
        if !user_data.is_dir() {
            continue;
        }
        if let Err(err) = std::fs::read_dir(&user_data) {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                sources.push(Source {
                    id: format!("{}:permission-denied", browser.key),
                    browser: *browser,
                    profile: "Permission needed".into(),
                    dir: user_data,
                    bookmarks: 0,
                    history: false,
                    cookies: false,
                    extensions: 0,
                    spaces: 0,
                    permission_denied: true,
                });
            }
            continue;
        }
        if browser.is_firefox {
            sources.extend(scan_firefox(browser, &user_data));
            continue;
        }
        sources.extend(scan_chromium_dir(
            browser,
            &user_data,
            browser.key,
            browser.is_arc,
        ));
    }
    sources
}

/// Scans an arbitrary Chromium `User Data` directory (picked by the user or
/// supplied via `--data-path`). Uses `browser` (or [`CUSTOM_CHROMIUM`]) as its
/// browser descriptor so Keychain lookup matches when a known browser key is
/// given.
pub fn scan_custom_chromium(user_data: &Path, browser: Option<Browser>) -> Vec<Source> {
    if !user_data.is_dir() {
        return Vec::new();
    }
    let browser = browser.unwrap_or(CUSTOM_CHROMIUM);
    let prefix = format!("custom:{}", user_data.to_string_lossy());
    scan_chromium_dir(&browser, user_data, &prefix, false)
}

fn scan_chromium_dir(
    browser: &Browser,
    user_data: &Path,
    id_prefix: &str,
    read_arc: bool,
) -> Vec<Source> {
    let names = read_small(&user_data.join("Local State"))
        .map(|text| profile_names(&text))
        .unwrap_or_default();
    let sidebar = read_arc
        .then(|| arc::read_sidebar(user_data).ok())
        .flatten();
    let mut dirs = profile_dirs(user_data, &names);
    // Opera has no profile folders: its one profile is the folder itself.
    let flat = dirs.is_empty() && user_data.join("Preferences").is_file();
    if flat {
        dirs.push(String::new());
    }
    let mut sources = Vec::new();
    for dir in dirs {
        let path = if flat {
            user_data.to_path_buf()
        } else {
            user_data.join(&dir)
        };
        let id_dir = if flat { "Default" } else { dir.as_str() };
        let profile = names.get(&dir).cloned().unwrap_or_else(|| match id_dir {
            "Default" => "Default".to_string(),
            other => other.to_string(),
        });
        let (bookmarks, spaces) = match &sidebar {
            Some(sidebar) => {
                let profile = arc::ArcProfile::from_dir(id_dir);
                (sidebar.count_pins(&profile), sidebar.count_spaces(&profile))
            }
            None if read_arc => (0, 0),
            None => (
                bookmarks::read_profile(&path)
                    .and_then(Result::ok)
                    .map_or(0, |found| found.count),
                0,
            ),
        };
        let source = Source {
            id: format!("{id_prefix}:{id_dir}"),
            browser: *browser,
            profile,
            history: path.join("History").is_file(),
            cookies: cookies::chromium_db_path(&path).is_some(),
            extensions: extensions::read_profile(&path).ids.len(),
            dir: path,
            bookmarks,
            spaces,
            permission_denied: false,
        };
        if source.bookmarks > 0
            || source.history
            || source.cookies
            || source.extensions > 0
            || source.spaces > 0
        {
            sources.push(source);
        }
    }
    sources
}

/// The profiles of Firefox or a browser built on it that have something to
/// bring. One that has a `places.sqlite` that cannot be read is still listed
/// as having history, so that importing it says why it could not.
fn scan_firefox(browser: &Browser, user_data: &Path) -> Vec<Source> {
    let mut sources = Vec::new();
    for profile in firefox::profiles(user_data) {
        let (bookmarks, history) = match firefox::read_profile(&profile.dir) {
            Some(Ok((found, history))) => (found.count, history),
            Some(Err(error)) => {
                log::warn!("could not read {}: {error}", profile.dir.display());
                (0, true)
            }
            None => (0, false),
        };
        let cookies = cookies::firefox_db_path(&profile.dir).is_some();
        if bookmarks > 0 || history || cookies {
            sources.push(Source {
                id: format!("{}:{}", browser.key, profile.id),
                browser: *browser,
                profile: profile.name,
                dir: profile.dir,
                bookmarks,
                history,
                cookies,
                extensions: 0,
                spaces: 0,
                permission_denied: false,
            });
        }
    }
    sources
}

/// `~/Library/Application Support`.
pub fn support_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support"))
}

/// Safari's one row. What it has is not known until its export is read.
pub fn safari_source() -> Source {
    Source {
        id: SAFARI.key.into(),
        browser: SAFARI,
        profile: SAFARI.name.into(),
        dir: PathBuf::new(),
        bookmarks: 0,
        history: false,
        cookies: false,
        extensions: 0,
        spaces: 0,
        permission_denied: false,
    }
}

/// Every browser profile on this Mac with something to bring, and Safari.
pub fn scan() -> Vec<Source> {
    let mut sources = support_dir().map_or_else(Vec::new, |support| scan_in(&support));
    if cfg!(target_os = "macos") {
        sources.push(safari_source());
    }
    sources
}

/// Where imported data lands in Orbit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ImportPlacement {
    /// Merge into the Space currently showing in the front window.
    #[default]
    CurrentSpace,
    /// Create a dedicated Space (with its own Orbit profile) per source profile.
    NewSpacePerProfile,
    /// Merge into a specific existing Space by its numeric id.
    ExistingSpace(u64),
}

impl ImportPlacement {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("current") {
            "new-space" => Self::NewSpacePerProfile,
            other => other
                .strip_prefix("space:")
                .and_then(|id| id.parse::<u64>().ok())
                .map_or(Self::CurrentSpace, Self::ExistingSpace),
        }
    }
}

/// What the user asked to bring.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub sources: Vec<String>,
    pub bookmarks: bool,
    pub history: bool,
    pub cookies: bool,
    pub extensions: bool,
    pub placement: ImportPlacement,
    /// Extra custom Chromium User Data directories to include when scanning,
    /// paired with an optional known browser key for Keychain Safe Storage lookup.
    pub custom_dirs: Vec<(PathBuf, Option<String>)>,
}

impl Choice {
    /// From the page's `import-run` request. Anything missing is a no.
    pub fn from_request(request: &Value) -> Self {
        let flag = |key: &str| request[key].as_bool().unwrap_or(false);
        let mut custom_dirs: Vec<(PathBuf, Option<String>)> = request["customDirs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| (PathBuf::from(s), None))
            .collect();
        if let Some(dir) = request["dataPath"].as_str().filter(|s| !s.is_empty()) {
            let path = PathBuf::from(dir);
            if !custom_dirs.iter().any(|(existing, _)| *existing == path) {
                custom_dirs.push((path, None));
            }
        }
        Self {
            sources: request["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            bookmarks: flag("bookmarks"),
            history: flag("history"),
            cookies: flag("cookies"),
            extensions: flag("extensions"),
            placement: ImportPlacement::parse(request["placement"].as_str()),
            custom_dirs,
        }
    }
}

/// A profile whose cookies are to be decrypted and injected.
#[derive(Clone, Debug, PartialEq)]
pub struct CookiesFrom {
    pub source_id: String,
    pub dir: PathBuf,
    pub label: String,
    pub browser_name: &'static str,
    pub keychain: Option<(&'static str, &'static str)>,
    pub arc: Option<arc::ArcProfile>,
    pub firefox: bool,
}

/// One chosen source profile's bookmarks and its display metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceBookmarks {
    pub source_id: String,
    pub space_name: String,
    pub folder_name: String,
    pub items: Vec<plan::Item>,
}

/// What a chosen profile has, read and ready to be planned.
#[derive(Clone, Debug, Default)]
pub struct Read {
    /// Each Chromium, Firefox or Zen profile's bookmarks, with source metadata.
    pub bookmarks: Vec<SourceBookmarks>,
    /// All chosen non-Arc source profiles (used to plan Spaces even when
    /// bookmarks are unchecked or empty, e.g. cookies-only into new-space).
    pub source_spaces: Vec<(String, String)>,
    /// Arc's sidebar, cut down to the profiles chosen.
    pub arc: Option<arc::Sidebar>,
    /// Arc's profile names, by folder.
    pub arc_names: HashMap<String, String>,
    /// Profile folders with cookies to import.
    pub cookies: Vec<CookiesFrom>,
    /// Profile folders with a history to copy.
    pub history: Vec<HistoryFrom>,
    /// Web Store ids, each once.
    pub extensions: Vec<String>,
    pub warnings: Vec<String>,
}

/// A profile whose history is to be copied.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryFrom {
    pub source_id: String,
    pub dir: PathBuf,
    /// What to call it in warnings.
    pub label: String,
    /// For Arc, the Arc profile it is, whose Orbit profile the plan says.
    pub arc: Option<arc::ArcProfile>,
    /// Firefox or Zen, laid out otherwise.
    pub firefox: bool,
}

/// Reads what was chosen. Slow on a big profile, so keep it off the main
/// thread. Ids that are not among `sources` (the page sent something stale)
/// are a warning.
pub fn read_chosen(sources: &[Source], choice: &Choice) -> Read {
    let mut read = Read::default();
    let chosen: Vec<&Source> = choice
        .sources
        .iter()
        .filter_map(|id| {
            let found = sources.iter().find(|source| source.id == *id);
            if found.is_none() {
                read.warnings
                    .push("A browser profile that was picked is no longer there.".into());
            }
            if let Some(src) = found.filter(|s| s.permission_denied) {
                read.warnings.push(format!(
                    "macOS blocked reading {}. Grant Full Disk Access to {} in System Settings › Privacy & Security, then rescan.",
                    src.browser.name,
                    orbit_core::brand::NAME
                ));
                return None;
            }
            // Safari has no folder to read: it comes from its export, by its
            // own request.
            found.filter(|source| !source.is_guided())
        })
        .collect();
    let alone = |source: &Source| {
        sources
            .iter()
            .filter(|other| other.browser == source.browser)
            .count()
            == 1
    };
    let mut arc_profiles = Vec::new();
    for source in &chosen {
        let label = source.label(alone(source));
        let arc_profile = source.browser.is_arc.then(|| {
            arc::ArcProfile::from_dir(source.id.split_once(':').map_or("Default", |(_, dir)| dir))
        });
        if !source.browser.is_arc {
            read.source_spaces.push((source.id.clone(), label.clone()));
        } else if choice.bookmarks || choice.cookies || choice.history {
            if let Some(profile) = arc_profile.clone() {
                if !arc_profiles.contains(&profile) {
                    arc_profiles.push(profile);
                }
            }
        }
        if choice.cookies && source.cookies {
            read.cookies.push(CookiesFrom {
                source_id: source.id.clone(),
                dir: source.dir.clone(),
                label: label.clone(),
                browser_name: source.browser.name,
                keychain: source.browser.keychain_item(),
                arc: arc_profile.clone(),
                firefox: source.browser.is_firefox,
            });
        }
        if choice.bookmarks && !source.browser.is_arc {
            let res = if source.browser.is_firefox {
                firefox::read_profile(&source.dir).map(|r| r.map(|(found, _)| found))
            } else {
                bookmarks::read_profile(&source.dir)
            };
            match res {
                Some(Ok(found)) => {
                    read.warnings.extend(found.warnings);
                    if !found.items.is_empty() {
                        read.bookmarks.push(SourceBookmarks {
                            source_id: source.id.clone(),
                            space_name: label.clone(),
                            folder_name: bookmarks::folder_name(&label),
                            items: found.items,
                        });
                    }
                }
                Some(Err(error)) => read.warnings.push(format!("{label}: {error}.")),
                None => {}
            }
        }
        if choice.history && source.history {
            read.history.push(HistoryFrom {
                source_id: source.id.clone(),
                dir: source.dir.clone(),
                label: label.clone(),
                arc: arc_profile,
                firefox: source.browser.is_firefox,
            });
        }
        // Firefox's add-ons are not Chrome extensions: nothing to bring.
        if choice.extensions && !source.browser.is_firefox {
            let found = extensions::read_profile(&source.dir);
            for id in found.ids {
                if !read.extensions.contains(&id) {
                    read.extensions.push(id);
                }
            }
            read.warnings.extend(
                found
                    .skipped
                    .into_iter()
                    .map(|note| format!("{label}: {note}")),
            );
        }
    }
    if !arc_profiles.is_empty() {
        let arc = chosen
            .iter()
            .find(|source| source.browser.is_arc)
            .and_then(|source| source.dir.parent().map(Path::to_path_buf));
        if let Some(user_data) = arc {
            read.arc_names = read_small(&user_data.join("Local State"))
                .map(|text| profile_names(&text))
                .unwrap_or_default();
            let fallback_space = |profile: &arc::ArcProfile| arc::ArcSpace {
                id: format!("arc-profile:{}", profile.dir()),
                title: read
                    .arc_names
                    .get(profile.dir())
                    .cloned()
                    .unwrap_or_else(|| profile.dir().to_string()),
                icon: "world".into(),
                profile: profile.clone(),
                items: Vec::new(),
            };
            match arc::read_sidebar(&user_data) {
                Ok(sidebar) => {
                    let mut sidebar = sidebar.only(&arc_profiles);
                    if !choice.bookmarks {
                        for space in &mut sidebar.spaces {
                            space.items.clear();
                        }
                        sidebar.favorites.clear();
                        sidebar.warnings.clear();
                        for profile in &arc_profiles {
                            if !sidebar.spaces.iter().any(|s| s.profile == *profile) {
                                sidebar.spaces.push(fallback_space(profile));
                            }
                        }
                    }
                    read.arc = Some(sidebar);
                }
                Err(error) => {
                    if choice.bookmarks {
                        read.warnings.push(format!("{error}."));
                    } else {
                        read.arc = Some(arc::Sidebar {
                            spaces: arc_profiles.iter().map(fallback_space).collect(),
                            favorites: Vec::new(),
                            warnings: Vec::new(),
                        });
                    }
                }
            }
        }
    }
    read
}

#[cfg(test)]
mod tests;
