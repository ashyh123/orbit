//! Backend selection. `init` / `Runtime` / `Webview` are provided by the macOS CEF backend.

#[path = "cef/mod.rs"]
mod imp;

pub use imp::{
    adblock_cosmetic_css, capture::OsrFrameHandle, init, is_adblock_host_allowlisted,
    normalize_adblock_host, overlay::TakeOverOverlay, profile_ready,
    renderer_bridge::RendererBridge, set_adblock_allowlist, set_adblock_custom_rules_path,
    EphemeralStore, Runtime, Webview,
};

pub mod devtools {
    pub use super::imp::devtools_ffi::{DevToolsFfi, PendingPipeline};
    pub use super::imp::devtools_pipe::{
        call_session, capture_page, events_for_session, load, loaded, unload, Session,
    };
}

/// Whether sign-ins can be saved: the CEF in use is one built with the patches
/// in `patches/cef`, and [`Webview::password_prompt`] can have something to
/// say. Known once [`Runtime::start`] has returned.
pub fn saves_passwords() -> bool {
    imp::passwords::connected()
}

/// Whether the browser can float a page's video by itself, with no click
/// given to the page: the CEF in use is one built with the patches in
/// `patches/cef`. Known once [`Runtime::start`] has returned.
pub fn floats_videos() -> bool {
    imp::float::connected()
}

/// The engine's versions, CEF's and then Chromium's: `("156.0.31+ge603d97",
/// "156.0.8078.100")`. They are the ones the `cef` crate's bindings were made
/// for, which the framework in the bundle has to match to load at all.
pub fn engine_version() -> Option<(&'static str, &'static str)> {
    std::ffi::CStr::from_bytes_until_nul(cef::sys::CEF_VERSION)
        .ok()
        .and_then(|version| version.to_str().ok())
        .and_then(split_cef_version)
}

/// `156.0.31+ge603d97+chromium-156.0.8078.100`, CEF's way of writing both, as
/// `("156.0.31+ge603d97", "156.0.8078.100")`.
fn split_cef_version(version: &str) -> Option<(&str, &str)> {
    let (cef, chromium) = version.split_once("+chromium-")?;
    (!cef.is_empty() && !chromium.is_empty()).then_some((cef, chromium))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cef_and_chromium_versions_come_apart() {
        assert_eq!(
            split_cef_version("156.0.31+ge603d97+chromium-156.0.8078.100"),
            Some(("156.0.31+ge603d97", "156.0.8078.100"))
        );
        assert_eq!(split_cef_version("156.0.31"), None);
        assert_eq!(split_cef_version("+chromium-1"), None);
    }
}
