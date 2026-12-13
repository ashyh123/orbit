//! The settings someone chooses on `sedna://settings`, kept as JSON next to the
//! browser profile.
//!
//! Reading never fails: anything missing or unusable in the file becomes its
//! default, one setting at a time. Changes come from a page, so
//! [`Settings::with_change`] checks each one as if it were hostile, whoever
//! sent it.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    i18n::UiLanguage,
    routes::{routes_from, routes_json, LinkRoute},
    url::{is_search_template, Keyword, SearchEngine},
};

/// How long a Today tab may wait to be archived, in hours.
const TODAY_ARCHIVE_CHOICES: &[u64] = &[12, 24, 24 * 7, 24 * 30];
const DEFAULT_TODAY_ARCHIVE: u64 = 12;
/// How long a tab may sit idle before it sleeps, in minutes.
const TAB_SLEEP_CHOICES: &[u64] = &[15, 30, 60, 120, 360];
/// Long enough that a tab someone comes back to within a working session is
/// still loaded; memory pressure unloads sooner when it has to.
const DEFAULT_TAB_SLEEP: u64 = 120;
/// How long a Space may go unused, with no agent at work in it, before all
/// its tabs sleep, in minutes.
const SPACE_SLEEP_CHOICES: &[u64] = &[5, 10, 15, 30, 60];
const DEFAULT_SPACE_SLEEP: u64 = 10;
const MAX_KEYWORDS: usize = 64;
const MAX_LANGUAGES: usize = 8;
const MAX_ADBLOCK_ALLOWLIST: usize = 512;
const MAX_NAME: usize = 64;
const MAX_TEMPLATE: usize = 2048;
/// The engine id that means the user's own.
const CUSTOM_ENGINE: &str = "custom";
/// The schema version of `settings.json` this build writes. See
/// [`crate::prefs::write_versioned`] for a file from a newer one.
const VERSION: u64 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSecurityMode {
    /// Confirms risky actions on sensitive sites and refuses blocked ones.
    Balanced,
    Strict,
    /// The default: agents may do whatever the person can, as `AGENTS.md`
    /// says. The person can choose a tighter mode in Settings.
    #[default]
    Unrestricted,
}

impl AgentSecurityMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Strict => "strict",
            Self::Unrestricted => "unrestricted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "balanced" => Some(Self::Balanced),
            "strict" => Some(Self::Strict),
            "unrestricted" => Some(Self::Unrestricted),
            _ => None,
        }
    }
}

/// Where browser tabs live: vertical sidebar (default) or horizontal top strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabBarLayout {
    #[default]
    Sidebar,
    Top,
}

impl TabBarLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Top => "top",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "sidebar" => Some(Self::Sidebar),
            "top" => Some(Self::Top),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundMaterial {
    #[default]
    Solid,
    Glass,
}

