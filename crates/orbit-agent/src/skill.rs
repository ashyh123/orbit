//! Embedded `SKILL.md` for Orbit Browser and installer for agent skill directories.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

const RAW_SKILL_MD: &str = include_str!("../assets/SKILL.md");

/// Skill directory name under `~/.agents/skills/`, `~/.claude/skills/`, etc.
pub const SKILL_DIR_NAME: &str = "sedna-browser";

/// Supported skill installation targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillClient {
    Agents,
    Claude,
    Codex,
    Gemini,
}

impl SkillClient {
    /// All built-in skill targets.
    pub const ALL: &[Self] = &[Self::Agents, Self::Claude, Self::Codex, Self::Gemini];

    /// Canonical CLI identifier for `--client`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
        }
    }

    /// Parses a `--client` flag value.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agents" => Ok(Self::Agents),
            "claude" | "claude-code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "gemini" | "antigravity" => Ok(Self::Gemini),
            other => Err(format!(
                "Unknown skill client {other:?}. Expected one of: agents, claude, codex, gemini, antigravity, all"
            )),
        }
    }

    /// Destination `SKILL.md` path under `home`.
    pub fn skill_path(self, home: &Path) -> PathBuf {
        let base = match self {
            Self::Agents => home.join(".agents"),
            Self::Claude => home.join(".claude"),
            Self::Codex => home.join(".codex"),
            Self::Gemini => home.join(".gemini").join("config"),
        };
        base.join("skills").join(SKILL_DIR_NAME).join("SKILL.md")
    }

    fn is_detected(self, home: &Path) -> bool {
        match self {
            Self::Agents => true,
            Self::Claude => home.join(".claude").is_dir() || home.join(".claude.json").is_file(),
            Self::Codex => home.join(".codex").is_dir(),
            Self::Gemini => home.join(".gemini").is_dir(),
        }
    }
}

/// Outcome of installing or uninstalling `SKILL.md` at one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillOutcome {
    pub target: String,
    pub path: PathBuf,
    pub action: &'static str,
    pub backup_path: Option<PathBuf>,
}

impl SkillOutcome {
    /// Serializes the outcome for JSON CLI output.
    pub fn to_json(&self) -> Value {
        json!({
            "target": self.target,
            "path": self.path.display().to_string(),
            "action": self.action,
            "backupPath": self.backup_path.as_ref().map(|p| p.display().to_string()),
        })
    }
}

/// Identify a guidance change even when two builds share the same app version.
pub fn prompt_revision() -> String {
    use crate::{mcp, tools};
    let mut parts = vec![
        RAW_SKILL_MD,
        mcp::SHARED_INSTRUCTIONS,
        mcp::SLIM_INSTRUCTIONS,
        tools::INSTRUCTIONS,
        tools::MICRO_DESCRIPTION,
        tools::SCRIPT_CODE_DESCRIPTION,
    ];
    parts.extend(tools::TOOLS.iter().map(|t| t.description));
    let text = parts.join("\0").replace("\r\n", "\n");
    format!("{:08x}", crate::protocol::fnv1a64(text.as_bytes()) as u32)
}

/// Returns the built-in `SKILL.md` stamped with this build's version and revision.
pub fn skill_markdown() -> String {
    RAW_SKILL_MD
        .replace("\r\n", "\n")
        .replace("{{VERSION}}", env!("CARGO_PKG_VERSION"))
        .replace("{{PROMPT_REVISION}}", &prompt_revision())
}

/// Installs `SKILL.md` into `dir` (if provided) or the selected/detected client directories.
pub fn install_skill(
    home: &Path,
    explicit_dir: Option<&Path>,
    clients: &[SkillClient],
) -> Result<Vec<SkillOutcome>, String> {
    let content = skill_markdown();
    let targets = resolve_targets(home, explicit_dir, clients, false);
    let mut outcomes = Vec::with_capacity(targets.len());
    for (target_name, path) in targets {
        outcomes.push(write_skill_file(&target_name, &path, &content)?);
    }
    Ok(outcomes)
}

/// Removes `SKILL.md` from `dir` (if provided) or the selected/detected client directories.
pub fn uninstall_skill(
    home: &Path,
    explicit_dir: Option<&Path>,
    clients: &[SkillClient],
) -> Result<Vec<SkillOutcome>, String> {
    let targets = resolve_targets(home, explicit_dir, clients, true);
    let mut outcomes = Vec::with_capacity(targets.len());
    for (target_name, path) in targets {
        outcomes.push(remove_skill_file(&target_name, &path)?);
    }
    Ok(outcomes)
}

fn resolve_targets(
    home: &Path,
    explicit_dir: Option<&Path>,
    clients: &[SkillClient],
    for_uninstall: bool,
) -> Vec<(String, PathBuf)> {
    if let Some(dir) = explicit_dir {
        let path = if dir.file_name().is_some_and(|n| n == "SKILL.md") {
            dir.to_path_buf()
        } else if dir.file_name().is_some_and(|n| n == SKILL_DIR_NAME) {
            dir.join("SKILL.md")
        } else {
            dir.join(SKILL_DIR_NAME).join("SKILL.md")
        };
        return vec![("custom".to_string(), path)];
    }

    if !clients.is_empty() {
        return clients
            .iter()
            .map(|c| (c.id().to_string(), c.skill_path(home)))
            .collect();
    }

    SkillClient::ALL
        .iter()
        .filter(|c| {
            if for_uninstall {
                c.skill_path(home).is_file()
            } else {
                c.is_detected(home)
            }
        })
        .map(|c| (c.id().to_string(), c.skill_path(home)))
        .collect()
}

