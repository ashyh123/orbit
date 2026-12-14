//! Pure profile name normalization shared across crates.

/// Reserved profile name for the legacy shared agent profile.
pub const AGENTS: &str = "\u{0}agents";
const AGENTS_FOLDER: &str = "agents-profile";
/// Prefix for ephemeral cloned space profiles.
pub const AGENT_CLONE_PREFIX: &str = "\u{0}agent-clone-";

/// A profile's folder name, from its name. It goes in a path, and the name may
/// come from another browser's files, so anything but letters and digits goes.
pub fn folder_name(name: &str) -> String {
    if name == AGENTS {
        return AGENTS_FOLDER.to_string();
    }
    if let Some(suffix) = name.strip_prefix(AGENT_CLONE_PREFIX) {
        let slug: String = suffix
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !slug.is_empty() {
            return format!("agent-clone-{slug}");
        }
    }
    let slug: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    format!("profile-{}", if slug.is_empty() { "unnamed" } else { slug })
}

/// Whether two profiles are one. Names that differ only in case or punctuation
/// share a folder, so they are the same profile.
pub fn same(a: Option<&str>, b: Option<&str>) -> bool {
    a.map(folder_name) == b.map(folder_name)
}
