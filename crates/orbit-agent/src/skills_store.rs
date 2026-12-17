//! Local compiled skill store (`~/.sedna/skills`, or `SEDNA_SKILLS_DIR` / `ORBIT_SKILLS_DIR`).
//!
//! Each skill is stored as two `0600` files in a `0700` directory:
//! - `<name>.js`: JavaScript body executed with `(params, orbit)`
//! - `<name>.meta.json`: metadata (`description`, `domains`, `created_at`, `kind`)

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Category of a saved local recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillKind {
    #[default]
    General,
    Login,
    Poll,
    Api,
}

impl SkillKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "general" => Ok(Self::General),
            "login" => Ok(Self::Login),
            "poll" => Ok(Self::Poll),
            "api" => Ok(Self::Api),
            other => Err(format!(
                "Invalid skill kind {other:?}: expected general, login, poll, or api"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Login => "login",
            Self::Poll => "poll",
            Self::Api => "api",
        }
    }
}

/// Metadata stored alongside `<name>.js` in `<name>.meta.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillMeta {
    pub description: String,
    pub domains: Vec<String>,
    pub created_at: u64,
    #[serde(default)]
    pub kind: SkillKind,
}

impl SkillMeta {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    fn from_json(value: &Value) -> Self {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }
}

/// Summary entry returned by [`list_skills`], [`save_skill`], and [`save_skill_with_kind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub domains: Vec<String>,
    pub created_at: u64,
    #[serde(default)]
    pub kind: SkillKind,
}

impl SkillEntry {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Full skill payload returned by [`load_skill`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoadedSkill {
    pub name: String,
    pub code: String,
    #[serde(flatten)]
    pub meta: SkillMeta,
}

impl LoadedSkill {
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Returns the skills directory (`SEDNA_SKILLS_DIR` / `ORBIT_SKILLS_DIR` when non-empty, else `~/.sedna/skills`).
pub fn skills_dir() -> Result<PathBuf, String> {
    for var in ["SEDNA_SKILLS_DIR", "ORBIT_SKILLS_DIR"] {
        if let Ok(override_dir) = std::env::var(var) {
            let trimmed = override_dir.trim();
            if !trimmed.is_empty() {
                return Ok(PathBuf::from(trimmed));
            }
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    Ok(PathBuf::from(home).join(".sedna").join("skills"))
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
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
        format!(
            "Failed to set permissions on skills directory {}: {e}",
            dir.display()
        )
    })?;
    Ok(dir)
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), String> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true).mode(0o600);
    let mut file = opts
        .open(path)
        .map_err(|e| format!("Failed to open {} for writing: {e}", path.display()))?;
    file.write_all(content)
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("Failed to set permissions on {}: {e}", path.display()))?;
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
        None => SkillMeta::default(),
    }
}

fn secret_guard_err(reason: &str) -> String {
    format!(
        "Refusing to save skill containing {reason}. Use `p.auth.fill(id, \"password\" | \"totp\")` or `p.auth.login(id)` instead of hardcoding secrets."
    )
}

