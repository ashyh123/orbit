//! Security policy evaluation for Orbit browser agents.
//!
//! Pure policy module (no GPUI or CEF dependencies) that decides whether an
//! agent tool call should be allowed, denied, or confirmed by the user based on
//! [`PolicyConfig`] and [`AgentSecurityMode`].

use std::{
    env, fs,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Security posture controlling what browser agents are permitted to do.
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

/// Minimal policy configuration extracted from browser settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyConfig {
    pub mode: AgentSecurityMode,
    pub allow_private_windows: bool,
    pub blocked_domains: Vec<String>,
    pub confirm_domains: Vec<String>,
}

/// Result of evaluating an agent action or path against the security policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Deny {
        rule: &'static str,
        message: String,
    },
    Confirm {
        rule: &'static str,
        summary: String,
        detail: String,
    },
}

/// Sensitive domains where state-mutating actions require user confirmation
/// in `Balanced` and `Strict` modes.
pub const BUILTIN_CONFIRM_DOMAINS: &[&str] = &[
    "mail.google.com",
    "outlook.live.com",
    "console.aws.amazon.com",
    "dash.cloudflare.com",
    "dashboard.stripe.com",
    "myaccount.google.com",
    "account.apple.com",
];

/// Domains blocked from agent access in `Balanced` and `Strict` modes.
pub const BUILTIN_BLOCKED_DOMAINS: &[&str] = &["1password.com", "vault.bitwarden.com"];

const DENIED_HOME_SUBPATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".netrc",
    "Library/Keychains",
    "Library/Application Support/Sedna",
    "Library/Application Support/Orbit Browser",
    ".gemini",
];

const DENIED_EXACT_FILENAMES: &[&str] = &[
    ".env",
    ".zshrc",
    ".bashrc",
    ".zprofile",
    ".bash_profile",
    "id_rsa",
    "id_ed25519",
    "credentials",
    "known_hosts",
];

/// Whether agents are permitted to access private/incognito windows.
pub fn allow_private_windows(policy: &PolicyConfig) -> bool {
    policy.mode == AgentSecurityMode::Unrestricted || policy.allow_private_windows
}

/// Effective list of blocked domains combining built-ins and user settings.
pub fn effective_blocked_domains(policy: &PolicyConfig) -> Vec<String> {
    merge_domain_lists(BUILTIN_BLOCKED_DOMAINS, &policy.blocked_domains)
}

/// Effective list of confirmation-required domains combining built-ins and user settings.
pub fn effective_confirm_domains(policy: &PolicyConfig) -> Vec<String> {
    merge_domain_lists(BUILTIN_CONFIRM_DOMAINS, &policy.confirm_domains)
}

