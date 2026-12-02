//! Embedded `SKILL.md` for Orbit Browser and installer for agent skill directories.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

const RAW_SKILL_MD: &str = include_str!("../assets/SKILL.md");

/// Skill directory name under `~/.agents/skills/`, `~/.claude/skills/`, etc.
pub const SKILL_DIR_NAME: &str = "orbit-browser";

/// Supported skill installation targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillClient {
    Agents,
    Claude,
    Codex,
}

impl SkillClient {
    /// All built-in skill targets.
    pub const ALL: &'static [Self] = &[Self::Agents, Self::Claude, Self::Codex];

    /// Canonical CLI identifier for `--client`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// Parses a `--client` flag value.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agents" => Ok(Self::Agents),
            "claude" | "claude-code" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => Err(format!(
                "Unknown skill client {other:?}. Expected one of: agents, claude, codex, all"
            )),
        }
    }

    /// Destination `SKILL.md` path under `home`.
    pub fn skill_path(self, home: &Path) -> PathBuf {
        let base = match self {
            Self::Agents => home.join(".agents"),
            Self::Claude => home.join(".claude"),
            Self::Codex => home.join(".codex"),
        };
        base.join("skills").join(SKILL_DIR_NAME).join("SKILL.md")
    }

    fn is_detected(self, home: &Path) -> bool {
        match self {
            Self::Agents => true,
            Self::Claude => home.join(".claude").is_dir() || home.join(".claude.json").is_file(),
            Self::Codex => home.join(".codex").is_dir(),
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

/// Returns the built-in `SKILL.md` stamped with the current crate version.
pub fn skill_markdown() -> String {
    RAW_SKILL_MD.replace("{{VERSION}}", env!("CARGO_PKG_VERSION"))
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

    let backup_path = if existed {
        let mut bak_os = path.as_os_str().to_os_string();
        bak_os.push(".bak");
        let bak = PathBuf::from(bak_os);
        fs::copy(path, &bak)
            .map_err(|err| format!("Failed to create backup {}: {err}", bak.display()))?;
        Some(bak)
    } else {
        None
    };

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create directory {}: {err}", parent.display()))?;
    }

    fs::write(path, content).map_err(|err| format!("Failed to write {}: {err}", path.display()))?;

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
        assert!(md.starts_with("---\nname: orbit-browser\n"));
        assert!(md.contains(env!("CARGO_PKG_VERSION")));
        assert!(!md.contains("{{VERSION}}"));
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