fn extract_quoted_literal(s: &str) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let quote = *bytes.first()?;
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return None;
    }
    let mut out = String::new();
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == quote {
            if quote == b'`' && out.contains("${") {
                return None;
            }
            return Some((out, i + 1));
        }
        let ch = s[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn has_hardcoded_secret_assignment(code: &str) -> bool {
    const KEYS: &[&str] = &[
        "totp_secret",
        "totpsecret",
        "client_secret",
        "api_secret",
        "secret_key",
        "passphrase",
        "password",
        "passwd",
    ];
    let lower = code.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for key in KEYS {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(key) {
            let start = search_from + rel;
            let end = start + key.len();
            search_from = end;

            if start > 0 && is_ident_char(bytes[start - 1]) {
                continue;
            }
            if end < bytes.len() && is_ident_char(bytes[end]) {
                continue;
            }

            let mut rest = code[end..].trim_start();
            if let Some(after_colon) = rest.strip_prefix(':') {
                rest = after_colon.trim_start();
            } else if let Some(after_eq) = rest.strip_prefix('=') {
                if after_eq.starts_with('=') {
                    continue;
                }
                rest = after_eq.trim_start();
            } else {
                continue;
            }

            if let Some((lit, _)) = extract_quoted_literal(rest) {
                if lit.chars().count() >= 6 {
                    return true;
                }
            }
        }
    }
    false
}

fn has_hardcoded_fill_secret(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = code[search_from..].find(".fill") {
        let dot_pos = search_from + rel;
        search_from = dot_pos + 5;

        // Always allow `p.auth.fill(...)` / `page.auth.fill(...)`.
        let before = code[..dot_pos].trim_end();
        if before.ends_with(".auth") || before == "auth" {
            continue;
        }

        let after_fill = code[dot_pos + 5..].trim_start();
        let Some(after_paren) = after_fill.strip_prefix('(') else {
            continue;
        };
        let arg1 = after_paren.trim_start();

        let (field_hint, after_arg1) = if let Some((lit, consumed)) = extract_quoted_literal(arg1) {
            (lit.to_ascii_lowercase(), &arg1[consumed..])
        } else if let Some(rest) = arg1.strip_prefix('/') {
            let mut end = None;
            let mut escaped = false;
            for (idx, ch) in rest.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                    continue;
                }
                if ch == '/' {
                    end = Some(idx);
                    break;
                }
            }
            let Some(slash_idx) = end else {
                continue;
            };
            let pat = rest[..slash_idx].to_ascii_lowercase();
            let mut tail = &rest[slash_idx + 1..];
            while tail
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic())
            {
                tail = &tail[1..];
            }
            (pat, tail)
        } else {
            continue;
        };

        if !(field_hint.contains("pass")
            || field_hint.contains("secret")
            || field_hint.contains("totp")
            || field_hint.contains("otp")
            || field_hint.contains("pin"))
        {
            continue;
        }

        let after_comma = after_arg1.trim_start();
        let Some(arg2_raw) = after_comma.strip_prefix(',') else {
            continue;
        };
        let arg2 = arg2_raw.trim_start();
        if let Some((lit, _)) = extract_quoted_literal(arg2) {
            if lit.chars().count() >= 6 {
                return true;
            }
        }
        let _ = bytes;
    }
    false
}

/// Rejects skill scripts that embed plaintext credentials, TOTP URIs, private keys, or API tokens.
pub fn check_no_plaintext_secrets(code: &str) -> Result<(), String> {
    let lower = code.to_ascii_lowercase();
    if lower.contains("otpauth://totp/") || lower.contains("otpauth://hotp/") {
        return Err(secret_guard_err("an otpauth:// URI"));
    }

    for (idx, _) in code.match_indices("-----BEGIN ") {
        let header_line = code[idx..].lines().next().unwrap_or("");
        if header_line.contains("PRIVATE KEY-----") {
            return Err(secret_guard_err("a private key PEM block"));
        }
    }

    for prefix in [
        "sk-proj-",
        "sk-ant-",
        "sk-live-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
    ] {
        if code.contains(prefix) {
            return Err(secret_guard_err(&format!("a {prefix} token")));
        }
    }

    for (idx, _) in code.match_indices("AKIA") {
        let rest = &code.as_bytes()[idx + 4..];
        if rest.len() >= 16
            && rest[..16]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err(secret_guard_err("an AWS access key"));
        }
    }

    if has_hardcoded_secret_assignment(code) || has_hardcoded_fill_secret(code) {
        return Err(secret_guard_err("a hardcoded password or secret literal"));
    }

    Ok(())
}

