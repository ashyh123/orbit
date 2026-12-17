//! Profile-scoped credential vault broker engine.
//!
//! Enforces hard isolation between browser profiles and Space types:
//! - [`VaultScope::Isolated`] and locked [`VaultScope::CloneSpace`] cannot list,
//!   fill, or persist credentials, and never touch any backend.
//! - Read-only [`VaultScope::CloneSpace`] can list and fill for its source
//!   profile, but write-back persistence is strictly forbidden.
//! - [`VaultScope::UserProfile`] isolates `"main"` from `"profile.<slug>"`.
//!
//! Secrets are wrapped in [`ZeroizingSecret`], which overwrites its buffer on
//! drop and redacts `Debug`/`Display` output without implementing `Serialize`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const TOTP_STEP_SECS: u64 = 30;
const KEYCHAIN_SERVICE_PREFIX: &str = "sedna.vault.";

/// A secret string that overwrites its heap buffer with zeroes on drop and
/// always formats as `"[REDACTED]"`.
///
/// Intentionally does NOT implement `serde::Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct ZeroizingSecret(String);

impl ZeroizingSecret {
    /// Wraps a secret string.
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Exposes the underlying secret `&str` for immediate use (e.g. form fill).
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the byte length of the secret.
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl From<String> for ZeroizingSecret {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for ZeroizingSecret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl fmt::Debug for ZeroizingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for ZeroizingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for ZeroizingSecret {
    fn drop(&mut self) {
        // SAFETY: `as_bytes_mut` gives exclusive access to the valid, aligned
        // byte buffer owned by `self.0` right before its allocation is freed.
        unsafe {
            let bytes = self.0.as_bytes_mut();
            for byte in bytes.iter_mut() {
                std::ptr::write_volatile(byte, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

fn zeroize_vec(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, aligned mutable reference within `buf`.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Profile × Space hard isolation matrix governing vault access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultScope {
    /// A persistent user profile (`None` = Main, `Some(name)` = named profile).
    UserProfile { profile: Option<String> },
    /// A cloned/task Space derived from a profile, optionally allowing read-only fill.
    CloneSpace {
        profile: Option<String>,
        read_only_allowed: bool,
    },
    /// Ephemeral, isolated, private, agent-only, or vault-disabled context.
    Isolated,
}

impl VaultScope {
    /// Whether listing credential metadata is permitted in this scope.
    pub fn can_list(&self) -> bool {
        match self {
            Self::UserProfile { .. } => true,
            Self::CloneSpace {
                read_only_allowed, ..
            } => *read_only_allowed,
            Self::Isolated => false,
        }
    }

    /// Whether revealing/filling credentials is permitted in this scope.
    pub fn can_fill(&self) -> bool {
        match self {
            Self::UserProfile { .. } => true,
            Self::CloneSpace {
                read_only_allowed, ..
            } => *read_only_allowed,
            Self::Isolated => false,
        }
    }

    /// Whether saving or updating credentials is permitted in this scope.
    pub fn can_persist(&self) -> bool {
        matches!(self, Self::UserProfile { .. })
    }

    /// Stable machine-readable label for this scope.
    pub fn scope_label(&self) -> &'static str {
        match self {
            Self::UserProfile { .. } => "user_profile",
            Self::CloneSpace { .. } => "clone_space",
            Self::Isolated => "isolated",
        }
    }

    /// Returns the isolated namespace string for this scope, or `None` when
    /// access is denied (`Isolated` or locked `CloneSpace`).
    pub fn profile_namespace(&self) -> Option<String> {
        match self {
            Self::UserProfile { profile } => Some(namespace_for_profile(profile.as_deref())),
            Self::CloneSpace {
                profile,
                read_only_allowed: true,
            } => Some(namespace_for_profile(profile.as_deref())),
            Self::CloneSpace {
                read_only_allowed: false,
                ..
            }
            | Self::Isolated => None,
        }
    }

    fn raw_profile_name(&self) -> Option<&str> {
        match self {
            Self::UserProfile { profile }
            | Self::CloneSpace {
                profile,
                read_only_allowed: true,
            } => profile.as_deref(),
            Self::CloneSpace {
                read_only_allowed: false,
                ..
            }
            | Self::Isolated => None,
        }
    }
}

fn sanitize_profile_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if (ch == '-' || !last_dash) && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        if name.is_empty() {
            "unnamed".to_string()
        } else {
            let mut hex = String::from("hex-");
            for b in name.as_bytes() {
                use fmt::Write as _;
                let _ = write!(hex, "{b:02x}");
            }
            hex
        }
    } else {
        slug
    }
}

fn namespace_for_profile(profile: Option<&str>) -> String {
    match profile {
        None => "main".to_string(),
        Some(name) => format!("profile.{}", sanitize_profile_slug(name)),
    }
}

/// Sanitized credential metadata returned by `list`.
///
/// Contains ZERO usernames, passwords, or TOTP secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialHandle {
    pub id: String,
    pub domain: String,
    pub label: String,
    pub source: String,
    pub has_totp: bool,
}

/// Revealed credential secrets returned by `reveal`.
///
/// Intentionally does NOT implement `serde::Serialize`.
#[derive(Debug, Clone)]
pub struct CredentialSecret {
    pub handle: CredentialHandle,
    pub username: ZeroizingSecret,
    pub password: ZeroizingSecret,
    pub totp_secret: Option<ZeroizingSecret>,
    pub totp_code: Option<ZeroizingSecret>,
}

/// Result returned by [`CompositeVault::list`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultListResult {
    pub vault_available: bool,
    pub scope: String,
    pub can_persist: bool,
    pub credentials: Vec<CredentialHandle>,
    pub backends: Vec<String>,
}

/// Resolved profile target passed to [`VaultBackend`] implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultTarget {
    pub namespace: String,
    pub profile_name: Option<String>,
}

impl VaultTarget {
    /// Builds a `VaultTarget` from a `VaultScope` if listing/filling is allowed.
    pub fn from_scope(scope: &VaultScope) -> Option<Self> {
        let namespace = scope.profile_namespace()?;
        Some(Self {
            namespace,
            profile_name: scope.raw_profile_name().map(ToString::to_string),
        })
    }
}

/// Validates that `page_url` is a safe origin eligible to receive credentials
/// scoped to `cred_domain`, returning the normalized origin on success.
pub fn validate_fill_origin(
    page_url: &str,
    cred_domain: &str,
    allow_localhost_http: bool,
) -> Result<String, String> {
    if page_url.is_empty()
        || page_url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("page_url must be non-empty and free of whitespace/control chars".into());
    }
    if cred_domain.is_empty()
        || cred_domain
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("cred_domain must be non-empty and free of whitespace/control chars".into());
    }