impl BackgroundMaterial {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Glass => "glass",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "solid" => Some(Self::Solid),
            "glass" => Some(Self::Glass),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackgroundTintPreset {
    pub id: &'static str,
    pub name_zh: &'static str,
    pub name_en: &'static str,
    pub hue: f32,
    pub saturation: f32,
    pub swatch_dark: &'static str,
    pub swatch_light: &'static str,
    pub tip_zh: &'static str,
    pub tip_en: &'static str,
}

pub const DEFAULT_BACKGROUND_TINT: &str = "graphite";
pub const DEFAULT_BACKGROUND_TINT_STRENGTH: u8 = 45;

pub const BACKGROUND_TINTS: &[BackgroundTintPreset] = &[
    BackgroundTintPreset {
        id: "graphite",
        name_zh: "炭灰",
        name_en: "Graphite",
        hue: 232.0,
        saturation: 0.06,
        swatch_dark: "#26282e",
        swatch_light: "#e5e7eb",
        tip_zh: "中性零色偏，最百搭",
        tip_en: "Neutral & versatile",
    },
    BackgroundTintPreset {
        id: "espresso",
        name_zh: "暖棕",
        name_en: "Espresso",
        hue: 28.0,
        saturation: 0.36,
        swatch_dark: "#3b2c22",
        swatch_light: "#efe6de",
        tip_zh: "搭配暖色桌面壁纸最柔和",
        tip_en: "Pairs well with warm wallpapers",
    },
    BackgroundTintPreset {
        id: "indigo",
        name_zh: "暮靛",
        name_en: "Indigo",
        hue: 228.0,
        saturation: 0.56,
        swatch_dark: "#242c47",
        swatch_light: "#e2e7f7",
        tip_zh: "冷静专注，适合开发与阅读",
        tip_en: "Calm focus for coding & reading",
    },
    BackgroundTintPreset {
        id: "forest",
        name_zh: "深苔",
        name_en: "Forest",
        hue: 146.0,
        saturation: 0.42,
        swatch_dark: "#1f3328",
        swatch_light: "#e1efe6",
        tip_zh: "低疲劳自然绿，柔和护眼",
        tip_en: "Soft natural green, easy on eyes",
    },
    BackgroundTintPreset {
        id: "violet",
        name_zh: "柔紫",
        name_en: "Violet",
        hue: 268.0,
        saturation: 0.48,
        swatch_dark: "#312445",
        swatch_light: "#ece4f7",
        tip_zh: "轻氛围感，适合创意工作区",
        tip_en: "Subtle creative atmosphere",
    },
    BackgroundTintPreset {
        id: "rose",
        name_zh: "微玫",
        name_en: "Rose",
        hue: 342.0,
        saturation: 0.46,
        swatch_dark: "#422430",
        swatch_light: "#f6e4ea",
        tip_zh: "温和暖粉，提亮沉闷桌面",
        tip_en: "Gentle warm rose accent",
    },
];

pub fn find_background_tint(id: &str) -> Option<&'static BackgroundTintPreset> {
    BACKGROUND_TINTS.iter().find(|preset| preset.id == id)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Settings {
    /// A built-in engine's id, or `custom`.
    pub search_engine: String,
    pub custom_engine_name: String,
    pub custom_engine_template: String,
    /// Whether what is typed in the command bar goes to the engine for
    /// suggestions.
    pub suggestions: bool,
    pub keywords: Vec<Keyword>,
    /// `None` means `~/Downloads`.
    pub downloads_dir: Option<PathBuf>,
    /// Language tags like `en-US`, most preferred first. Empty leaves it to
    /// Chromium.
    pub languages: Vec<String>,
    pub block_third_party_cookies: bool,
    pub do_not_track: bool,
    /// Whether the built-in network adblocker is enabled by default.
    pub adblock: bool,
    /// Normalized hostnames where adblock is paused.
    pub adblock_allowlist: Vec<String>,
    /// Hours until an idle Today tab is archived. `None` keeps them.
    pub today_archive_hours: Option<u64>,
    /// Minutes until an idle tab sleeps. `None` keeps them awake.
    pub tab_sleep_minutes: Option<u64>,
    /// Minutes until every tab of an agent's Space nobody is in sleeps (see
    /// `crate::browser::idle`). `None` leaves it to `tab_sleep_minutes`.
    pub space_sleep_minutes: Option<u64>,
    /// Whether a video being watched floats when its tab is left.
    pub float_videos: bool,
    /// Whether agents outside Orbit may use it: Orbit then listens on its
    /// agent socket (see `crate::agent`). On by default; kept local to this
    /// Mac across sync via [`Settings::keep_experimental`].
    pub agents: bool,
    /// Whether agents run silently in the background without stealing focus,
    /// switching spaces/tabs, or raising windows.
    pub agents_quiet: bool,
    /// Security mode governing what pages and actions agents may perform.
    /// Kept local to this Mac across sync via [`Settings::keep_experimental`].
    pub agent_security_mode: AgentSecurityMode,
    /// Whether agents may access private windows.
    /// Kept local to this Mac across sync via [`Settings::keep_experimental`].
    pub agent_allow_private_windows: bool,
    /// Normalized lowercase domains blocked from agent access.
    /// Kept local to this Mac across sync via [`Settings::keep_experimental`].
    pub agent_blocked_domains: Vec<String>,
    /// Normalized lowercase domains requiring confirmation before agent access.
    /// Kept local to this Mac across sync via [`Settings::keep_experimental`].
    pub agent_confirm_domains: Vec<String>,
    /// Sites whose links from other apps open in a space of their own.
    pub link_routes: Vec<LinkRoute>,
    /// Whether links opened in a new tab inside a page also follow `link_routes`.
    pub route_in_app_links: bool,
    /// The welcome page has been shown.
    pub onboarded: bool,
    /// Which of [`crate::app_icon::ICONS`] the Dock shows.
    pub app_icon: String,
    /// Interface language (`zh-CN` default, or `en`).
    pub ui_language: UiLanguage,
    /// Tab bar placement: vertical sidebar (default) or horizontal top strip.
    pub tab_bar_layout: TabBarLayout,
    /// Whether anonymous usage counts may be sent (see `telemetry`). `None`
    /// until the person has answered, and nothing is sent until then.
    pub usage_counts: Option<bool>,
    /// Window backdrop material (`solid` or `glass`).
    pub background_material: BackgroundMaterial,
    /// Curated background tint preset id.
    pub background_tint: String,
    /// Tint strength percentage (`0..=100`).
    pub background_tint_strength: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search_engine: "bing".into(),
            custom_engine_name: String::new(),
            custom_engine_template: String::new(),
            suggestions: true,
            keywords: vec![Keyword {
                keyword: "gh".into(),
                name: "GitHub".into(),
                template: "https://github.com/search?q=%s".into(),
            }],
            downloads_dir: None,
            languages: Vec::new(),
            block_third_party_cookies: false,
            do_not_track: false,
            adblock: true,
            adblock_allowlist: Vec::new(),
            today_archive_hours: Some(DEFAULT_TODAY_ARCHIVE),
            tab_sleep_minutes: Some(DEFAULT_TAB_SLEEP),
            space_sleep_minutes: Some(DEFAULT_SPACE_SLEEP),
            float_videos: true,
            agents: true,
            agents_quiet: true,
            agent_security_mode: AgentSecurityMode::Unrestricted,
            agent_allow_private_windows: false,
            agent_blocked_domains: Vec::new(),
            agent_confirm_domains: Vec::new(),
            link_routes: Vec::new(),
            route_in_app_links: false,
            onboarded: false,
            app_icon: crate::app_icon::DEFAULT.into(),
            ui_language: UiLanguage::ZhCn,
            tab_bar_layout: TabBarLayout::default(),
            usage_counts: None,
            background_material: BackgroundMaterial::Solid,
            background_tint: DEFAULT_BACKGROUND_TINT.into(),
            background_tint_strength: DEFAULT_BACKGROUND_TINT_STRENGTH,
        }
    }
}

/// A language tag, roughly: it ends up on Chromium's command line.
fn is_language_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let first = parts.next().unwrap_or_default();
    (2..=3).contains(&first.len())
        && first.bytes().all(|byte| byte.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

/// A keyword is one word, so it can be told from what it searches for.
fn keyword_from(value: &Value) -> Option<Keyword> {
    let text = |key: &str| value.get(key)?.as_str().map(str::trim);
    let keyword = text("keyword")?;
    let name = text("name")?;
    let template = text("template")?;
    let usable = !keyword.is_empty()
        && keyword.len() <= MAX_NAME
        && !keyword.contains(char::is_whitespace)
        && !name.is_empty()
        && name.len() <= MAX_NAME
        && template.len() <= MAX_TEMPLATE
        && is_search_template(template);
    usable.then(|| Keyword {
        keyword: keyword.to_string(),
        name: name.to_string(),
        template: template.to_string(),
    })
}

fn keywords_from(value: &Value) -> Option<Vec<Keyword>> {
    let list = value.as_array().filter(|list| list.len() <= MAX_KEYWORDS)?;
    list.iter().map(keyword_from).collect()
}

fn languages_from(value: &Value) -> Option<Vec<String>> {
    let list = value
        .as_array()
        .filter(|list| list.len() <= MAX_LANGUAGES)?;
    list.iter()
        .map(|tag| tag.as_str().filter(|tag| is_language_tag(tag)))
        .map(|tag| tag.map(str::to_string))
        .collect()
}

fn normalize_allowlist(hosts: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut normalized: Vec<String> = hosts
        .into_iter()
        .filter_map(|host| gpui_cef::normalize_adblock_host(&host))
        .collect();
    normalized.sort();
    normalized.dedup();
    normalized.truncate(MAX_ADBLOCK_ALLOWLIST);
    normalized
}

fn allowlist_from(value: &Value) -> Option<Vec<String>> {
    let list = value
        .as_array()
        .filter(|list| list.len() <= MAX_ADBLOCK_ALLOWLIST)?;
    let raw: Option<Vec<String>> = list
        .iter()
        .map(|item| item.as_str().and_then(gpui_cef::normalize_adblock_host))
        .collect();
    raw.map(normalize_allowlist)
}

/// A choice from a short list, or null for never. `None` when it is neither.
fn choice_from(value: &Value, choices: &[u64]) -> Option<Option<u64>> {
    match value {
        Value::Null => Some(None),
        value => value
            .as_u64()
            .filter(|choice| choices.contains(choice))
            .map(Some),
    }
}

fn is_engine(id: &str) -> bool {
    id == CUSTOM_ENGINE || SearchEngine::built_in(id).is_some()
}

fn normalize_domains<'a>(items: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let domain = item.trim().to_ascii_lowercase();
        if !domain.is_empty() && !out.contains(&domain) {
            out.push(domain);
        }
    }
    out
}

