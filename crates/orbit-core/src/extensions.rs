//! Pure extension primitives shared across crates.

/// Whether text is shaped like an extension id. It ends up in URLs and paths.
pub fn is_extension_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
}