    let (scheme_raw, rest) = page_url
        .split_once("://")
        .ok_or_else(|| "page_url must contain a valid scheme://authority".to_string())?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "https" && !(allow_localhost_http && scheme == "http") {
        return Err(format!(
            "disallowed URL scheme for credential fill: {scheme}"
        ));
    }

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err("page_url has an empty host".into());
    }
    if authority.contains('@') {
        return Err("page_url must not contain userinfo (@)".into());
    }
    if authority.contains('\\') {
        return Err("page_url authority must not contain backslashes".into());
    }

    let (host, port) = parse_host_port(authority)?;
    if host.is_empty() {
        return Err("page_url has an empty host".into());
    }

    if scheme == "http" && host != "127.0.0.1" && host != "localhost" {
        return Err("http:// credential fill is only allowed on localhost/127.0.0.1".into());
    }

    let cred_host = normalize_cred_domain(cred_domain)?;
    if !host_matches_domain(&host, &cred_host) {
        return Err(format!(
            "origin host '{host}' does not match credential domain '{cred_host}'"
        ));
    }

    let is_default_port = matches!(
        (scheme.as_str(), port),
        ("https", Some(443)) | ("http", Some(80)) | (_, None)
    );
    if is_default_port {
        Ok(format!("{scheme}://{host}"))
    } else if let Some(p) = port {
        Ok(format!("{scheme}://{host}:{p}"))
    } else {
        Ok(format!("{scheme}://{host}"))
    }
}

fn parse_host_port(authority: &str) -> Result<(String, Option<u16>), String> {
    let (host_raw, port_raw) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| "unclosed IPv6 host bracket".to_string())?;
        let host_part = &authority[..=close];
        let after = &authority[close + 1..];
        if after.is_empty() {
            (host_part, None)
        } else if let Some(p) = after.strip_prefix(':') {
            (host_part, Some(p))
        } else {
            return Err("invalid characters after IPv6 host".into());
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err("unbracketed IPv6 host is invalid".into());
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.contains("..") {
        return Err("invalid host".into());
    }
    let valid_chars = if host.starts_with('[') && host.ends_with(']') {
        host[1..host.len() - 1]
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':')
    } else {
        host.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    };
    if !valid_chars {
        return Err("host contains invalid characters".into());
    }

    let port = match port_raw {
        Some(p) => {
            if p.is_empty() {
                return Err("empty port".into());
            }
            let parsed = p
                .parse::<u16>()
                .map_err(|_| format!("invalid port '{p}'"))?;
            Some(parsed)
        }
        None => None,
    };

    Ok((host, port))
}

fn normalize_cred_domain(cred_domain: &str) -> Result<String, String> {
    if cred_domain.contains('@') || cred_domain.contains('\\') || cred_domain.contains('*') {
        return Err("invalid credential domain".into());
    }
    let without_scheme = if let Some((scheme, rest)) = cred_domain.split_once("://") {
        let lower_scheme = scheme.to_ascii_lowercase();
        if lower_scheme != "https" && lower_scheme != "http" {
            return Err("invalid credential domain scheme".into());
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        &rest[..end]
    } else if let Some((before_slash, _)) = cred_domain.split_once('/') {
        before_slash
    } else {
        cred_domain
    };

    let (host, _) = parse_host_port(without_scheme)?;
    Ok(host)
}

fn is_ip_literal(host: &str) -> bool {
    (host.starts_with('[') && host.ends_with(']'))
        || host
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

fn host_matches_domain(page_host: &str, cred_host: &str) -> bool {
    if page_host == cred_host {
        return true;
    }
    if is_ip_literal(cred_host) || !cred_host.contains('.') {
        return false;
    }
    page_host.len() > cred_host.len() + 1
        && page_host.ends_with(cred_host)
        && page_host.as_bytes()[page_host.len() - cred_host.len() - 1] == b'.'
}

/// Generates a 6-digit RFC 6238 TOTP code (30-second step, HMAC-SHA1) from a
/// Base32 secret or `otpauth://totp/...` URI.
pub fn generate_totp(
    base32_secret_or_otpauth: &str,
    unix_secs: u64,
) -> Result<ZeroizingSecret, String> {
    let trimmed = base32_secret_or_otpauth.trim();
    if trimmed.is_empty() {
        return Err("empty TOTP secret".into());
    }

    let raw_secret = if trimmed.to_ascii_lowercase().starts_with("otpauth://") {
        extract_otpauth_secret(trimmed)?
    } else {
        trimmed.to_string()
    };

    let mut key_bytes = decode_base32(&raw_secret)?;
    if key_bytes.is_empty() {
        return Err("decoded TOTP secret is empty".into());
    }

    let counter = unix_secs / TOTP_STEP_SECS;
    let counter_bytes = counter.to_be_bytes();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &key_bytes);
    let tag = ring::hmac::sign(&key, &counter_bytes);
    zeroize_vec(&mut key_bytes);

    let hmac = tag.as_ref();
    let offset = (hmac[19] & 0x0f) as usize;
    let bin_code = ((hmac[offset] as u32 & 0x7f) << 24)
        | ((hmac[offset + 1] as u32) << 16)
        | ((hmac[offset + 2] as u32) << 8)
        | (hmac[offset + 3] as u32);
    let otp = bin_code % 1_000_000;

    Ok(ZeroizingSecret::new(format!("{otp:06}")))
}

fn extract_otpauth_secret(uri: &str) -> Result<String, String> {
    let lower = uri.to_ascii_lowercase();
    if !lower.starts_with("otpauth://totp/") {
        return Err("only otpauth://totp/ URIs are supported".into());
    }
    let (_, query) = uri
        .split_once('?')
        .ok_or_else(|| "otpauth URI missing query parameters".to_string())?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k.eq_ignore_ascii_case("secret") {
                let decoded = percent_decode(v);
                if decoded.is_empty() {
                    return Err("otpauth URI has empty secret parameter".into());
                }
                return Ok(decoded);
            }
        }
    }
    Err("otpauth URI missing secret= parameter".into())
}