/// Generates a zero-plaintext starter recipe for the requested [`SkillKind`].
pub fn recipe_template(
    kind: SkillKind,
    domain: Option<&str>,
    url: Option<&str>,
    credential_id: Option<&str>,
) -> String {
    let default_url = match (url, domain) {
        (Some(u), _) if !u.trim().is_empty() => u.trim().to_string(),
        (_, Some(d)) if !d.trim().is_empty() => format!("https://{}", d.trim()),
        _ => "https://example.com".to_string(),
    };
    let url_json =
        serde_json::to_string(&default_url).unwrap_or_else(|_| "\"https://example.com\"".into());
    let cred_json = credential_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::to_string(s).ok())
        .unwrap_or_else(|| "null".to_string());

    match kind {
        SkillKind::Login => format!(
            "const targetUrl = params.url || {url_json};\n\
const credId = params.credential_id || {cred_json};\n\
const p = await orbit.open(targetUrl, {{ profile: params.profile }});\n\
await p.waitForLoadState(\"domcontentloaded\").catch(() => {{}});\n\
let auth = await p.authState();\n\
if (!auth.authenticated && credId) {{\n\
  await p.auth.login(credId);\n\
  auth = await p.authState();\n\
}}\n\
return {{ ok: Boolean(auth.authenticated), url: p.url(), auth }};\n"
        ),
        SkillKind::Poll => format!(
            "const targetUrl = params.url || {url_json};\n\
const p = await orbit.open(targetUrl, {{ new_tab: true, profile: params.profile }});\n\
try {{\n\
  await p.waitForLoadState(\"domcontentloaded\").catch(() => {{}});\n\
  const title = await p.title();\n\
  const text = (await p.innerText(\"body\")) || \"\";\n\
  return {{ url: p.url(), title, text: text.slice(0, 4000) }};\n\
}} finally {{\n\
  await p.close().catch(() => {{}});\n\
}}\n"
        ),
        SkillKind::Api => format!(
            "const targetUrl = params.url || {url_json};\n\
const endpoint = params.endpoint || targetUrl;\n\
const p = await orbit.open(targetUrl, {{ profile: params.profile }});\n\
await p.waitForLoadState(\"domcontentloaded\").catch(() => {{}});\n\
return await p.evaluate(async (ep) => {{\n\
  const res = await fetch(ep, {{ credentials: \"include\" }});\n\
  const text = await res.text();\n\
  try {{ return {{ status: res.status, data: JSON.parse(text) }}; }} catch {{ return {{ status: res.status, text }}; }}\n\
}}, endpoint);\n"
        ),
        SkillKind::General => format!(
            "const targetUrl = params.url || {url_json};\n\
const p = await orbit.open(targetUrl, {{ profile: params.profile }});\n\
await p.waitForLoadState(\"domcontentloaded\").catch(() => {{}});\n\
return {{ url: p.url(), title: await p.title() }};\n"
        ),
    }
}

/// Saves or updates a compiled skill on disk (`<name>.js` and `<name>.meta.json`).
pub fn save_skill(
    name: &str,
    code: &str,
    description: &str,
    domains: &[String],
) -> Result<SkillEntry, String> {
    save_skill_with_kind(name, code, description, domains, SkillKind::General)
}

