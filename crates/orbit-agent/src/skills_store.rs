//! Local compiled skill store (`~/.orbit/skills`, or `ORBIT_SKILLS_DIR`).
//!
//! Each skill is stored as two `0600` files in a `0700` directory:
//! - `<name>.js`: JavaScript body executed with `(params, orbit)`
//! - `<name>.meta.json`: metadata (`description`, `domains`, `created_at`)

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use serde_json::{json, Value};

/// Metadata stored alongside `<name>.js` in `<name>.meta.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMeta {
    pub description: String,
    pub domains: Vec<String>,
    pub created_at: u64,
}

impl SkillMeta {
    pub fn to_json(&self) -> Value {
        json!({
            "description": self.description,
            "domains": self.domains,
            "created_at": self.created_at,
        })
    }

    fn from_json(value: &Value) -> Self {
        let description = value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let domains = value
            .get("domains")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let created_at = value.get("created_at").and_then(Value::as_u64).unwrap_or(0);
        Self {
            description,
            domains,
            created_at,
        }
    }
}

/// Summary entry returned by [`list_skills`] and [`save_skill`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub domains: Vec<String>,
    pub created_at: u64,
}

impl SkillEntry {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "domains": self.domains,
            "created_at": self.created_at,
        })
    }
}

/// Full skill payload returned by [`load_skill`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSkill {
    pub name: String,
    pub code: String,
    pub meta: SkillMeta,
}

impl LoadedSkill {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "code": self.code,
            "description": self.meta.description,
            "domains": self.meta.domains,
            "created_at": self.meta.created_at,
        })
    }
}

/// Returns the skills directory (`ORBIT_SKILLS_DIR` when non-empty, else `~/.orbit/skills`).
pub fn skills_dir() -> Result<PathBuf, String> {
    if let Ok(override_dir) = std::env::var("ORBIT_SKILLS_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    Ok(PathBuf::from(home).join(".orbit").join("skills"))
}

/// Validates a skill name: 1..=64 chars, starts with `[a-z0-9]`, rest `[a-z0-9_-]`.
pub fn validate_skill_name(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(format!(
            "Invalid skill name {name:?}: must be 1..=64 characters"
        ));
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(format!(
            "Invalid skill name {name:?}: must start with [a-z0-9]"
        ));
    }
    for &b in &bytes[1..] {
        if !matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-') {
            return Err(format!(
                "Invalid skill name {name:?}: only [a-z0-9_-] characters are allowed"
            ));
        }
    }
    Ok(())
}

fn ensure_skills_dir() -> Result<PathBuf, String> {
    let dir = skills_dir()?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create skills directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            format!(
                "Failed to set permissions on skills directory {}: {e}",
                dir.display()
            )
        })?;
    }
    Ok(dir)
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), String> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts
        .open(path)
        .map_err(|e| format!("Failed to open {} for writing: {e}", path.display()))?;
    file.write_all(content)
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Failed to set permissions on {}: {e}", path.display()))?;
    }
    Ok(())
}

fn skill_paths(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    (
        dir.join(format!("{name}.js")),
        dir.join(format!("{name}.meta.json")),
    )
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read_meta_or_default(meta_path: &Path) -> SkillMeta {
    match fs::read_to_string(meta_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    {
        Some(v) => SkillMeta::from_json(&v),
        None => SkillMeta {
            description: String::new(),
            domains: Vec::new(),
            created_at: 0,
        },
    }
}

/// Saves or updates a compiled skill on disk (`<name>.js` and `<name>.meta.json`).
pub fn save_skill(
    name: &str,
    code: &str,
    description: &str,
    domains: &[String],
) -> Result<SkillEntry, String> {
    validate_skill_name(name)?;
    if code.trim().is_empty() {
        return Err("Skill code cannot be empty".to_string());
    }
    let dir = ensure_skills_dir()?;
    let (js_path, meta_path) = skill_paths(&dir, name);

    let meta = SkillMeta {
        description: description.to_string(),
        domains: domains
            .iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect(),
        created_at: now_epoch_secs(),
    };
    let meta_json = serde_json::to_string_pretty(&meta.to_json())
        .map_err(|e| format!("Failed to serialize skill metadata: {e}"))?;

    write_private_file(&js_path, code.as_bytes())?;
    write_private_file(&meta_path, meta_json.as_bytes())?;

    Ok(SkillEntry {
        name: name.to_string(),
        description: meta.description,
        domains: meta.domains,
        created_at: meta.created_at,
    })
}

/// Loads a compiled skill's code and metadata by name.
pub fn load_skill(name: &str) -> Result<LoadedSkill, String> {
    validate_skill_name(name)?;
    let dir = skills_dir()?;
    let (js_path, meta_path) = skill_paths(&dir, name);
    let code = fs::read_to_string(&js_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("Skill {name:?} not found")
        } else {
            format!("Failed to read skill {name:?}: {e}")
        }
    })?;
    let meta = read_meta_or_default(&meta_path);
    Ok(LoadedSkill {
        name: name.to_string(),
        code,
        meta,
    })
}