fn merge_domain_lists(builtin: &[&str], custom: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(builtin.len() + custom.len());
    for entry in builtin
        .iter()
        .copied()
        .chain(custom.iter().map(String::as_str))
    {
        let Some(norm) = normalize_pattern(entry) else {
            continue;
        };
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn normalize_pattern(entry: &str) -> Option<String> {
    let host = extract_host(entry)?;
    let trimmed = host
        .strip_prefix("*.")
        .or_else(|| host.strip_prefix('.'))
        .unwrap_or(&host)
        .trim_end_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Extracts a normalized lowercase host (without port or trailing dot) from a
/// URL or bare host string. Returns `None` for non-network schemes such as
/// `file:`, `data:`, `javascript:`, `about:`, or `sedna:`.
fn extract_host(url_or_host: &str) -> Option<String> {
    let cleaned: String = url_or_host
        .trim_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control())
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if cleaned.is_empty() {
        return None;
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(&cleaned, "view-source:") {
        return extract_host(rest);
    }

    let authority = if let Some((scheme, rest)) = cleaned.split_once("://") {
        let scheme_lower = scheme.to_ascii_lowercase();
        if !matches!(
            scheme_lower.as_str(),
            "http" | "https" | "ws" | "wss" | "ftp"
        ) {
            return None;
        }
        rest.split(['/', '?', '#', '\\']).next().unwrap_or_default()
    } else if let Some((before_colon, after_colon)) = cleaned.split_once(':') {
        let is_port_only = !before_colon.is_empty()
            && !after_colon.is_empty()
            && after_colon
                .split(['/', '?', '#', '\\'])
                .next()
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !is_port_only && !before_colon.starts_with('[') {
            return None;
        }
        cleaned
            .split(['/', '?', '#', '\\'])
            .next()
            .unwrap_or_default()
    } else {
        cleaned
            .split(['/', '?', '#', '\\'])
            .next()
            .unwrap_or_default()
    };

    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = strip_port(host_port)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.find(']').map_or(host, |end| &host[..=end]);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

/// Returns `true` if `url_or_host` matches any pattern in `patterns` by exact
/// hostname or `.subdomain` suffix.
pub fn host_matches(url_or_host: &str, patterns: &[String]) -> bool {
    let Some(host) = extract_host(url_or_host) else {
        return false;
    };
    patterns.iter().any(|pattern| {
        let Some(pat) = normalize_pattern(pattern) else {
            return false;
        };
        host == pat
            || host
                .strip_suffix(pat.as_str())
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_tilde(raw_path: &str) -> PathBuf {
    if raw_path == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = raw_path.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw_path)
}

/// Canonicalizes `path` if it exists, or canonicalizes its nearest existing
/// ancestor and normalizes the remaining relative suffix.
fn canonicalize_with_fallback(path: &Path) -> Result<PathBuf, std::io::Error> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }

    let mut cur = path;
    let mut suffix = Vec::new();
    loop {
        if let Ok(canon_ancestor) = fs::canonicalize(cur) {
            let mut out = canon_ancestor;
            for comp in suffix.into_iter().rev() {
                if comp == "." {
                    continue;
                } else if comp == ".." {
                    out.pop();
                } else {
                    out.push(comp);
                }
            }
            return Ok(out);
        }

        let Some(name) = cur.file_name() else {
            return fs::canonicalize(path);
        };
        suffix.push(name.to_os_string());

        let Some(parent) = cur.parent() else {
            return fs::canonicalize(path);
        };
        if parent.as_os_str().is_empty() {
            let cwd = env::current_dir()?;
            let mut out = fs::canonicalize(cwd)?;
            for comp in suffix.into_iter().rev() {
                if comp == "." {
                    continue;
                } else if comp == ".." {
                    out.pop();
                } else {
                    out.push(comp);
                }
            }
            return Ok(out);
        }
        cur = parent;
    }
}

fn is_sensitive_filename(name: &str) -> bool {
    DENIED_EXACT_FILENAMES.contains(&name) || name.starts_with(".env.")
}

/// Checks whether an agent may read/upload `raw_path` under `mode`.
pub fn check_read_path(raw_path: &str, mode: AgentSecurityMode) -> PolicyDecision {
    if mode == AgentSecurityMode::Unrestricted {
        return PolicyDecision::Allow;
    }

    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return PolicyDecision::Deny {
            rule: "read_path_empty",
            message: "Refused empty file path.".to_string(),
        };
    }

    let expanded = expand_tilde(trimmed);
    let Ok(canonical) = canonicalize_with_fallback(&expanded) else {
        return PolicyDecision::Deny {
            rule: "read_path_invalid",
            message: format!("Cannot resolve path: {trimmed}"),
        };
    };

    if let Some(home) = home_dir() {
        let canon_home = fs::canonicalize(&home).unwrap_or(home);
        for subpath in DENIED_HOME_SUBPATHS {
            let denied = canon_home.join(subpath);
            let denied_canon = fs::canonicalize(&denied).unwrap_or(denied);
            if canonical.starts_with(&denied_canon) {
                return PolicyDecision::Deny {
                    rule: "read_path_sensitive_dir",
                    message: format!(
                        "Access denied: {} is inside protected directory ~/{subpath}.",
                        canonical.display()
                    ),
                };
            }
        }
    }

    if let Some(name) = canonical.file_name().and_then(|n| n.to_str()) {
        if is_sensitive_filename(name) {
            return PolicyDecision::Deny {
                rule: "read_path_sensitive_file",
                message: format!(
                    "Access denied: sensitive file `{name}` cannot be uploaded by agents."
                ),
            };
        }
    }

    let basename = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed);
    PolicyDecision::Confirm {
        rule: "upload_file",
        summary: format!("请求上传文件 {basename}"),
        detail: canonical.to_string_lossy().into_owned(),
    }
}

fn allowed_write_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        let downloads = home.join("Downloads");
        roots.push(fs::canonicalize(&downloads).unwrap_or(downloads));
    }
    let tmp = env::temp_dir();
    roots.push(fs::canonicalize(&tmp).unwrap_or(tmp));
    if let Some(orbit_dl) = env::var_os("ORBIT_DOWNLOAD_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(orbit_dl);
        roots.push(fs::canonicalize(&p).unwrap_or(p));
    }
    roots
}

