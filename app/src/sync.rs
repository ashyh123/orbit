//! Taking Spaces, pins and settings to another Mac, as a file.
//!
//! Pure export/import parsing lives in [`orbit_core::sync`]; this module binds
//! pin URL normalization and cached favicon loading.

use std::sync::Arc;

pub use orbit_core::sync::{export, is_reasonable_size};

pub type Imported = orbit_core::sync::Imported<Arc<gpui::RenderImage>>;

/// Reads an exported file. Things specific to this Mac stay as `here` has them.
pub fn parse(text: &str, here: &crate::settings::Settings) -> Result<Imported, String> {
    orbit_core::sync::parse_with(
        text,
        here,
        crate::extensions::current_address,
        crate::prefs::load_cached_favicon,
    )
}
