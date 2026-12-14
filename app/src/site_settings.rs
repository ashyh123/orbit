//! What each site has been allowed and blocked, kept next to the profile.
//!
//! Pure permission evaluation and JSON storage logic lives in
//! [`orbit_core::site_settings`]; this module adapts `gpui_cef::MediaPermissions`
//! and engine revocation calls.

use std::path::PathBuf;

use gpui::App;
use gpui_cef::MediaPermissions;
use serde_json::{Map, Value};

use crate::Engine;

pub use orbit_core::site_settings::{in_private, origin_of, Site, SitePermission, Verdict};

fn kinds(wants: &MediaPermissions) -> Vec<&'static str> {
    let named = [
        (wants.camera, "camera"),
        (wants.microphone, "microphone"),
        (wants.location, "location"),
        (wants.notifications, "notifications"),
        (wants.clipboard, "clipboard"),
    ];
    named
        .into_iter()
        .filter_map(|(wanted, kind)| wanted.then_some(kind))
        .chain(wants.other)
        .collect()
}

fn path() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join("site-permissions.json"))
}

fn read() -> Map<String, Value> {
    path().map_or_else(Map::new, |path| crate::prefs::load_object(&path).into_map())
}

fn write(sites: Map<String, Value>) {
    if let Some(path) = path() {
        crate::prefs::save_object(&path, sites, "site permissions");
    }
}

/// What to do about a request from `origin`.
pub fn verdict(origin: &str, wants: &MediaPermissions) -> Verdict {
    let sites = read();
    let site = origin_of(origin).and_then(|origin| sites.get(&origin)?.as_object().cloned());
    orbit_core::site_settings::verdict_for(site.as_ref(), &kinds(wants), wants.screen)
}

/// Keeps the user's answer to a request from `origin` for next time.
pub fn remember(origin: &str, wants: &MediaPermissions, allowed: bool) {
    let mut sites = read();
    if orbit_core::site_settings::record(&mut sites, origin, &kinds(wants), wants.screen, allowed) {
        write(sites);
    }
}

/// Every site with something decided for it, by origin.
pub fn sites() -> Vec<Site> {
    orbit_core::site_settings::list_sites(&read())
}

/// What has been decided for the site at `url`.
pub fn permissions(url: &str) -> Vec<SitePermission> {
    orbit_core::site_settings::permissions_in(&read(), url)
}

/// Forgets what was decided about `kind` for `origin`, so the site has to ask
/// again.
pub fn revoke(origin: &str, kind: &str, cx: &App) {
    let mut sites = read();
    if orbit_core::site_settings::remove(&mut sites, origin, kind) {
        write(sites);
    }
    cx.global::<Engine>().0.forget_site_permissions(origin);
}

/// Forgets everything decided for `origin`.
pub fn revoke_site(origin: &str, cx: &App) {
    let mut sites = read();
    if sites.remove(origin).is_some() {
        write(sites);
    }
    cx.global::<Engine>().0.forget_site_permissions(origin);
}