fn has_git_component(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(name) if name == ".git"))
}

/// Checks whether an agent may write a file to `raw_path` under `mode`.
pub fn check_write_path(raw_path: &str, mode: AgentSecurityMode) -> PolicyDecision {
    if mode == AgentSecurityMode::Unrestricted {
        return PolicyDecision::Allow;
    }

    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return PolicyDecision::Deny {
            rule: "write_path_empty",
            message: "Refused empty write path.".to_string(),
        };
    }

    let expanded = expand_tilde(trimmed);
    if has_git_component(&expanded) {
        return PolicyDecision::Deny {
            rule: "write_path_git",
            message: format!("Refused write into .git directory: {trimmed}"),
        };
    }

    if let Some(name) = expanded.file_name().and_then(|n| n.to_str()) {
        if name.starts_with('.') {
            return PolicyDecision::Deny {
                rule: "write_path_dotfile",
                message: format!("Refused write to hidden dotfile `{name}`."),
            };
        }
    }

    let Ok(canonical) = canonicalize_with_fallback(&expanded) else {
        return PolicyDecision::Deny {
            rule: "write_path_invalid",
            message: format!("Cannot resolve write path: {trimmed}"),
        };
    };

    if has_git_component(&canonical) {
        return PolicyDecision::Deny {
            rule: "write_path_git",
            message: format!("Refused write into .git directory: {}", canonical.display()),
        };
    }

    if let Some(name) = canonical.file_name().and_then(|n| n.to_str()) {
        if name.starts_with('.') {
            return PolicyDecision::Deny {
                rule: "write_path_dotfile",
                message: format!("Refused write to hidden dotfile `{name}`."),
            };
        }
    }

    let roots = allowed_write_roots();
    if roots.iter().any(|root| canonical.starts_with(root)) {
        PolicyDecision::Allow
    } else {
        PolicyDecision::Deny {
            rule: "write_path_outside_allowed_dirs",
            message: format!(
                "Write denied: {} is outside ~/Downloads and temp directory.",
                canonical.display()
            ),
        }
    }
}

/// Returns `true` if `method` is a high-privilege CDP command that requires confirmation.
pub fn is_dangerous_cdp_method(method: &str) -> bool {
    matches!(
        method,
        "Network.getAllCookies"
            | "Network.getCookies"
            | "Network.setCookie"
            | "Network.setCookies"
            | "Target.createTarget"
            | "Page.addScriptToEvaluateOnNewDocument"
            | "Fetch.enable"
    ) || method.starts_with("Storage.")
        || method.starts_with("Browser.")
}

fn collect_target_urls<'a>(method: &str, params: &'a Value) -> Vec<&'a str> {
    let mut urls = Vec::new();
    match method {
        "open" | "navigate" => {
            if let Some(url) = params.get("url").and_then(Value::as_str) {
                urls.push(url);
            }
        }
        "fetch" => {
            if let Some(url) = params.get("url").and_then(Value::as_str) {
                urls.push(url);
            }
            if let Some(requests) = params.get("requests").and_then(Value::as_array) {
                for req in requests {
                    if let Some(url) = req.get("url").and_then(Value::as_str) {
                        urls.push(url);
                    }
                }
            }
        }
        "cdp" => {
            if let Some(url) = params
                .get("params")
                .and_then(|p| p.get("url"))
                .and_then(Value::as_str)
            {
                urls.push(url);
            }
        }
        _ => {}
    }
    urls
}