fn domain_list_from(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Array(items) => {
            let strs: Option<Vec<&str>> = items.iter().map(|v| v.as_str()).collect();
            strs.map(|s| normalize_domains(s.into_iter()))
        }
        Value::String(s) => Some(normalize_domains(s.split([',', '\n', '\r']))),
        _ => None,
    }
}

impl Settings {
    /// Settings from a parsed file. What is missing or unusable is its default.
    pub fn from_json(value: &Value) -> Self {
        let mut settings = Self::default();
        let boolean = |key: &str, fallback: bool| value[key].as_bool().unwrap_or(fallback);
        if let Some(engine) = value["search_engine"].as_str().filter(|id| is_engine(id)) {
            settings.search_engine = engine.to_string();
        }
        let custom = (
            value["custom_engine_name"].as_str().unwrap_or_default(),
            value["custom_engine_template"].as_str().unwrap_or_default(),
        );
        if is_search_template(custom.1) {
            settings.custom_engine_name = custom.0.to_string();
            settings.custom_engine_template = custom.1.to_string();
        } else if settings.search_engine == CUSTOM_ENGINE {
            settings.search_engine = Self::default().search_engine;
        }
        settings.suggestions = boolean("suggestions", settings.suggestions);
        if let Some(keywords) = keywords_from(&value["keywords"]) {
            settings.keywords = keywords;
        }
        settings.downloads_dir = value["downloads_dir"]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        if let Some(languages) = languages_from(&value["languages"]) {
            settings.languages = languages;
        }
        settings.block_third_party_cookies = boolean(
            "block_third_party_cookies",
            settings.block_third_party_cookies,
        );
        settings.do_not_track = boolean("do_not_track", settings.do_not_track);
        settings.adblock = boolean("adblock", settings.adblock);
        if let Some(list) = value["adblock_allowlist"].as_array() {
            settings.adblock_allowlist = normalize_allowlist(
                list.iter()
                    .filter_map(|item| item.as_str().map(str::to_string)),
            );
        }
        if value.get("today_archive_hours").is_some() {
            if let Some(hours) = choice_from(&value["today_archive_hours"], TODAY_ARCHIVE_CHOICES) {
                settings.today_archive_hours = hours;
            }
        }
        if value.get("tab_sleep_minutes").is_some() {
            if let Some(minutes) = choice_from(&value["tab_sleep_minutes"], TAB_SLEEP_CHOICES) {
                settings.tab_sleep_minutes = minutes;
            }
        }
        if value.get("space_sleep_minutes").is_some() {
            if let Some(minutes) = choice_from(&value["space_sleep_minutes"], SPACE_SLEEP_CHOICES) {
                settings.space_sleep_minutes = minutes;
            }
        }
        settings.float_videos = boolean("float_videos", settings.float_videos);
        settings.agents = boolean("agents", settings.agents);
        settings.agents_quiet = boolean("agents_quiet", settings.agents_quiet);
        if let Some(mode) = value["agent_security_mode"]
            .as_str()
            .and_then(AgentSecurityMode::parse)
        {
            settings.agent_security_mode = mode;
        }
        settings.agent_allow_private_windows = boolean(
            "agent_allow_private_windows",
            settings.agent_allow_private_windows,
        );
        if let Some(domains) = domain_list_from(&value["agent_blocked_domains"]) {
            settings.agent_blocked_domains = domains;
        }
        if let Some(domains) = domain_list_from(&value["agent_confirm_domains"]) {
            settings.agent_confirm_domains = domains;
        }
        if let Some(routes) = routes_from(&value["link_routes"]) {
            settings.link_routes = routes;
        }
        settings.route_in_app_links = boolean("route_in_app_links", settings.route_in_app_links);
        settings.onboarded = boolean("onboarded", settings.onboarded);
        if let Some(icon) = value["app_icon"].as_str().and_then(crate::app_icon::find) {
            settings.app_icon = icon.id.to_string();
        }
        if let Some(lang) = value["ui_language"].as_str().and_then(UiLanguage::parse) {
            settings.ui_language = lang;
        }
        if let Some(layout) = value["tab_bar_layout"]
            .as_str()
            .and_then(TabBarLayout::parse)
        {
            settings.tab_bar_layout = layout;
        }
        settings.usage_counts = value["usage_counts"].as_bool();
        if let Some(material) = value["background_material"]
            .as_str()
            .and_then(BackgroundMaterial::parse)
        {
            settings.background_material = material;
        }
        if let Some(tint) = value["background_tint"]
            .as_str()
            .and_then(find_background_tint)
        {
            settings.background_tint = tint.id.to_string();
        }
        if let Some(strength) = value["background_tint_strength"]
            .as_u64()
            .filter(|&v| v <= 100)
        {
            settings.background_tint_strength = strength as u8;
        }
        settings
    }

    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        let contract_fields = json!({
            "suggestions": self.suggestions,
            "onboarded": self.onboarded,
            "ui_language": self.ui_language.code(),
            "tab_bar_layout": self.tab_bar_layout.as_str(),
            "background_material": self.background_material.as_str(),
            "link_routes": routes_json(&self.link_routes),
        });
        if let (Some(dst), Some(src)) = (obj.as_object_mut(), contract_fields.as_object()) {
            dst.extend(src.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        obj
    }

    /// These settings with one change a page asked for, if it is a change a
    /// page may make. The downloads folder is not: only the folder picker
    /// sets that, so no page ever names a path.
    pub fn with_change(&self, key: &str, value: &Value) -> Result<Self, String> {
        let invalid = || format!("{key} cannot be that");
        let flag = || value.as_bool().ok_or_else(invalid);
        let mut next = self.clone();
        match key {
            "search_engine" => {
                let id = value
                    .as_str()
                    .filter(|id| is_engine(id))
                    .ok_or_else(invalid)?;
                if id == CUSTOM_ENGINE && self.custom_engine_template.is_empty() {
                    return Err("Add a custom engine's address first".into());
                }
                next.search_engine = id.to_string();
            }
            "custom_engine" => {
                let text = |key: &str| value[key].as_str().map(str::trim);
                let name = text("name").unwrap_or_default();
                let template = text("template").unwrap_or_default();
                if name.is_empty()
                    || name.len() > MAX_NAME
                    || template.len() > MAX_TEMPLATE
                    || !is_search_template(template)
                {
                    return Err("The address needs to be a web address with %s in it".into());
                }
                next.custom_engine_name = name.to_string();
                next.custom_engine_template = template.to_string();
                next.search_engine = CUSTOM_ENGINE.to_string();
            }
            "suggestions" => next.suggestions = flag()?,
            "keywords" => {
                next.keywords = keywords_from(value)
                    .ok_or("A keyword is one word, and its address needs %s in it")?;
            }
            "languages" => {
                next.languages = languages_from(value)
                    .ok_or("Languages are tags like en-US, separated by commas")?;
            }
            "block_third_party_cookies" => next.block_third_party_cookies = flag()?,
            "do_not_track" => next.do_not_track = flag()?,
            "adblock" => next.adblock = flag()?,
            "adblock_allowlist" => {
                next.adblock_allowlist = allowlist_from(value)
                    .ok_or("Allowlisted sites must be hostnames like example.com")?;
            }
            "today_archive_hours" => {
                next.today_archive_hours =
                    choice_from(value, TODAY_ARCHIVE_CHOICES).ok_or_else(invalid)?;
            }
            "tab_sleep_minutes" => {
                next.tab_sleep_minutes =
                    choice_from(value, TAB_SLEEP_CHOICES).ok_or_else(invalid)?;
            }
            "space_sleep_minutes" => {
                next.space_sleep_minutes =
                    choice_from(value, SPACE_SLEEP_CHOICES).ok_or_else(invalid)?;
            }
            "float_videos" => next.float_videos = flag()?,
            "agents" => next.agents = flag()?,
            "agents_quiet" => next.agents_quiet = flag()?,
            "agent_security_mode" => {
                next.agent_security_mode = value
                    .as_str()
                    .and_then(AgentSecurityMode::parse)
                    .ok_or_else(invalid)?;
            }
            "agent_allow_private_windows" => next.agent_allow_private_windows = flag()?,
            "agent_blocked_domains" => {
                next.agent_blocked_domains = domain_list_from(value).ok_or_else(invalid)?;
            }
            "agent_confirm_domains" => {
                next.agent_confirm_domains = domain_list_from(value).ok_or_else(invalid)?;
            }
            "usage_counts" => next.usage_counts = Some(flag()?),
            "app_icon" => {
                let icon = value.as_str().and_then(crate::app_icon::find);
                next.app_icon = icon.ok_or_else(invalid)?.id.to_string();
            }
            "ui_language" => {
                next.ui_language = value
                    .as_str()
                    .and_then(UiLanguage::parse)
                    .ok_or_else(invalid)?;
            }
            "tab_bar_layout" => {
                next.tab_bar_layout = value
                    .as_str()
                    .and_then(TabBarLayout::parse)
                    .ok_or_else(invalid)?;
            }
            "link_routes" => {
                next.link_routes = routes_from(value)
                    .ok_or("A site is an address like github.com or github.com/acme")?;
            }
            "route_in_app_links" => next.route_in_app_links = flag()?,
            "background_material" => {
                next.background_material = value
                    .as_str()
                    .and_then(BackgroundMaterial::parse)
                    .ok_or_else(invalid)?;
            }
            "background_tint" => {
                let preset = value
                    .as_str()
                    .and_then(find_background_tint)
                    .ok_or_else(invalid)?;
                next.background_tint = preset.id.to_string();
            }
            "background_tint_strength" => {
                let strength = value.as_u64().filter(|&v| v <= 100).ok_or_else(invalid)?;
                next.background_tint_strength = strength as u8;
            }
            "reset_appearance" => {
                next.tab_bar_layout = TabBarLayout::Sidebar;
                next.background_material = BackgroundMaterial::Solid;
                next.background_tint = DEFAULT_BACKGROUND_TINT.into();
                next.background_tint_strength = DEFAULT_BACKGROUND_TINT_STRENGTH;
            }
            _ => return Err(format!("There is no setting called {key}")),
        }
        Ok(next)
    }

    /// Puts back every experimental switch as `here` has it. Something
    /// experimental is turned on by the person on this Mac, never by a file
    /// from somewhere else.
    pub fn keep_experimental(&mut self, here: &Settings) {
        self.agents = here.agents;
        self.agent_security_mode = here.agent_security_mode;
        self.agent_allow_private_windows = here.agent_allow_private_windows;
        self.agent_blocked_domains = here.agent_blocked_domains.clone();
        self.agent_confirm_domains = here.agent_confirm_domains.clone();
    }

    /// The engine searches go to.
    pub fn engine(&self) -> SearchEngine {
        SearchEngine::built_in(&self.search_engine).unwrap_or_else(|| {
            SearchEngine::custom(&self.custom_engine_name, &self.custom_engine_template)
        })
    }
}

/// What the Settings page can offer that is not itself a setting.
pub fn choices() -> Value {
    let engines: Vec<_> = SearchEngine::built_in_names()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect();
    let icons: Vec<_> = crate::app_icon::ICONS
        .iter()
        .map(|icon| {
            json!({
                "id": icon.id,
                "name": icon.name,
                "file": crate::app_icon::page_file(icon.id),
            })
        })
        .collect();
    let background_tints: Vec<_> = BACKGROUND_TINTS
        .iter()
        .map(|preset| {
            json!({
                "id": preset.id,
                "name_zh": preset.name_zh,
                "name_en": preset.name_en,
                "swatch_dark": preset.swatch_dark,
                "swatch_light": preset.swatch_light,
                "tip_zh": preset.tip_zh,
                "tip_en": preset.tip_en,
            })
        })
        .collect();
    json!({
        "engines": engines,
        "app_icons": icons,
        "uiLanguages": [
            { "id": "zh-CN", "name": "简体中文" },
            { "id": "en", "name": "English" }
        ],
        "today_archive_hours": TODAY_ARCHIVE_CHOICES,
        "tab_sleep_minutes": TAB_SLEEP_CHOICES,
        "space_sleep_minutes": SPACE_SLEEP_CHOICES,
        "background_tints": background_tints,
    })
}

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("settings.json"))
}