/// Saves or updates a compiled skill with an explicit [`SkillKind`].
pub fn save_skill_with_kind(
    name: &str,
    code: &str,
    description: &str,
    domains: &[String],
    kind: SkillKind,
) -> Result<SkillEntry, String> {
    validate_skill_name(name)?;
    if code.trim().is_empty() {
        return Err("Skill code cannot be empty".to_string());
    }
    check_no_plaintext_secrets(code)?;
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
        kind,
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
        kind: meta.kind,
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
            kind: meta.kind,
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
        with_temp_skills_dir("crud", |_dir| {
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

            {
                let dir_mode = fs::metadata(_dir).unwrap().permissions().mode() & 0o777;
                assert_eq!(dir_mode, 0o700);
                let js_mode = fs::metadata(_dir.join("hn-top.js"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                let meta_mode = fs::metadata(_dir.join("hn-top.meta.json"))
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

    #[test]
    fn skill_kind_roundtrip_and_legacy_meta_compat() {
        assert_eq!(SkillKind::parse("general").unwrap(), SkillKind::General);
        assert_eq!(SkillKind::parse("LOGIN").unwrap(), SkillKind::Login);
        assert_eq!(SkillKind::parse("poll").unwrap(), SkillKind::Poll);
        assert_eq!(SkillKind::parse("api").unwrap(), SkillKind::Api);
        assert!(SkillKind::parse("unknown").is_err());

        with_temp_skills_dir("kinds", |dir| {
            let saved = save_skill_with_kind(
                "gh-login",
                "return true;",
                "GitHub login",
                &["github.com".to_string()],
                SkillKind::Login,
            )
            .unwrap();
            assert_eq!(saved.kind, SkillKind::Login);

            let loaded = load_skill("gh-login").unwrap();
            assert_eq!(loaded.meta.kind, SkillKind::Login);

            let listed = list_skills().unwrap();
            assert_eq!(listed[0].kind, SkillKind::Login);

            // Legacy `.meta.json` lacking `kind` defaults to `SkillKind::General`.
            write_private_file(&dir.join("legacy.js"), b"return 1;").unwrap();
            write_private_file(
                &dir.join("legacy.meta.json"),
                br#"{"description":"old","domains":[],"created_at":1}"#,
            )
            .unwrap();
            let legacy = load_skill("legacy").unwrap();
            assert_eq!(legacy.meta.kind, SkillKind::General);
        });
    }

    #[test]
    fn secret_guard_rejects_plaintext_and_allows_safe_auth() {
        let bad_cases = [
            "const uri = 'otpauth://totp/GitHub:alice?secret=JBSWY3DPEHPK3PXP';",
            "const uri = 'otpauth://hotp/Example:bob?secret=ABC';",
            "const key = `-----BEGIN RSA PRIVATE KEY-----\nMIIE...`;",
            "const key = '-----BEGIN PRIVATE KEY-----\nMIIE...';",
            "const tok = 'sk-proj-1234567890abcdef';",
            "const tok = 'sk-ant-1234567890abcdef';",
            "const tok = 'sk-live-1234567890abcdef';",
            "const tok = 'ghp_1234567890abcdef';",
            "const tok = 'gho_1234567890abcdef';",
            "const tok = 'github_pat_1234567890abcdef';",
            "const tok = 'xoxb-1234567890-abcdef';",
            "const tok = 'xoxp-1234567890-abcdef';",
            "const aws = 'AKIAIOSFODNN7EXAMPLE';",
            "const cfg = { password: \"hunter22\" };",
            "const password = 'mySecretPassword';",
            "const passwd: \"abcdef\";",
            "const totp_secret = \"JBSWY3DPEHPK3PXP\";",
            "const totpSecret = \"JBSWY3DPEHPK3PXP\";",
            "await p.fill(\"password\", \"supersecret\");",
            "await p.fill(/pass/i, 'supersecret');",
        ];
        for bad in bad_cases {
            let err = check_no_plaintext_secrets(bad).unwrap_err();
            assert!(
                err.contains("p.auth.fill") && err.contains("p.auth.login"),
                "error should mention p.auth.fill/login for {bad}: {err}"
            );
        }

        let safe_cases = [
            "await p.auth.fill('cred_1', 'password');",
            "await p.auth.fill('cred_1', 'totp');",
            "await p.auth.login('cred_1');",
            "await p.fill('password', params.password);",
            "await p.fill('password', env('MY_PW'));",
            "const cfg = { password: \"\" };",
            "if (field === \"password\") { return true; }",
        ];
        for safe in safe_cases {
            assert!(
                check_no_plaintext_secrets(safe).is_ok(),
                "should allow safe code: {safe}"
            );
        }

        with_temp_skills_dir("secret-guard", |_dir| {
            assert!(save_skill("bad", "const password = \"hunter22\";", "", &[]).is_err());
        });
    }

    #[test]
    fn recipe_templates_pass_secret_guard() {
        for kind in [
            SkillKind::General,
            SkillKind::Login,
            SkillKind::Poll,
            SkillKind::Api,
        ] {
            let code = recipe_template(
                kind,
                Some("github.com"),
                Some("https://github.com/login"),
                Some("cred_gh"),
            );
            assert!(
                check_no_plaintext_secrets(&code).is_ok(),
                "template for {kind:?} failed secret guard"
            );
            assert!(!code.trim().is_empty());
        }
    }
}