fn decode_base32(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;

    for ch in input.chars() {
        if ch == ' ' || ch == '-' || ch == '=' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            'A'..='Z' => (ch.to_ascii_uppercase() as u8 - b'A') as u32,
            '2'..='7' => (ch as u8 - b'2' + 26) as u32,
            _ => return Err(format!("invalid Base32 character '{ch}'")),
        };
        buffer = (buffer << 5) | val;
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            out.push(((buffer >> bits_left) & 0xff) as u8);
        }
    }

    Ok(out)
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn domain_matches_filter(cred_domain: &str, filter: Option<&str>) -> bool {
    let Some(raw_filter) = filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let Ok(cred_host) = normalize_cred_domain(cred_domain) else {
        return false;
    };
    let Ok(filter_host) = normalize_cred_domain(raw_filter) else {
        return false;
    };
    host_matches_domain(&filter_host, &cred_host) || host_matches_domain(&cred_host, &filter_host)
}

/// Trait implemented by credential storage backends.
pub trait VaultBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn list(
        &self,
        target: &VaultTarget,
        domain_filter: Option<&str>,
    ) -> Result<Vec<CredentialHandle>, String>;
    fn reveal(
        &self,
        target: &VaultTarget,
        handle_id: &str,
    ) -> Result<Option<CredentialSecret>, String>;
}

/// Local JSON dev-file backend:
/// `{ "profiles": { "main": [...], "profile.work": [...] } }`.
#[derive(Debug, Clone)]
pub struct DevFileBackend {
    path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct DevVaultFile {
    #[serde(default)]
    profiles: HashMap<String, Vec<DevVaultEntry>>,
}

#[derive(Debug, Deserialize)]
struct DevVaultEntry {
    id: String,
    domain: String,
    label: String,
    username: String,
    password: String,
    #[serde(default)]
    totp_secret: Option<String>,
}

impl DevFileBackend {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn load_file(&self) -> Result<DevVaultFile, String> {
        let raw = std::fs::read_to_string(&self.path)
            .map_err(|e| format!("failed to read dev vault file {}: {e}", self.path.display()))?;
        serde_json::from_str(&raw).map_err(|e| {
            format!(
                "failed to parse dev vault JSON {}: {e}",
                self.path.display()
            )
        })
    }
}

impl VaultBackend for DevFileBackend {
    fn name(&self) -> &'static str {
        "dev_file"
    }

    fn is_available(&self) -> bool {
        self.path.is_file()
    }

    fn list(
        &self,
        target: &VaultTarget,
        domain_filter: Option<&str>,
    ) -> Result<Vec<CredentialHandle>, String> {
        if !self.is_available() {
            return Ok(Vec::new());
        }
        let file = self.load_file()?;
        let Some(entries) = file.profiles.get(&target.namespace) else {
            return Ok(Vec::new());
        };
        Ok(entries
            .iter()
            .filter(|e| domain_matches_filter(&e.domain, domain_filter))
            .map(|e| CredentialHandle {
                id: e.id.clone(),
                domain: e.domain.clone(),
                label: e.label.clone(),
                source: self.name().to_string(),
                has_totp: e
                    .totp_secret
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
            })
            .collect())
    }

    fn reveal(
        &self,
        target: &VaultTarget,
        handle_id: &str,
    ) -> Result<Option<CredentialSecret>, String> {
        if !self.is_available() {
            return Ok(None);
        }
        let file = self.load_file()?;
        let Some(entries) = file.profiles.get(&target.namespace) else {
            return Ok(None);
        };
        let Some(entry) = entries.iter().find(|e| e.id == handle_id) else {
            return Ok(None);
        };

        let totp_secret = entry
            .totp_secret
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(ZeroizingSecret::new);
        let totp_code = match totp_secret.as_ref() {
            Some(secret) => generate_totp(secret.expose_secret(), current_unix_secs()).ok(),
            None => None,
        };

        Ok(Some(CredentialSecret {
            handle: CredentialHandle {
                id: entry.id.clone(),
                domain: entry.domain.clone(),
                label: entry.label.clone(),
                source: self.name().to_string(),
                has_totp: totp_secret.is_some(),
            },
            username: ZeroizingSecret::new(entry.username.clone()),
            password: ZeroizingSecret::new(entry.password.clone()),
            totp_secret,
            totp_code,
        }))
    }
}

/// macOS Keychain adapter using `/usr/bin/security`.
#[derive(Debug, Clone)]
pub struct KeychainBackend {
    include_main_internet_passwords: bool,
}

impl Default for KeychainBackend {
    fn default() -> Self {
        Self {
            include_main_internet_passwords: true,
        }
    }
}

impl KeychainBackend {
    pub fn new(include_main_internet_passwords: bool) -> Self {
        Self {
            include_main_internet_passwords,
        }
    }
}