/// Reads settings from a file, through the same loader as the rest of the
/// profile: a damaged file is moved aside and its last good copy put back,
/// so one bad write does not reset every setting and bring the welcome page
/// back. Only with no good copy at all does this give the defaults.
pub fn read_from(path: &Path) -> Settings {
    let file = crate::prefs::load_object(path).into_map();
    if crate::prefs::version_of(&file) > VERSION {
        log::warn!("the settings file is from a newer version; using what can be read");
    }
    Settings::from_json(&Value::Object(file))
}

/// Saves settings into the file, over what it had for each, and leaves the
/// keys this build does not know as they were: a newer build's settings
/// survive this one saving its own.
pub fn write_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = crate::prefs::load_object(path).into_map();
    if let Value::Object(known) = settings.to_json() {
        file.extend(known);
    }
    crate::prefs::write_versioned(path, file, VERSION)
}

static CURRENT: RwLock<Option<Arc<Settings>>> = RwLock::new(None);

/// The settings in force. The first call reads the file; after that this is
/// cheap enough to call anywhere.
pub fn current() -> Arc<Settings> {
    if let Some(settings) = CURRENT.read().ok().and_then(|current| current.clone()) {
        return settings;
    }
    let settings = Arc::new(path().map_or_else(Settings::default, |path| read_from(&path)));
    crate::i18n::set(settings.ui_language);
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(settings.clone());
    }
    settings
}