fn write_skill_file(target: &str, path: &Path, content: &str) -> Result<SkillOutcome, String> {
    let existed = path.is_file();
    if existed {
        let existing = fs::read_to_string(path)
            .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
        if existing == content {
            return Ok(SkillOutcome {
                target: target.to_string(),
                path: path.to_path_buf(),
                action: "already_installed",
                backup_path: None,
            });
        }
    }

    let backup_path = crate::setup::write_with_backup(path, content, existed)?;

    Ok(SkillOutcome {
        target: target.to_string(),
        path: path.to_path_buf(),
        action: if existed { "updated" } else { "installed" },
        backup_path,
    })
}

fn remove_skill_file(target: &str, path: &Path) -> Result<SkillOutcome, String> {
    if !path.is_file() {
        return Ok(SkillOutcome {
            target: target.to_string(),
            path: path.to_path_buf(),
            action: "not_installed",
            backup_path: None,
        });
    }
    fs::remove_file(path).map_err(|err| format!("Failed to remove {}: {err}", path.display()))?;
    if let Some(parent) = path.parent() {
        let _ = fs::remove_dir(parent);
    }
    Ok(SkillOutcome {
        target: target.to_string(),
        path: path.to_path_buf(),
        action: "uninstalled",
        backup_path: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::socket::tests::Folder;

    #[test]
    fn embedded_skill_has_frontmatter_and_version() {
        let md = skill_markdown();
        assert!(md.starts_with("---\nname: sedna-browser\n"));
        assert!(md.contains(env!("CARGO_PKG_VERSION")));
        assert!(!md.contains("{{VERSION}}"));
        assert!(md
            .trim_end()
            .ends_with("[sedna-browser:skill] end of guide"));
    }

    #[test]
    fn embedded_skill_documents_open_ended_capabilities() {
        let md = skill_markdown();
        for needle in [
            "orbit.open(",
            "clone_space",
            "source_space_id",
            "orbit.release(",
            "present: \"notify\"",
            "orbit.handOff(",
            "orbit.waitForControl(",
            "orbit.help(",
            "p.fill(",
            "p.eval(",
            "p.screenshot(",
            "~/.sedna/skills/",
            "sedna skill save|list|run|rm",
            "orbit.skill(",
            "webmcp",
        ] {
            assert!(md.contains(needle), "SKILL.md missing {needle:?}");
        }
    }

    #[test]
    fn gemini_and_antigravity_parse_detect_and_resolve_path() {
        assert_eq!(SkillClient::parse("gemini"), Ok(SkillClient::Gemini));
        assert_eq!(SkillClient::parse("antigravity"), Ok(SkillClient::Gemini));
        assert!(SkillClient::ALL.contains(&SkillClient::Gemini));

        let home = Folder::new("skill-gemini");
        let expected = home
            .0
            .join(".gemini")
            .join("config")
            .join("skills")
            .join(SKILL_DIR_NAME)
            .join("SKILL.md");
        assert_eq!(SkillClient::Gemini.skill_path(&home.0), expected);
        assert!(!SkillClient::Gemini.is_detected(&home.0));

        fs::create_dir_all(home.0.join(".gemini")).unwrap();
        assert!(SkillClient::Gemini.is_detected(&home.0));

        let installed = install_skill(&home.0, None, &[]).unwrap();
        assert!(installed
            .iter()
            .any(|o| o.target == "gemini" && o.path == expected && o.action == "installed"));
        assert!(expected.is_file());

        let removed = uninstall_skill(&home.0, None, &[SkillClient::Gemini]).unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].action, "uninstalled");
        assert!(!expected.exists());
    }

    #[test]
    fn install_skill_is_idempotent_backs_up_changes_and_uninstalls() {
        let home = Folder::new("skill-inst");
        fs::create_dir_all(home.0.join(".claude")).unwrap();

        let first = install_skill(&home.0, None, &[]).unwrap();
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|o| o.action == "installed"));

        let agents_path = SkillClient::Agents.skill_path(&home.0);
        let claude_path = SkillClient::Claude.skill_path(&home.0);
        assert!(agents_path.is_file());
        assert!(claude_path.is_file());

        let second = install_skill(&home.0, None, &[]).unwrap();
        assert!(second.iter().all(|o| o.action == "already_installed"));

        fs::write(&agents_path, "stale skill").unwrap();
        let updated = install_skill(&home.0, None, &[SkillClient::Agents]).unwrap();
        assert_eq!(updated[0].action, "updated");
        assert!(updated[0].backup_path.as_ref().unwrap().exists());

        let removed = uninstall_skill(&home.0, None, &[]).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(removed.iter().all(|o| o.action == "uninstalled"));
        assert!(!agents_path.exists());
        assert!(!claude_path.exists());
    }
}