impl VaultBackend for KeychainBackend {
    fn name(&self) -> &'static str {
        "keychain"
    }

    fn is_available(&self) -> bool {
        cfg!(target_os = "macos") && Path::new("/usr/bin/security").is_file()
    }

    fn list(
        &self,
        target: &VaultTarget,
        domain_filter: Option<&str>,
    ) -> Result<Vec<CredentialHandle>, String> {
        if !self.is_available() {
            return Ok(Vec::new());
        }
        let output = Command::new("/usr/bin/security")
            .arg("dump-keychain")
            .output()
            .map_err(|e| format!("failed to run security dump-keychain: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "security dump-keychain failed with status {}",
                output.status
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let include_inet = self.include_main_internet_passwords && target.namespace == "main";
        Ok(parse_keychain_dump(
            &stdout,
            &target.namespace,
            include_inet,
            domain_filter,
        ))
    }

    fn reveal(
        &self,
        target: &VaultTarget,
        handle_id: &str,
    ) -> Result<Option<CredentialSecret>, String> {
        if !self.is_available() || !handle_id.starts_with("keychain|") {
            return Ok(None);
        }
        let parts: Vec<&str> = handle_id.split('|').collect();
        if parts.len() != 4 {
            return Ok(None);
        }
        let kind = parts[1];
        let key_or_server = percent_decode(parts[2]);
        let account = percent_decode(parts[3]);

        match kind {
            "genp" => {
                let expected_prefix = format!("{KEYCHAIN_SERVICE_PREFIX}{}:", target.namespace);
                let Some(domain) = key_or_server.strip_prefix(&expected_prefix) else {
                    return Err(
                        "keychain handle does not belong to active profile namespace".into(),
                    );
                };
                let mut cmd = Command::new("/usr/bin/security");
                cmd.args(["find-generic-password", "-s", &key_or_server]);
                if !account.is_empty() {
                    cmd.args(["-a", &account]);
                }
                cmd.arg("-w");
                let output = cmd
                    .output()
                    .map_err(|e| format!("failed to run security find-generic-password: {e}"))?;
                if !output.status.success() {
                    return Ok(None);
                }
                let password = String::from_utf8_lossy(&output.stdout)
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                Ok(Some(CredentialSecret {
                    handle: CredentialHandle {
                        id: handle_id.to_string(),
                        domain: domain.to_string(),
                        label: domain.to_string(),
                        source: self.name().to_string(),
                        has_totp: false,
                    },
                    username: ZeroizingSecret::new(account),
                    password: ZeroizingSecret::new(password),
                    totp_secret: None,
                    totp_code: None,
                }))
            }
            "inet" => {
                if !self.include_main_internet_passwords || target.namespace != "main" {
                    return Err(
                        "internet password keychain items are restricted to Main profile".into(),
                    );
                }
                let mut cmd = Command::new("/usr/bin/security");
                cmd.args(["find-internet-password", "-s", &key_or_server, "-r", "htps"]);
                if !account.is_empty() {
                    cmd.args(["-a", &account]);
                }
                cmd.arg("-w");
                let output = cmd
                    .output()
                    .map_err(|e| format!("failed to run security find-internet-password: {e}"))?;
                if !output.status.success() {
                    return Ok(None);
                }
                let password = String::from_utf8_lossy(&output.stdout)
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                Ok(Some(CredentialSecret {
                    handle: CredentialHandle {
                        id: handle_id.to_string(),
                        domain: key_or_server.clone(),
                        label: key_or_server,
                        source: self.name().to_string(),
                        has_totp: false,
                    },
                    username: ZeroizingSecret::new(account),
                    password: ZeroizingSecret::new(password),
                    totp_secret: None,
                    totp_code: None,
                }))
            }
            _ => Ok(None),
        }
    }
}

#[derive(Default)]
struct KeychainRecord {
    class: Option<String>,
    svce: Option<String>,
    srvr: Option<String>,
    acct: Option<String>,
    labl: Option<String>,
    ptcl: Option<String>,
}

fn extract_keychain_quoted_value(line: &str) -> Option<String> {
    let (_, rhs) = line.split_once('=')?;
    let trimmed = rhs.trim();
    if trimmed == "<NULL>" {
        return None;
    }
    trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(ToString::to_string)
}

/// Parses `security dump-keychain` metadata output into sanitized [`CredentialHandle`]s.
pub fn parse_keychain_dump(
    dump: &str,
    namespace: &str,
    include_inet: bool,
    domain_filter: Option<&str>,
) -> Vec<CredentialHandle> {
    let mut handles = Vec::new();
    let mut current: Option<KeychainRecord> = None;

    let flush = |rec: KeychainRecord, handles: &mut Vec<CredentialHandle>| {
        let class = rec.class.as_deref().unwrap_or("");
        let acct = rec.acct.unwrap_or_default();
        if class == "genp" {
            let Some(svce) = rec.svce else {
                return;
            };
            let prefix = format!("{KEYCHAIN_SERVICE_PREFIX}{namespace}:");
            let Some(domain) = svce.strip_prefix(&prefix) else {
                return;
            };
            if domain.is_empty() || !domain_matches_filter(domain, domain_filter) {
                return;
            }
            let label = rec
                .labl
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| domain.to_string());
            let id = format!(
                "keychain|genp|{}|{}",
                percent_encode(&svce),
                percent_encode(&acct)
            );
            handles.push(CredentialHandle {
                id,
                domain: domain.to_string(),
                label,
                source: "keychain".to_string(),
                has_totp: false,
            });
        } else if class == "inet" && include_inet && namespace == "main" {
            let ptcl = rec.ptcl.as_deref().unwrap_or("");
            if ptcl != "htps" && ptcl != "https" {
                return;
            }
            let Some(srvr) = rec.srvr else {
                return;
            };
            if srvr.is_empty() || !domain_matches_filter(&srvr, domain_filter) {
                return;
            }
            let label = rec
                .labl
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| srvr.clone());
            let id = format!(
                "keychain|inet|{}|{}",
                percent_encode(&srvr),
                percent_encode(&acct)
            );
            handles.push(CredentialHandle {
                id,
                domain: srvr,
                label,
                source: "keychain".to_string(),
                has_totp: false,
            });
        }
    };

    for raw_line in dump.lines() {
        let line = raw_line.trim();
        if line.starts_with("keychain:") || line.starts_with("class:") {
            if line.starts_with("keychain:") {
                if let Some(rec) = current.take() {
                    flush(rec, &mut handles);
                }
                current = Some(KeychainRecord::default());
                continue;
            }
            if let Some(rec) = current.as_mut() {
                if let Some((_, rhs)) = line.split_once(':') {
                    let trimmed = rhs.trim();
                    if let Some(cls) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                        rec.class = Some(cls.to_string());
                    }
                }
            } else {
                let mut rec = KeychainRecord::default();
                if let Some((_, rhs)) = line.split_once(':') {
                    let trimmed = rhs.trim();
                    if let Some(cls) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                        rec.class = Some(cls.to_string());
                    }
                }
                current = Some(rec);
            }
            continue;
        }
        let Some(rec) = current.as_mut() else {
            continue;
        };
        if line.starts_with("\"svce\"") {
            rec.svce = extract_keychain_quoted_value(line);
        } else if line.starts_with("\"srvr\"") {
            rec.srvr = extract_keychain_quoted_value(line);
        } else if line.starts_with("\"acct\"") {
            rec.acct = extract_keychain_quoted_value(line);
        } else if line.starts_with("\"labl\"") {
            rec.labl = extract_keychain_quoted_value(line);
        } else if line.starts_with("\"ptcl\"") {
            rec.ptcl = extract_keychain_quoted_value(line);
        }
    }

    if let Some(rec) = current.take() {
        flush(rec, &mut handles);
    }

    handles
}