/// Lists all valid compiled skills sorted by name.
pub fn list_skills() -> Result<Vec<SkillEntry>, String> {
    let dir = skills_dir()?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "Failed to read skills directory {}: {e}",
                dir.display()
            ))
        }
    };

    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read skills directory entry: {e}"))?;
        let file_name = entry.file_name();
        let Some(fname) = file_name.to_str() else {
            continue;
        };
        let Some(name) = fname.strip_suffix(".js") else {
            continue;
        };
        if validate_skill_name(name).is_err() {
            continue;
        }
        let (_, meta_path) = skill_paths(&dir, name);
        let meta = read_meta_or_default(&meta_path);
        out.push(SkillEntry {
            name: name.to_string(),
            description: meta.description,
            domains: meta.domains,
            created_at: meta.created_at,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Removes a compiled skill's `.js` and `.meta.json` files.
/// Returns `Ok(true)` if at least one file existed and was removed, `Ok(false)` otherwise.
pub fn remove_skill(name: &str) -> Result<bool, String> {
    validate_skill_name(name)?;
    let dir = skills_dir()?;
    let (js_path, meta_path) = skill_paths(&dir, name);
    let mut removed = false;
    for path in [&js_path, &meta_path] {
        match fs::remove_file(path) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Failed to remove {}: {e}", path.display())),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempSkillsDir(PathBuf);

    impl TempSkillsDir {
        fn new(label: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "orbit-skills-test-{label}-{}-{n}",
                std::process::id()
            ));
            Self(dir)
        }
    }

    impl Drop for TempSkillsDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn with_temp_skills_dir<F: FnOnce(&Path)>(label: &str, f: F) {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = TempSkillsDir::new(label);
        let prev = std::env::var_os("ORBIT_SKILLS_DIR");
        unsafe {
            std::env::set_var("ORBIT_SKILLS_DIR", &tmp.0);
        }
        f(&tmp.0);
        match prev {
            Some(v) => unsafe { std::env::set_var("ORBIT_SKILLS_DIR", v) },
            None => unsafe { std::env::remove_var("ORBIT_SKILLS_DIR") },
        }
    }

    #[test]
    fn validates_skill_names_and_rejects_traversal() {
        for valid in ["a", "0", "my-skill", "my_skill_2", &"a".repeat(64)] {
            assert!(validate_skill_name(valid).is_ok(), "should allow {valid:?}");
        }
        for invalid in [
            "",
            &"a".repeat(65),
            "-lead",
            "_lead",
            "Upper",
            "has space",
            "a/b",
            "a\\b",
            "../etc/passwd",
            "..\\x",
            "foo.js",
            ".hidden",
            "a\0b",
        ] {
            assert!(
                validate_skill_name(invalid).is_err(),
                "should reject {invalid:?}"
            );
        }
    }

    #[test]
    fn crud_roundtrip_and_unix_permissions() {
        with_temp_skills_dir("crud", |dir| {
            assert_eq!(list_skills().unwrap(), Vec::new());

            let saved = save_skill(
                "hn-top",
                "return await orbit.open(params.url);",
                "Fetch HN top stories",
                &["news.ycombinator.com".to_string(), " ".to_string()],
            )
            .unwrap();
            assert_eq!(saved.name, "hn-top");
            assert_eq!(saved.description, "Fetch HN top stories");
            assert_eq!(saved.domains, vec!["news.ycombinator.com"]);

            #[cfg(unix)]
            {
                let dir_mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
                assert_eq!(dir_mode, 0o700);
                let js_mode = fs::metadata(dir.join("hn-top.js"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                let meta_mode = fs::metadata(dir.join("hn-top.meta.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(js_mode, 0o600);
                assert_eq!(meta_mode, 0o600);
            }

            let loaded = load_skill("hn-top").unwrap();
            assert_eq!(loaded.name, "hn-top");
            assert_eq!(loaded.code, "return await orbit.open(params.url);");
            assert_eq!(loaded.meta.description, "Fetch HN top stories");
            assert_eq!(loaded.meta.domains, vec!["news.ycombinator.com"]);

            save_skill("alpha_1", "return 1;", "", &[]).unwrap();
            let list = list_skills().unwrap();
            let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["alpha_1", "hn-top"]);

            assert!(remove_skill("hn-top").unwrap());
            assert!(!remove_skill("hn-top").unwrap());
            assert!(load_skill("hn-top").is_err());

            // Traversal attempts are rejected before touching disk.
            assert!(save_skill("../escape", "return 1;", "", &[]).is_err());
            assert!(load_skill("../escape").is_err());
            assert!(remove_skill("../escape").is_err());
        });
    }
}