fn write_path_for_tool<'a>(method: &str, params: &'a Value) -> Option<&'a str> {
    match method {
        "screenshot" | "pdf" => params.get("path").and_then(Value::as_str),
        "fetch" | "wait_for_download" => params.get("save_as").and_then(Value::as_str),
        _ => None,
    }
}

/// Evaluates an agent tool call against the configured security policy.
pub fn evaluate_tool_call(
    policy: &PolicyConfig,
    method: &str,
    params: &Value,
    current_page_url: Option<&str>,
) -> PolicyDecision {
    let mode = policy.mode;
    if mode == AgentSecurityMode::Unrestricted {
        return PolicyDecision::Allow;
    }

    let blocked = effective_blocked_domains(policy);
    for url in collect_target_urls(method, params) {
        if host_matches(url, &blocked) {
            return PolicyDecision::Deny {
                rule: "blocked_domain",
                message: format!("Access to blocked domain denied: {url}"),
            };
        }
    }
    if let Some(page_url) = current_page_url {
        if host_matches(page_url, &blocked) {
            return PolicyDecision::Deny {
                rule: "blocked_domain",
                message: format!("Current page is on a blocked domain: {page_url}"),
            };
        }
    }

    if method == "upload" {
        if let Some(files) = params.get("files").and_then(Value::as_array) {
            let mut confirms = Vec::new();
            for file_val in files {
                let Some(path_str) = file_val.as_str() else {
                    continue;
                };
                match check_read_path(path_str, mode) {
                    deny @ PolicyDecision::Deny { .. } => return deny,
                    confirm @ PolicyDecision::Confirm { .. } => confirms.push(confirm),
                    PolicyDecision::Allow => {}
                }
            }
            if confirms.len() == 1 {
                return confirms.into_iter().next().unwrap();
            } else if confirms.len() > 1 {
                let details: Vec<String> = confirms
                    .iter()
                    .filter_map(|c| match c {
                        PolicyDecision::Confirm { detail, .. } => Some(detail.clone()),
                        _ => None,
                    })
                    .collect();
                return PolicyDecision::Confirm {
                    rule: "upload_file",
                    summary: format!("请求上传 {} 个文件", details.len()),
                    detail: details.join("\n"),
                };
            }
        }
    }

    if let Some(write_path) = write_path_for_tool(method, params) {
        if let deny @ PolicyDecision::Deny { .. } = check_write_path(write_path, mode) {
            return deny;
        }
    }

    if method == "cookies" {
        if let Some(action) = params.get("action").and_then(Value::as_str) {
            if matches!(action, "get" | "export_state" | "set" | "import_state") {
                return PolicyDecision::Confirm {
                    rule: "cookies_access",
                    summary: format!("请求执行 cookies.{action}"),
                    detail: params.to_string(),
                };
            }
        }
    }

    if method == "cdp" {
        if let Some(cdp_method) = params.get("method").and_then(Value::as_str) {
            if is_dangerous_cdp_method(cdp_method) {
                return PolicyDecision::Confirm {
                    rule: "dangerous_cdp",
                    summary: format!("请求执行高危 CDP 命令 {cdp_method}"),
                    detail: cdp_method.to_string(),
                };
            }
        }
    }

    if method == "extensions" && params.get("action").and_then(Value::as_str) == Some("set_enabled")
    {
        let ext_id = params
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        return PolicyDecision::Confirm {
            rule: "extension_set_enabled",
            summary: format!("请求更改扩展 {ext_id} 启用状态"),
            detail: params.to_string(),
        };
    }

    let acts = orbit_agent::tools::find_meta(method).is_some_and(|meta| meta.acts(params));

    if mode == AgentSecurityMode::Strict && acts {
        return PolicyDecision::Confirm {
            rule: "strict_mode_action",
            summary: format!("严格模式确认执行 {method}"),
            detail: current_page_url.unwrap_or_default().to_string(),
        };
    }

    if acts {
        if let Some(page_url) = current_page_url {
            let confirm_domains = effective_confirm_domains(policy);
            if host_matches(page_url, &confirm_domains) {
                return PolicyDecision::Confirm {
                    rule: "confirm_domain_action",
                    summary: format!("敏感域名操作确认: {method}"),
                    detail: page_url.to_string(),
                };
            }
        }
    }

    PolicyDecision::Allow
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    fn settings_with_mode(mode: AgentSecurityMode) -> PolicyConfig {
        PolicyConfig {
            mode,
            ..PolicyConfig::default()
        }
    }

    #[cfg(unix)]
    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("orbit_policy_test_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn host_matching_handles_urls_ports_trailing_dots_and_subdomains() {
        let patterns = vec!["1password.com".to_string(), "mail.google.com".to_string()];
        assert!(host_matches("https://1password.com/signin", &patterns));
        assert!(host_matches("https://my.1password.com:8443/app", &patterns));
        assert!(host_matches("mail.google.com.", &patterns));
        assert!(host_matches("SUB.MAIL.GOOGLE.COM:443", &patterns));
        assert!(!host_matches("https://not1password.com", &patterns));
        assert!(!host_matches(
            "https://evil-mail.google.com.attacker.test",
            &patterns
        ));
        assert!(!host_matches("file:///Users/test/.ssh/id_rsa", &patterns));
        assert!(!host_matches("about:blank", &patterns));
        assert!(!host_matches("sedna://settings", &patterns));
    }

    #[test]
    fn allow_private_windows_respects_mode_and_setting() {
        let mut s = settings_with_mode(AgentSecurityMode::Balanced);
        assert!(!allow_private_windows(&s));
        s.allow_private_windows = true;
        assert!(allow_private_windows(&s));

        let mut u = settings_with_mode(AgentSecurityMode::Unrestricted);
        u.allow_private_windows = false;
        assert!(allow_private_windows(&u));
    }

    // Unix paths: `$HOME`, `/` and a symlink. The path rules have no Windows
    // form yet.
    #[cfg(unix)]
    #[test]
    fn read_path_blocks_ssh_symlink_and_traversal() {
        let dir = temp_test_dir("read_symlink");
        if let Some(home) = home_dir() {
            let ssh_dir = home.join(".ssh");
            let link_path = dir.join("ssh_link");
            let _ = symlink(&ssh_dir, &link_path);
            let target = link_path.join("id_rsa");
            let decision = check_read_path(target.to_str().unwrap(), AgentSecurityMode::Balanced);
            assert!(
                matches!(decision, PolicyDecision::Deny { .. }),
                "expected Deny for symlink to ~/.ssh, got {decision:?}"
            );
        }

        let traversal = format!("{}/../../.env", dir.display());
        let decision = check_read_path(&traversal, AgentSecurityMode::Balanced);
        assert!(matches!(
            decision,
            PolicyDecision::Deny {
                rule: "read_path_sensitive_file",
                ..
            }
        ));

        let env_prod = dir.join(".env.production");
        let decision = check_read_path(env_prod.to_str().unwrap(), AgentSecurityMode::Strict);
        assert!(matches!(
            decision,
            PolicyDecision::Deny {
                rule: "read_path_sensitive_file",
                ..
            }
        ));

        let normal_file = dir.join("report.pdf");
        fs::write(&normal_file, b"pdf").unwrap();
        let decision = check_read_path(normal_file.to_str().unwrap(), AgentSecurityMode::Balanced);
        assert!(matches!(
            decision,
            PolicyDecision::Confirm {
                rule: "upload_file",
                ..
            }
        ));

        assert_eq!(
            check_read_path(env_prod.to_str().unwrap(), AgentSecurityMode::Unrestricted),
            PolicyDecision::Allow
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_path_allows_downloads_and_temp_and_blocks_dotfiles_and_git() {
        let dir = temp_test_dir("write");
        let ok_tmp = dir.join("capture.png");
        assert_eq!(
            check_write_path(ok_tmp.to_str().unwrap(), AgentSecurityMode::Balanced),
            PolicyDecision::Allow
        );

        if let Some(home) = home_dir() {
            let dl = home.join("Downloads").join("shot.png");
            assert_eq!(
                check_write_path(dl.to_str().unwrap(), AgentSecurityMode::Balanced),
                PolicyDecision::Allow
            );
        }

        let dotfile = dir.join(".bashrc");
        assert!(matches!(
            check_write_path(dotfile.to_str().unwrap(), AgentSecurityMode::Balanced),
            PolicyDecision::Deny {
                rule: "write_path_dotfile",
                ..
            }
        ));

        let git_hook = dir.join(".git").join("hooks").join("pre-commit");
        assert!(matches!(
            check_write_path(git_hook.to_str().unwrap(), AgentSecurityMode::Balanced),
            PolicyDecision::Deny {
                rule: "write_path_git",
                ..
            }
        ));

        let outside = "/etc/passwd";
        assert!(matches!(
            check_write_path(outside, AgentSecurityMode::Balanced),
            PolicyDecision::Deny {
                rule: "write_path_outside_allowed_dirs",
                ..
            }
        ));

        assert_eq!(
            check_write_path(outside, AgentSecurityMode::Unrestricted),
            PolicyDecision::Allow
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evaluate_tool_call_enforces_modes_and_rules() {
        let balanced = settings_with_mode(AgentSecurityMode::Balanced);
        let strict = settings_with_mode(AgentSecurityMode::Strict);
        let unrestricted = settings_with_mode(AgentSecurityMode::Unrestricted);

        // Blocked domain denied in Balanced/Strict, allowed in Unrestricted
        let open_blocked = json!({ "url": "https://vault.bitwarden.com/#/login" });
        assert!(matches!(
            evaluate_tool_call(&balanced, "open", &open_blocked, None),
            PolicyDecision::Deny {
                rule: "blocked_domain",
                ..
            }
        ));
        assert_eq!(
            evaluate_tool_call(&unrestricted, "open", &open_blocked, None),
            PolicyDecision::Allow
        );

        // Cookies get/export/set/import require Confirm; delete/clear do not in Balanced
        assert!(matches!(
            evaluate_tool_call(&balanced, "cookies", &json!({ "action": "get" }), None),
            PolicyDecision::Confirm {
                rule: "cookies_access",
                ..
            }
        ));
        assert_eq!(
            evaluate_tool_call(&balanced, "cookies", &json!({ "action": "clear" }), None),
            PolicyDecision::Allow
        );

        // Dangerous CDP requires Confirm; safe CDP allowed in Balanced
        assert!(matches!(
            evaluate_tool_call(
                &balanced,
                "cdp",
                &json!({ "method": "Network.getAllCookies" }),
                None
            ),
            PolicyDecision::Confirm {
                rule: "dangerous_cdp",
                ..
            }
        ));
        assert!(matches!(
            evaluate_tool_call(
                &balanced,
                "cdp",
                &json!({ "method": "Storage.getCookies" }),
                None
            ),
            PolicyDecision::Confirm {
                rule: "dangerous_cdp",
                ..
            }
        ));
        assert_eq!(
            evaluate_tool_call(
                &balanced,
                "cdp",
                &json!({ "method": "Page.getLayoutMetrics" }),
                None
            ),
            PolicyDecision::Allow
        );

        // Extensions set_enabled requires Confirm
        assert!(matches!(
            evaluate_tool_call(
                &balanced,
                "extensions",
                &json!({ "action": "set_enabled", "id": "ext1", "enabled": false }),
                None
            ),
            PolicyDecision::Confirm {
                rule: "extension_set_enabled",
                ..
            }
        ));

        // Strict mode confirms any acting tool, allows reading tools
        assert!(matches!(
            evaluate_tool_call(
                &strict,
                "click",
                &json!({ "ref": "@e1" }),
                Some("https://example.com")
            ),
            PolicyDecision::Confirm {
                rule: "strict_mode_action",
                ..
            }
        ));
        assert_eq!(
            evaluate_tool_call(&strict, "snapshot", &json!({}), Some("https://example.com")),
            PolicyDecision::Allow
        );

        // Balanced mode confirms acting tools on confirm domains, allows reading tools
        assert!(matches!(
            evaluate_tool_call(
                &balanced,
                "click",
                &json!({ "ref": "@e1" }),
                Some("https://mail.google.com/mail/u/0/")
            ),
            PolicyDecision::Confirm {
                rule: "confirm_domain_action",
                ..
            }
        ));
        assert_eq!(
            evaluate_tool_call(
                &balanced,
                "snapshot",
                &json!({}),
                Some("https://mail.google.com/mail/u/0/")
            ),
            PolicyDecision::Allow
        );
    }
}