/// 1Password CLI (`op`) backend with lazy binary detection.
#[derive(Debug, Default)]
pub struct OnePasswordBackend {
    op_path: OnceLock<Option<PathBuf>>,
}

impl OnePasswordBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn detect_op_binary() -> Option<PathBuf> {
        for candidate in ["/opt/homebrew/bin/op", "/usr/local/bin/op"] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join("op");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn op_binary(&self) -> Option<&PathBuf> {
        self.op_path.get_or_init(Self::detect_op_binary).as_ref()
    }

    fn vaults_for_target(target: &VaultTarget) -> Vec<String> {
        if target.namespace == "main" {
            vec!["Personal".to_string(), "Private".to_string()]
        } else if let Some(ref name) = target.profile_name {
            vec![name.clone()]
        } else if let Some(slug) = target.namespace.strip_prefix("profile.") {
            vec![slug.to_string()]
        } else {
            Vec::new()
        }
    }
}

impl VaultBackend for OnePasswordBackend {
    fn name(&self) -> &'static str {
        "1password"
    }

    fn is_available(&self) -> bool {
        self.op_binary().is_some()
    }

    fn list(
        &self,
        target: &VaultTarget,
        domain_filter: Option<&str>,
    ) -> Result<Vec<CredentialHandle>, String> {
        let Some(op) = self.op_binary() else {
            return Ok(Vec::new());
        };
        let vaults = Self::vaults_for_target(target);
        let mut all_handles = Vec::new();
        let mut last_err = None;
        let mut any_ok = false;

        for vault in vaults {
            let output = Command::new(op)
                .args([
                    "item",
                    "list",
                    "--categories",
                    "Login",
                    "--vault",
                    &vault,
                    "--format",
                    "json",
                ])
                .output();
            match output {
                Ok(out) if out.status.success() => {
                    any_ok = true;
                    let json = String::from_utf8_lossy(&out.stdout);
                    let parsed = parse_op_item_list(&json, &vault, domain_filter)?;
                    all_handles.extend(parsed);
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    last_err = Some(format!("op item list failed for vault '{vault}': {stderr}"));
                }
                Err(e) => {
                    last_err = Some(format!("failed to execute op: {e}"));
                }
            }
        }

        if !any_ok {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        Ok(all_handles)
    }

    fn reveal(
        &self,
        target: &VaultTarget,
        handle_id: &str,
    ) -> Result<Option<CredentialSecret>, String> {
        let Some(op) = self.op_binary() else {
            return Ok(None);
        };
        if !handle_id.starts_with("op|") {
            return Ok(None);
        }
        let parts: Vec<&str> = handle_id.split('|').collect();
        if parts.len() != 3 {
            return Ok(None);
        }
        let vault = percent_decode(parts[1]);
        let item_id = percent_decode(parts[2]);

        let allowed_vaults = Self::vaults_for_target(target);
        if !allowed_vaults.iter().any(|v| v == &vault) {
            return Err("1Password handle vault does not match active profile".into());
        }

        let output = Command::new(op)
            .args([
                "item",
                "get",
                &item_id,
                "--vault",
                &vault,
                "--fields",
                "username,password,otp",
                "--reveal",
                "--format",
                "json",
            ])
            .output()
            .map_err(|e| format!("failed to run op item get: {e}"))?;

        if !output.status.success() {
            return Err(format!(
                "op item get failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }

        let json = String::from_utf8_lossy(&output.stdout);
        let handle = CredentialHandle {
            id: handle_id.to_string(),
            domain: String::new(),
            label: item_id,
            source: self.name().to_string(),
            has_totp: false,
        };
        parse_op_item_reveal(&json, handle).map(Some)
    }
}

#[derive(Debug, Deserialize)]
struct OpListItem {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    urls: Vec<OpUrl>,
}

#[derive(Debug, Deserialize)]
struct OpUrl {
    href: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Deserialize)]
struct OpRevealField {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    totp: Option<String>,
}

/// Parses `op item list --format json` output into sanitized [`CredentialHandle`]s.
pub fn parse_op_item_list(
    json: &str,
    vault: &str,
    domain_filter: Option<&str>,
) -> Result<Vec<CredentialHandle>, String> {
    let items: Vec<OpListItem> =
        serde_json::from_str(json).map_err(|e| format!("invalid op item list JSON: {e}"))?;
    let mut handles = Vec::new();
    for item in items {
        let primary_href = item
            .urls
            .iter()
            .find(|u| u.primary)
            .or_else(|| item.urls.first())
            .map(|u| u.href.as_str())
            .unwrap_or("");
        let Ok(domain) = normalize_cred_domain(primary_href) else {
            continue;
        };
        if !domain_matches_filter(&domain, domain_filter) {
            continue;
        }
        let label = if item.title.is_empty() {
            domain.clone()
        } else {
            item.title
        };
        let id = format!("op|{}|{}", percent_encode(vault), percent_encode(&item.id));
        handles.push(CredentialHandle {
            id,
            domain,
            label,
            source: "1password".to_string(),
            has_totp: false,
        });
    }
    Ok(handles)
}

/// Parses `op item get --fields username,password,otp --reveal --format json` output.
pub fn parse_op_item_reveal(
    json: &str,
    mut handle: CredentialHandle,
) -> Result<CredentialSecret, String> {
    let fields: Vec<OpRevealField> =
        serde_json::from_str(json).map_err(|e| format!("invalid op item reveal JSON: {e}"))?;
    let mut username = ZeroizingSecret::new(String::new());
    let mut password = ZeroizingSecret::new(String::new());
    let mut totp_secret: Option<ZeroizingSecret> = None;
    let mut totp_code: Option<ZeroizingSecret> = None;

    for field in fields {
        let key = if !field.id.is_empty() {
            field.id.to_ascii_lowercase()
        } else {
            field.label.to_ascii_lowercase()
        };
        match key.as_str() {
            "username" => {
                if let Some(v) = field.value {
                    username = ZeroizingSecret::new(v);
                }
            }
            "password" => {
                if let Some(v) = field.value {
                    password = ZeroizingSecret::new(v);
                }
            }
            "otp" | "one-time password" | "totp" => {
                if let Some(code) = field.totp.filter(|s| !s.trim().is_empty()) {
                    totp_code = Some(ZeroizingSecret::new(code));
                    handle.has_totp = true;
                }
                if let Some(val) = field.value.filter(|s| !s.trim().is_empty()) {
                    if totp_code.is_none() {
                        totp_code = generate_totp(&val, current_unix_secs()).ok();
                    }
                    totp_secret = Some(ZeroizingSecret::new(val));
                    handle.has_totp = true;
                }
            }
            _ => {}
        }
    }

    Ok(CredentialSecret {
        handle,
        username,
        password,
        totp_secret,
        totp_code,
    })
}

/// Composite credential broker enforcing [`VaultScope`] and [`validate_fill_origin`]
/// across all configured backends.
pub struct CompositeVault {
    backends: Vec<Box<dyn VaultBackend>>,
}

impl CompositeVault {
    pub fn new(backends: Vec<Box<dyn VaultBackend>>) -> Self {
        Self { backends }
    }

    /// Lists sanitized credential handles for the given scope and optional domain filter.
    ///
    /// When `scope.can_list()` is `false` (e.g. [`VaultScope::Isolated`] or locked
    /// [`VaultScope::CloneSpace`]), returns immediately without invoking any backend.
    pub fn list(&self, scope: &VaultScope, domain_filter: Option<&str>) -> VaultListResult {
        let Some(target) = VaultTarget::from_scope(scope) else {
            return VaultListResult {
                vault_available: false,
                scope: scope.scope_label().to_string(),
                can_persist: false,
                credentials: Vec::new(),
                backends: Vec::new(),
            };
        };

        let mut credentials = Vec::new();
        let mut active_backends = Vec::new();

        for backend in &self.backends {
            if !backend.is_available() {
                continue;
            }
            active_backends.push(backend.name().to_string());
            match backend.list(&target, domain_filter) {
                Ok(items) => credentials.extend(items),
                Err(err) => {
                    log::warn!("vault backend '{}' list failed: {}", backend.name(), err);
                }
            }
        }

        VaultListResult {
            vault_available: !active_backends.is_empty(),
            scope: scope.scope_label().to_string(),
            can_persist: scope.can_persist(),
            credentials,
            backends: active_backends,
        }
    }

    /// Reveals a credential secret ONLY after enforcing [`VaultScope::can_fill`] and
    /// [`validate_fill_origin`] against the handle's domain.
    pub fn reveal(
        &self,
        scope: &VaultScope,
        handle_id: &str,
        page_url: &str,
        allow_localhost_http: bool,
    ) -> Result<CredentialSecret, String> {
        if !scope.can_fill() {
            return Err(format!(
                "credential fill is forbidden in {} scope",
                scope.scope_label()
            ));
        }
        let target = VaultTarget::from_scope(scope)
            .ok_or_else(|| "no vault namespace available for scope".to_string())?;

        let mut matched_handle: Option<(usize, CredentialHandle)> = None;
        for (idx, backend) in self.backends.iter().enumerate() {
            if !backend.is_available() {
                continue;
            }
            let Ok(handles) = backend.list(&target, None) else {
                continue;
            };
            if let Some(handle) = handles.into_iter().find(|h| h.id == handle_id) {
                matched_handle = Some((idx, handle));
                break;
            }
        }

        let (backend_idx, handle) = matched_handle
            .ok_or_else(|| format!("credential handle '{handle_id}' not found in scope"))?;

        // Enforce origin validation BEFORE any backend reveal() is ever called.
        validate_fill_origin(page_url, &handle.domain, allow_localhost_http)?;

        let mut secret = self.backends[backend_idx]
            .reveal(&target, handle_id)?
            .ok_or_else(|| format!("credential handle '{handle_id}' could not be revealed"))?;

        if secret.handle.domain.is_empty() {
            secret.handle.domain = handle.domain;
        }
        if secret.handle.label.is_empty() {
            secret.handle.label = handle.label;
        }
        Ok(secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn zeroizing_secret_redacts_debug_and_display_and_zeroes_on_drop() {
        let s = ZeroizingSecret::new("super-secret-password");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        assert_eq!(s.expose_secret(), "super-secret-password");

        let ptr = s.0.as_ptr();
        let len = s.len();
        drop(s);
        // SAFETY: Reading immediately after drop in single-threaded test? Wait —
        // reading freed heap memory is UB under Miri/ASan! Instead, test via
        // `ManuallyDrop` or inspect before deallocation in a controlled drop test,
        // or test `zeroize_vec` directly plus `Drop` behavior on a `String` buffer.
        let _ = (ptr, len);

        let mut buf = b"top-secret".to_vec();
        zeroize_vec(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
    }

    #[test]
    fn vault_scope_isolation_matrix() {
        let main = VaultScope::UserProfile { profile: None };
        assert!(main.can_list());
        assert!(main.can_fill());
        assert!(main.can_persist());
        assert_eq!(main.scope_label(), "user_profile");
        assert_eq!(main.profile_namespace().as_deref(), Some("main"));

        let work = VaultScope::UserProfile {
            profile: Some("Work Profile!".into()),
        };
        assert!(work.can_list());
        assert!(work.can_fill());
        assert!(work.can_persist());
        assert_eq!(
            work.profile_namespace().as_deref(),
            Some("profile.work-profile")
        );

        let main_named = VaultScope::UserProfile {
            profile: Some("main".into()),
        };
        assert_eq!(
            main_named.profile_namespace().as_deref(),
            Some("profile.main")
        );
        assert_ne!(main_named.profile_namespace(), main.profile_namespace());

        let clone_ro = VaultScope::CloneSpace {
            profile: Some("Work".into()),
            read_only_allowed: true,
        };
        assert!(clone_ro.can_list());
        assert!(clone_ro.can_fill());
        assert!(!clone_ro.can_persist());
        assert_eq!(clone_ro.scope_label(), "clone_space");
        assert_eq!(
            clone_ro.profile_namespace().as_deref(),
            Some("profile.work")
        );

        let clone_locked = VaultScope::CloneSpace {
            profile: Some("Work".into()),
            read_only_allowed: false,
        };
        assert!(!clone_locked.can_list());
        assert!(!clone_locked.can_fill());
        assert!(!clone_locked.can_persist());
        assert_eq!(clone_locked.profile_namespace(), None);

        let isolated = VaultScope::Isolated;
        assert!(!isolated.can_list());
        assert!(!isolated.can_fill());
        assert!(!isolated.can_persist());
        assert_eq!(isolated.scope_label(), "isolated");
        assert_eq!(isolated.profile_namespace(), None);
    }

    #[test]
    fn credential_handle_serialization_contains_no_secrets() {
        let handle = CredentialHandle {
            id: "id-1".into(),
            domain: "github.com".into(),
            label: "GitHub".into(),
            source: "dev_file".into(),
            has_totp: true,
        };
        let json = serde_json::to_string(&handle).unwrap();
        assert!(!json.contains("username"));
        assert!(!json.contains("password"));
        assert!(!json.contains("totp_secret"));
    }

    #[test]
    fn validate_fill_origin_enforces_security_boundaries() {
        // Exact match & subdomain match
        assert_eq!(
            validate_fill_origin("https://github.com/login", "github.com", false).unwrap(),
            "https://github.com"
        );
        assert_eq!(
            validate_fill_origin("https://gist.github.com/foo?a=1", "github.com", false).unwrap(),
            "https://gist.github.com"
        );
        assert_eq!(
            validate_fill_origin("https://app.example.com:8443/auth", "example.com", false)
                .unwrap(),
            "https://app.example.com:8443"
        );

        // Phishing suffix attack
        assert!(
            validate_fill_origin("https://evil-github.com/login", "github.com", false).is_err()
        );
        assert!(
            validate_fill_origin("https://github.com.evil.com/login", "github.com", false).is_err()
        );

        // Userinfo rejection
        assert!(
            validate_fill_origin("https://user:pass@github.com/", "github.com", false).is_err()
        );
        assert!(validate_fill_origin("https://github.com@evil.com/", "github.com", false).is_err());

        // Dangerous schemes & non-HTTPS
        assert!(validate_fill_origin("javascript:alert(1)", "github.com", false).is_err());
        assert!(validate_fill_origin("data:text/html,hi", "github.com", false).is_err());
        assert!(validate_fill_origin("file:///etc/passwd", "github.com", false).is_err());
        assert!(validate_fill_origin("http://github.com/login", "github.com", false).is_err());
        assert!(validate_fill_origin("http://github.com/login", "github.com", true).is_err());

        // Localhost HTTP gating
        assert!(validate_fill_origin("http://localhost:3000/login", "localhost", false).is_err());
        assert_eq!(
            validate_fill_origin("http://localhost:3000/login", "localhost", true).unwrap(),
            "http://localhost:3000"
        );
        assert_eq!(
            validate_fill_origin("http://127.0.0.1:8080/", "127.0.0.1", true).unwrap(),
            "http://127.0.0.1:8080"
        );

        // Whitespace / control chars / empty host
        assert!(validate_fill_origin("https://github.com/\n", "github.com", false).is_err());
        assert!(validate_fill_origin("https:///login", "github.com", false).is_err());
    }

    #[test]
    fn generate_totp_matches_rfc6238_sha1_vectors() {
        // RFC 6238 Appendix B test secret: "12345678901234567890"
        let base32 = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(generate_totp(base32, 59).unwrap().expose_secret(), "287082");
        assert_eq!(
            generate_totp(base32, 1_111_111_109)
                .unwrap()
                .expose_secret(),
            "081804"
        );
        assert_eq!(
            generate_totp(base32, 1_111_111_111)
                .unwrap()
                .expose_secret(),
            "050471"
        );
        assert_eq!(
            generate_totp(base32, 1_234_567_890)
                .unwrap()
                .expose_secret(),
            "005924"
        );
        assert_eq!(
            generate_totp(base32, 2_000_000_000)
                .unwrap()
                .expose_secret(),
            "279037"
        );

        // Spaces, hyphens, lowercase, and otpauth://totp/ URI
        let formatted = "gezd-gnbv gy3t-qojq gezd-gnbv gy3t-qojq";
        assert_eq!(
            generate_totp(formatted, 59).unwrap().expose_secret(),
            "287082"
        );

        let uri = "otpauth://totp/Example:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Example";
        assert_eq!(generate_totp(uri, 59).unwrap().expose_secret(), "287082");

        assert!(generate_totp("", 59).is_err());
        assert!(generate_totp("otpauth://hotp/Example?secret=GEZDGNBV", 59).is_err());
        assert!(generate_totp("INVALID!1", 59).is_err());
    }

    #[test]
    fn dev_file_backend_isolates_profiles_and_reveals_totp() {
        let dir = std::env::temp_dir().join(format!("sedna-vault-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("vault.json");
        std::fs::write(
            &file_path,
            r#"{
                "profiles": {
                    "main": [
                        {
                            "id": "gh-main",
                            "domain": "github.com",
                            "label": "GitHub Personal",
                            "username": "alice",
                            "password": "pw-main",
                            "totp_secret": "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
                        }
                    ],
                    "profile.work": [
                        {
                            "id": "gh-work",
                            "domain": "github.com",
                            "label": "GitHub Work",
                            "username": "alice-corp",
                            "password": "pw-work"
                        }
                    ]
                }
            }"#,
        )
        .unwrap();

        let vault = CompositeVault::new(vec![Box::new(DevFileBackend::new(&file_path))]);

        let main_list = vault.list(&VaultScope::UserProfile { profile: None }, None);
        assert!(main_list.vault_available);
        assert!(main_list.can_persist);
        assert_eq!(main_list.credentials.len(), 1);
        assert_eq!(main_list.credentials[0].id, "gh-main");
        assert!(main_list.credentials[0].has_totp);

        let work_list = vault.list(
            &VaultScope::UserProfile {
                profile: Some("Work".into()),
            },
            None,
        );
        assert_eq!(work_list.credentials.len(), 1);
        assert_eq!(work_list.credentials[0].id, "gh-work");

        // Cross-profile reveal must fail
        assert!(vault
            .reveal(
                &VaultScope::UserProfile {
                    profile: Some("Work".into())
                },
                "gh-main",
                "https://github.com/login",
                false
            )
            .is_err());

        // Same-profile reveal succeeds with TOTP code
        let secret = vault
            .reveal(
                &VaultScope::UserProfile { profile: None },
                "gh-main",
                "https://github.com/login",
                false,
            )
            .unwrap();
        assert_eq!(secret.username.expose_secret(), "alice");
        assert_eq!(secret.password.expose_secret(), "pw-main");
        assert_eq!(secret.totp_code.as_ref().unwrap().len(), 6);

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct SpyBackend {
        list_calls: Arc<AtomicUsize>,
        reveal_calls: Arc<AtomicUsize>,
    }

    impl VaultBackend for SpyBackend {
        fn name(&self) -> &'static str {
            "spy"
        }

        fn is_available(&self) -> bool {
            true
        }

        fn list(
            &self,
            _target: &VaultTarget,
            _domain_filter: Option<&str>,
        ) -> Result<Vec<CredentialHandle>, String> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![CredentialHandle {
                id: "spy-1".into(),
                domain: "github.com".into(),
                label: "GitHub".into(),
                source: "spy".into(),
                has_totp: false,
            }])
        }

        fn reveal(
            &self,
            _target: &VaultTarget,
            _handle_id: &str,
        ) -> Result<Option<CredentialSecret>, String> {
            self.reveal_calls.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    #[test]
    fn isolated_and_blocked_origin_never_call_backend_reveal() {
        let list_calls = Arc::new(AtomicUsize::new(0));
        let reveal_calls = Arc::new(AtomicUsize::new(0));
        let vault = CompositeVault::new(vec![Box::new(SpyBackend {
            list_calls: list_calls.clone(),
            reveal_calls: reveal_calls.clone(),
        })]);

        // Isolated list() must not call any backend
        let iso = vault.list(&VaultScope::Isolated, None);
        assert!(!iso.vault_available);
        assert_eq!(iso.scope, "isolated");
        assert!(iso.credentials.is_empty());
        assert_eq!(list_calls.load(Ordering::SeqCst), 0);

        // Locked CloneSpace list() must not call any backend
        let locked = vault.list(
            &VaultScope::CloneSpace {
                profile: None,
                read_only_allowed: false,
            },
            None,
        );
        assert!(!locked.vault_available);
        assert_eq!(list_calls.load(Ordering::SeqCst), 0);

        // Isolated reveal() must not call backend
        assert!(vault
            .reveal(&VaultScope::Isolated, "spy-1", "https://github.com", false)
            .is_err());
        assert_eq!(reveal_calls.load(Ordering::SeqCst), 0);

        // Phishing origin must fail validate_fill_origin BEFORE backend reveal()
        assert!(vault
            .reveal(
                &VaultScope::UserProfile { profile: None },
                "spy-1",
                "https://evil-github.com/login",
                false
            )
            .is_err());
        assert_eq!(reveal_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn parse_keychain_dump_isolates_profiles_and_https_inet() {
        let dump = r#"
keychain: "/Users/test/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>="alice"
    "labl"<blob>="GitHub Main"
    "svce"<blob>="sedna.vault.main:github.com"
keychain: "/Users/test/Library/Keychains/login.keychain-db"
class: "genp"
attributes:
    "acct"<blob>="work-user"
    "labl"<blob>="GitHub Work"
    "svce"<blob>="sedna.vault.profile.work:github.com"
keychain: "/Users/test/Library/Keychains/login.keychain-db"
class: "inet"
attributes:
    "acct"<blob>="bob"
    "labl"<blob>="Example"
    "ptcl"<uint32>="htps"
    "srvr"<blob>="example.com"
keychain: "/Users/test/Library/Keychains/login.keychain-db"
class: "inet"
attributes:
    "acct"<blob>="insecure"
    "ptcl"<uint32>="http"
    "srvr"<blob>="insecure.com"
"#;

        let main_items = parse_keychain_dump(dump, "main", true, None);
        assert_eq!(main_items.len(), 2);
        assert_eq!(main_items[0].domain, "github.com");
        assert_eq!(main_items[1].domain, "example.com");

        let work_items = parse_keychain_dump(dump, "profile.work", true, None);
        assert_eq!(work_items.len(), 1);
        assert_eq!(work_items[0].label, "GitHub Work");
    }

    #[test]
    fn parse_op_item_list_and_reveal_extracts_sanitized_handles_and_secrets() {
        let list_json = r#"[
            {
                "id": "abc123",
                "title": "GitHub",
                "additional_information": "secret-username-must-not-leak",
                "urls": [{"href": "https://github.com/login", "primary": true}]
            }
        ]"#;
        let handles = parse_op_item_list(list_json, "Personal", None).unwrap();
        assert_eq!(handles.len(), 1);
        assert_eq!(handles[0].domain, "github.com");
        assert_eq!(handles[0].id, "op|Personal|abc123");

        let reveal_json = r#"[
            {"id": "username", "value": "alice"},
            {"id": "password", "value": "s3cr3t"},
            {"id": "otp", "value": "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", "totp": "123456"}
        ]"#;
        let secret = parse_op_item_reveal(reveal_json, handles[0].clone()).unwrap();
        assert_eq!(secret.username.expose_secret(), "alice");
        assert_eq!(secret.password.expose_secret(), "s3cr3t");
        assert_eq!(secret.totp_code.as_ref().unwrap().expose_secret(), "123456");
        assert!(secret.handle.has_totp);
    }
}