/// Puts settings in force and saves them.
pub fn set(settings: Settings) {
    crate::i18n::set(settings.ui_language);
    gpui_cef::set_adblock_allowlist(settings.adblock_allowlist.iter().cloned());
    if let Some(path) = path() {
        if let Err(error) = write_to(&path, &settings) {
            log::warn!("could not save settings: {error}");
        }
    }
    if let Ok(mut current) = CURRENT.write() {
        *current = Some(Arc::new(settings));
    }
}

/// Toggles `url_or_host` in the persistent adblock allowlist and syncs it to
/// `gpui_cef`. Returns `(normalized_host, now_paused)`.
pub fn toggle_adblock_site(url_or_host: &str) -> Option<(String, bool)> {
    let host = gpui_cef::normalize_adblock_host(url_or_host)?;
    let mut next = (*current()).clone();
    let paused = if let Some(pos) = next.adblock_allowlist.iter().position(|h| h == &host) {
        next.adblock_allowlist.remove(pos);
        false
    } else {
        if next.adblock_allowlist.len() >= MAX_ADBLOCK_ALLOWLIST {
            return None;
        }
        next.adblock_allowlist.push(host.clone());
        next.adblock_allowlist.sort();
        next.adblock_allowlist.dedup();
        true
    };
    set(next);
    Some((host, paused))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_broken_file_gives_the_defaults() {
        let dir = std::env::temp_dir().join(format!("orbit-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_from(&dir.join("none.json")), Settings::default());
        let broken = dir.join("broken.json");
        std::fs::write(&broken, "{ not json").unwrap();
        assert_eq!(read_from(&broken), Settings::default());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_broken_file_comes_back_from_its_last_good_copy() {
        let dir = std::env::temp_dir().join(format!("orbit-settings-bak-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut settings = Settings::default();
        settings.suggestions = !settings.suggestions;
        // Two saves, so the first is kept as the last good copy.
        write_to(&path, &settings).unwrap();
        write_to(&path, &settings).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(read_from(&path), settings);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn settings_come_back_from_their_file_unchanged() {
        let dir = std::env::temp_dir().join(format!("orbit-settings-rt-{}", std::process::id()));
        let path = dir.join("settings.json");
        let settings = Settings {
            search_engine: "custom".into(),
            custom_engine_name: "Mine".into(),
            custom_engine_template: "https://example.com/?q=%s".into(),
            suggestions: false,
            keywords: Vec::new(),
            downloads_dir: Some(std::env::temp_dir().join("orbit-downloads-test")),
            languages: vec!["sv-SE".into(), "en".into()],
            block_third_party_cookies: true,
            do_not_track: true,
            adblock: true,
            adblock_allowlist: vec!["example.com".into()],
            today_archive_hours: None,
            tab_sleep_minutes: Some(60),
            space_sleep_minutes: Some(30),
            float_videos: false,
            agents: true,
            agents_quiet: false,
            agent_security_mode: AgentSecurityMode::Strict,
            agent_allow_private_windows: true,
            agent_blocked_domains: vec!["bank.example".into()],
            agent_confirm_domains: vec!["github.com".into()],
            link_routes: vec![LinkRoute {
                site: "github.com/acme".into(),
                space: 1_730_000_000_000,
            }],
            route_in_app_links: true,
            onboarded: true,
            app_icon: "cyber".into(),
            ui_language: UiLanguage::En,
            tab_bar_layout: TabBarLayout::Top,
            usage_counts: Some(false),
            background_material: BackgroundMaterial::Glass,
            background_tint: "indigo".into(),
            background_tint_strength: 65,
        };
        write_to(&path, &settings).unwrap();
        assert_eq!(read_from(&path), settings);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn usage_counts_stay_unanswered_until_answered() {
        assert_eq!(Settings::from_json(&json!({})).usage_counts, None);
        let answered = Settings::default()
            .with_change("usage_counts", &json!(false))
            .unwrap();
        assert_eq!(answered.usage_counts, Some(false));
        assert!(Settings::default()
            .with_change("usage_counts", &json!("yes"))
            .is_err());
    }

    #[test]
    fn a_save_keeps_settings_this_build_does_not_know() {
        let dir =
            std::env::temp_dir().join(format!("orbit-settings-unknown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"suggestions":true,"sidebar_side":"right"}"#).unwrap();
        // A file from before versions reads as it always did.
        assert_eq!(read_from(&path), Settings::default());
        let mut settings = read_from(&path);
        settings.suggestions = false;
        write_to(&path, &settings).unwrap();
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["version"], VERSION);
        assert_eq!(file["sidebar_side"], "right");
        assert_eq!(read_from(&path), settings);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_newer_settings_file_is_not_lost_to_a_save() {
        let dir = std::env::temp_dir().join(format!("orbit-settings-newer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let newer = r#"{"version":2,"do_not_track":true,"engine":{"id":"duckduckgo"}}"#;
        std::fs::write(&path, newer).unwrap();
        let settings = read_from(&path);
        assert!(settings.do_not_track);
        write_to(&path, &settings).unwrap();
        let aside = dir.join("settings.json.v2");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), newer);
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["engine"]["id"], "duckduckgo");
        assert_eq!(file["version"], VERSION);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn one_bad_setting_does_not_cost_the_others() {
        let settings = Settings::from_json(&json!({
            "search_engine": "altavista",
            "suggestions": false,
            "keywords": [{ "keyword": "a b", "name": "x", "template": "https://x/%s" }],
            "languages": ["en; rm -rf"],
            "today_archive_hours": 5,
            "tab_sleep_minutes": null,
            "space_sleep_minutes": 7,
            "downloads_dir": "relative/path",
            "link_routes": [{ "site": "not a site", "space": 1 }],
            "app_icon": "../../etc/passwd",
        }));
        let defaults = Settings::default();
        assert_eq!(settings.search_engine, defaults.search_engine);
        assert!(!settings.suggestions);
        assert_eq!(settings.keywords, defaults.keywords);
        assert_eq!(settings.languages, defaults.languages);
        assert_eq!(settings.today_archive_hours, defaults.today_archive_hours);
        assert_eq!(settings.tab_sleep_minutes, None);
        assert_eq!(settings.space_sleep_minutes, defaults.space_sleep_minutes);
        assert_eq!(settings.downloads_dir, None);
        assert_eq!(settings.link_routes, defaults.link_routes);
        assert_eq!(settings.app_icon, defaults.app_icon);
    }

    #[test]
    fn a_custom_engine_without_an_address_is_not_chosen() {
        let settings = Settings::from_json(&json!({ "search_engine": "custom" }));
        assert_eq!(settings.search_engine, "bing");
        let settings = Settings::from_json(&json!({
            "search_engine": "custom",
            "custom_engine_template": "javascript:x(%s)",
        }));
        assert_eq!(settings.search_engine, "bing");
        assert_eq!(settings.custom_engine_template, "");
    }

    #[test]
    fn removed_search_engines_fall_back_to_bing() {
        for removed in ["duckduckgo", "brave", "baidu"] {
            let settings = Settings::from_json(&json!({ "search_engine": removed }));
            assert_eq!(settings.search_engine, "bing", "{removed}");
        }
    }

    #[test]
    fn agents_default_on_and_round_trip() {
        assert!(Settings::default().agents);
        assert!(Settings::from_json(&json!({})).agents);
        let off = Settings::default()
            .with_change("agents", &json!(false))
            .unwrap();
        assert!(!off.agents);
        assert!(!Settings::from_json(&off.to_json()).agents);
    }

    #[test]
    fn agents_quiet_defaults_true_and_round_trips() {
        assert!(Settings::default().agents_quiet);
        assert!(Settings::from_json(&json!({})).agents_quiet);
        let off = Settings::default()
            .with_change("agents_quiet", &json!(false))
            .unwrap();
        assert!(!off.agents_quiet);
        assert!(!Settings::from_json(&off.to_json()).agents_quiet);
    }

    #[test]
    fn onboarded_defaults_false_and_round_trips() {
        let dir =
            std::env::temp_dir().join(format!("orbit-settings-onboarded-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        assert!(!Settings::default().onboarded);
        assert!(!Settings::from_json(&json!({})).onboarded);

        let settings = Settings {
            onboarded: true,
            ..Default::default()
        };
        write_to(&path, &settings).unwrap();
        assert!(read_from(&path).onboarded);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn agents_setting_stays_local_on_sync() {
        let agents_on = Settings::default();
        assert!(agents_on.agents);
        let agents_off = Settings::default()
            .with_change("agents", &json!(false))
            .unwrap();

        let mut from_file = agents_on.clone();
        from_file.keep_experimental(&agents_off);
        assert!(!from_file.agents);

        let mut from_file = agents_off;
        from_file.keep_experimental(&agents_on);
        assert!(from_file.agents);
    }

    #[test]
    fn a_page_can_only_make_changes_that_check_out() {
        let settings = Settings::default();
        let refused = |key: &str, value: Value| settings.with_change(key, &value).is_err();
        assert!(refused("downloads_dir", json!("/etc")));
        assert!(refused("onboarded", json!(true)));
        assert!(refused("nonsense", json!(1)));
        assert!(refused("suggestions", json!("yes")));
        assert!(refused("float_videos", json!(1)));
        assert!(refused("agents", json!("on")));
        assert!(refused("agents_quiet", json!("no")));
        assert!(refused("agents_quiet", json!(1)));
        assert!(refused("app_icon", json!("rainbow")));
        assert!(refused("app_icon", json!(3)));
        assert!(refused("search_engine", json!("altavista")));
        assert!(refused("search_engine", json!("custom")));
        assert!(refused("today_archive_hours", json!(13)));
        assert!(refused("tab_sleep_minutes", json!(-1)));
        assert!(refused("space_sleep_minutes", json!(7)));
        assert!(refused("languages", json!(["../../x"])));
        assert!(refused(
            "link_routes",
            json!([{ "site": "javascript:x", "space": 1 }])
        ));
        assert!(refused(
            "link_routes",
            json!([{ "site": "a.example", "space": "Work" }])
        ));
        assert!(refused(
            "custom_engine",
            json!({ "name": "x", "template": "javascript:alert('%s')" })
        ));
        assert!(refused(
            "keywords",
            json!([{ "keyword": "x", "name": "y", "template": "file:///%s" }])
        ));
    }

    #[test]
    fn choosing_a_custom_engine_makes_searches_go_there() {
        let settings = Settings::default()
            .with_change(
                "custom_engine",
                &json!({ "name": "Mine", "template": " https://example.com/?q=%s " }),
            )
            .unwrap();
        assert_eq!(settings.search_engine, "custom");
        assert_eq!(settings.engine().name, "Mine");
        assert_eq!(settings.engine().url("a"), "https://example.com/?q=a");
        let settings = settings
            .with_change("search_engine", &json!("google"))
            .unwrap();
        assert_eq!(settings.engine().name, "Google");
        // It stays there to go back to.
        assert!(settings
            .with_change("search_engine", &json!("custom"))
            .is_ok());
    }

    #[test]
    fn an_icon_can_be_chosen_from_the_list() {
        let settings = Settings::default()
            .with_change("app_icon", &json!("cyber"))
            .unwrap();
        assert_eq!(settings.app_icon, "cyber");
        let listed = choices()["app_icons"].as_array().unwrap().len();
        assert_eq!(listed, crate::app_icon::ICONS.len());
    }

    #[test]
    fn times_can_be_chosen_or_turned_off() {
        let settings = Settings::default()
            .with_change("today_archive_hours", &json!(24))
            .unwrap()
            .with_change("tab_sleep_minutes", &Value::Null)
            .unwrap()
            .with_change("space_sleep_minutes", &json!(5))
            .unwrap();
        assert_eq!(settings.today_archive_hours, Some(24));
        assert_eq!(settings.tab_sleep_minutes, None);
        assert_eq!(settings.space_sleep_minutes, Some(5));
        let off = settings
            .with_change("space_sleep_minutes", &Value::Null)
            .unwrap();
        assert_eq!(off.space_sleep_minutes, None);
    }

    #[test]
    fn a_site_can_be_sent_to_a_space() {
        let settings = Settings::default()
            .with_change(
                "link_routes",
                &json!([{ "site": "https://GitHub.com/acme/", "space": 7 }]),
            )
            .unwrap();
        let route = &settings.link_routes[0];
        assert_eq!((route.site.as_str(), route.space), ("github.com/acme", 7));
    }

    #[test]
    fn language_tags_are_checked() {
        for good in ["en", "sv-SE", "zh-Hant-TW"] {
            assert!(is_language_tag(good), "{good}");
        }
        for bad in ["", "e", "english", "en_US", "en--US", "en,sv", "--x"] {
            assert!(!is_language_tag(bad), "{bad}");
        }
    }

    #[test]
    fn adblock_defaults_to_true_and_toggles() {
        let defaults = Settings::default();
        assert!(defaults.adblock);

        let parsed_empty = Settings::from_json(&json!({}));
        assert!(parsed_empty.adblock);

        let disabled = defaults.with_change("adblock", &json!(false)).unwrap();
        assert!(!disabled.adblock);
        assert_eq!(disabled.to_json()["adblock"], json!(false));

        let roundtrip = Settings::from_json(&disabled.to_json());
        assert!(!roundtrip.adblock);

        assert!(defaults.with_change("adblock", &json!("yes")).is_err());
    }

    #[test]
    fn adblock_allowlist_normalizes_dedups_and_roundtrips() {
        let defaults = Settings::default();
        assert!(defaults.adblock_allowlist.is_empty());

        let updated = defaults
            .with_change(
                "adblock_allowlist",
                &json!([
                    "https://www.Example.com/page",
                    "example.com",
                    "sub.alpha.org:8080"
                ]),
            )
            .unwrap();
        assert_eq!(
            updated.adblock_allowlist,
            vec!["example.com".to_string(), "sub.alpha.org".to_string()]
        );
        let roundtrip = Settings::from_json(&updated.to_json());
        assert_eq!(roundtrip.adblock_allowlist, updated.adblock_allowlist);

        assert!(defaults
            .with_change("adblock_allowlist", &json!(["bad host"]))
            .is_err());
        assert!(defaults
            .with_change("adblock_allowlist", &json!("example.com"))
            .is_err());
    }

    #[test]
    fn route_in_app_links_defaults_false_and_roundtrips() {
        let defaults = Settings::default();
        assert!(!defaults.route_in_app_links);

        let parsed_empty = Settings::from_json(&json!({}));
        assert!(!parsed_empty.route_in_app_links);

        let enabled = defaults
            .with_change("route_in_app_links", &json!(true))
            .unwrap();
        assert!(enabled.route_in_app_links);
        assert_eq!(enabled.to_json()["route_in_app_links"], json!(true));

        let roundtrip = Settings::from_json(&enabled.to_json());
        assert!(roundtrip.route_in_app_links);

        assert!(defaults
            .with_change("route_in_app_links", &json!("yes"))
            .is_err());
    }

    #[test]
    fn ui_language_defaults_to_zh_cn_and_roundtrips() {
        let defaults = Settings::default();
        assert_eq!(defaults.ui_language, UiLanguage::ZhCn);
        assert_eq!(defaults.to_json()["ui_language"], json!("zh-CN"));

        let parsed_empty = Settings::from_json(&json!({}));
        assert_eq!(parsed_empty.ui_language, UiLanguage::ZhCn);

        let english = defaults.with_change("ui_language", &json!("en")).unwrap();
        assert_eq!(english.ui_language, UiLanguage::En);
        assert_eq!(english.to_json()["ui_language"], json!("en"));
        assert_eq!(
            Settings::from_json(&english.to_json()).ui_language,
            UiLanguage::En
        );

        let back = english.with_change("ui_language", &json!("zh-CN")).unwrap();
        assert_eq!(back.ui_language, UiLanguage::ZhCn);

        assert!(defaults.with_change("ui_language", &json!("ja")).is_err());
        assert!(defaults.with_change("ui_language", &json!(123)).is_err());
    }

    #[test]
    fn agent_security_defaults_roundtrip_and_normalize() {
        let defaults = Settings::default();
        assert_eq!(
            defaults.agent_security_mode,
            AgentSecurityMode::Unrestricted
        );
        assert!(!defaults.agent_allow_private_windows);
        assert!(defaults.agent_blocked_domains.is_empty());
        assert!(defaults.agent_confirm_domains.is_empty());

        let parsed_empty = Settings::from_json(&json!({}));
        assert_eq!(
            parsed_empty.agent_security_mode,
            AgentSecurityMode::Unrestricted
        );
        assert!(!parsed_empty.agent_allow_private_windows);
        assert!(parsed_empty.agent_blocked_domains.is_empty());
        assert!(parsed_empty.agent_confirm_domains.is_empty());

        let updated = defaults
            .with_change("agent_security_mode", &json!("strict"))
            .unwrap()
            .with_change("agent_allow_private_windows", &json!(true))
            .unwrap()
            .with_change(
                "agent_blocked_domains",
                &json!(" Bank.Example , , MAIL.example\nBank.Example \n"),
            )
            .unwrap()
            .with_change(
                "agent_confirm_domains",
                &json!([" GitHub.com ", "", "stripe.com", "github.com"]),
            )
            .unwrap();

        assert_eq!(updated.agent_security_mode, AgentSecurityMode::Strict);
        assert!(updated.agent_allow_private_windows);
        assert_eq!(
            updated.agent_blocked_domains,
            vec!["bank.example".to_string(), "mail.example".to_string()]
        );
        assert_eq!(
            updated.agent_confirm_domains,
            vec!["github.com".to_string(), "stripe.com".to_string()]
        );

        let roundtrip = Settings::from_json(&updated.to_json());
        assert_eq!(roundtrip.agent_security_mode, AgentSecurityMode::Strict);
        assert!(roundtrip.agent_allow_private_windows);
        assert_eq!(
            roundtrip.agent_blocked_domains,
            updated.agent_blocked_domains
        );
        assert_eq!(
            roundtrip.agent_confirm_domains,
            updated.agent_confirm_domains
        );

        let unrestricted = updated
            .with_change("agent_security_mode", &json!("unrestricted"))
            .unwrap();
        assert_eq!(
            unrestricted.agent_security_mode,
            AgentSecurityMode::Unrestricted
        );
    }

    #[test]
    fn agent_security_settings_stay_local_on_sync() {
        let local = Settings::default()
            .with_change("agent_security_mode", &json!("strict"))
            .unwrap()
            .with_change("agent_allow_private_windows", &json!(true))
            .unwrap()
            .with_change("agent_blocked_domains", &json!(["bank.example"]))
            .unwrap()
            .with_change("agent_confirm_domains", &json!(["github.com"]))
            .unwrap();
        let mut synced = Settings::default()
            .with_change("agent_security_mode", &json!("unrestricted"))
            .unwrap();
        synced.keep_experimental(&local);
        assert_eq!(synced.agent_security_mode, AgentSecurityMode::Strict);
        assert!(synced.agent_allow_private_windows);
        assert_eq!(
            synced.agent_blocked_domains,
            vec!["bank.example".to_string()]
        );
        assert_eq!(synced.agent_confirm_domains, vec!["github.com".to_string()]);
    }

    #[test]
    fn agent_security_rejects_invalid_values() {
        let defaults = Settings::default();
        assert!(defaults
            .with_change("agent_security_mode", &json!("permissive"))
            .is_err());
        assert!(defaults
            .with_change("agent_security_mode", &json!(1))
            .is_err());
        assert!(defaults
            .with_change("agent_allow_private_windows", &json!("yes"))
            .is_err());
        assert!(defaults
            .with_change("agent_blocked_domains", &json!(123))
            .is_err());
        assert!(defaults
            .with_change("agent_confirm_domains", &json!([123]))
            .is_err());
    }

    #[test]
    fn appearance_defaults_and_backwards_compatible_missing_fields() {
        let defaults = Settings::default();
        assert_eq!(defaults.tab_bar_layout, TabBarLayout::Sidebar);
        assert_eq!(defaults.to_json()["tab_bar_layout"], json!("sidebar"));
        assert_eq!(defaults.background_material, BackgroundMaterial::Solid);
        assert_eq!(defaults.background_tint, "graphite");
        assert_eq!(defaults.background_tint_strength, 45);
        assert_eq!(defaults.to_json()["background_material"], json!("solid"));
        assert_eq!(defaults.to_json()["background_tint"], json!("graphite"));
        assert_eq!(defaults.to_json()["background_tint_strength"], json!(45));

        let from_empty = Settings::from_json(&json!({}));
        assert_eq!(from_empty.background_material, BackgroundMaterial::Solid);
        assert_eq!(from_empty.background_tint, "graphite");
        assert_eq!(from_empty.background_tint_strength, 45);

        let updated = defaults
            .with_change("background_material", &json!("glass"))
            .unwrap()
            .with_change("background_tint", &json!("indigo"))
            .unwrap()
            .with_change("background_tint_strength", &json!(80))
            .unwrap();
        let roundtrip = Settings::from_json(&updated.to_json());
        let changed_layout = defaults
            .with_change("tab_bar_layout", &json!("top"))
            .unwrap();
        assert_eq!(changed_layout.tab_bar_layout, TabBarLayout::Top);
        assert_eq!(
            Settings::from_json(&changed_layout.to_json()).tab_bar_layout,
            TabBarLayout::Top
        );
        assert!(defaults
            .with_change("tab_bar_layout", &json!("bottom"))
            .is_err());
        assert!(defaults.with_change("tab_bar_layout", &json!(123)).is_err());
        let reset_layout = changed_layout
            .with_change("reset_appearance", &json!(true))
            .unwrap();
        assert_eq!(reset_layout.tab_bar_layout, TabBarLayout::Sidebar);
        assert_eq!(roundtrip.background_material, BackgroundMaterial::Glass);
        assert_eq!(roundtrip.background_tint, "indigo");
        assert_eq!(roundtrip.background_tint_strength, 80);
    }

    #[test]
    fn appearance_rejects_invalid_values() {
        let defaults = Settings::default();
        assert!(defaults
            .with_change("background_material", &json!("acrylic"))
            .is_err());
        assert!(defaults
            .with_change("background_material", &json!(123))
            .is_err());
        assert!(defaults
            .with_change("background_tint", &json!("neon"))
            .is_err());
        assert!(defaults
            .with_change("background_tint", &json!(true))
            .is_err());
        assert!(defaults
            .with_change("background_tint_strength", &json!(101))
            .is_err());
        assert!(defaults
            .with_change("background_tint_strength", &json!(-1))
            .is_err());
        assert!(defaults
            .with_change("background_tint_strength", &json!(45.5))
            .is_err());
        assert!(defaults
            .with_change("background_tint_strength", &json!("45"))
            .is_err());
    }

    #[test]
    fn reset_appearance_restores_defaults() {
        let customized = Settings::default()
            .with_change("background_material", &json!("glass"))
            .unwrap()
            .with_change("background_tint", &json!("rose"))
            .unwrap()
            .with_change("background_tint_strength", &json!(90))
            .unwrap();
        let reset = customized
            .with_change("reset_appearance", &json!(null))
            .unwrap();
        assert_eq!(reset.background_material, BackgroundMaterial::Solid);
        assert_eq!(reset.background_tint, "graphite");
        assert_eq!(reset.background_tint_strength, 45);
    }

    #[test]
    fn choices_exposes_exact_background_tints() {
        let c = choices();
        let tints = c["background_tints"].as_array().unwrap();
        let ids: Vec<&str> = tints.iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            vec!["graphite", "espresso", "indigo", "forest", "violet", "rose"]
        );
        for item in tints {
            assert!(item["name_zh"].is_string());
            assert!(item["name_en"].is_string());
            assert!(item["swatch_dark"].is_string());
            assert!(item["swatch_light"].is_string());
            assert!(item["tip_zh"].is_string());
            assert!(item["tip_en"].is_string());
        }
    }

    #[test]
    fn tab_bar_layout_defaults_to_sidebar_and_round_trips() {
        let defaults = Settings::default();
        assert_eq!(defaults.tab_bar_layout, TabBarLayout::Sidebar);
        assert_eq!(
            Settings::from_json(&json!({})).tab_bar_layout,
            TabBarLayout::Sidebar
        );
        let top = defaults
            .with_change("tab_bar_layout", &json!("top"))
            .unwrap();
        assert_eq!(top.tab_bar_layout, TabBarLayout::Top);
        assert_eq!(top.to_json()["tab_bar_layout"], "top");
        assert_eq!(
            Settings::from_json(&top.to_json()).tab_bar_layout,
            TabBarLayout::Top
        );
        assert_eq!(
            Settings::from_json(&json!({ "tab_bar_layout": "bottom" })).tab_bar_layout,
            TabBarLayout::Sidebar
        );
        assert!(defaults
            .with_change("tab_bar_layout", &json!("bottom"))
            .is_err());
        assert!(defaults.with_change("tab_bar_layout", &json!(1)).is_err());
    }
}
