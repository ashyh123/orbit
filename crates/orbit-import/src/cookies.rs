//! Cookies (login sessions) from other Chromium and Gecko browsers on macOS.
//!
//! Chromium encrypts `encrypted_value` with `v10` + AES-128-CBC (IV = 16 ASCII
//! spaces, PKCS7 padding) using a 16-byte key derived via PBKDF2-HMAC-SHA1
//! (salt `"saltysalt"`, 1003 rounds) from the browser's macOS Login Keychain
//! Safe Storage password. Starting in Chromium 130 (`meta.version >= 24`),
//! the decrypted plaintext is prefixed with `SHA256(host_key)` (32 bytes),
//! which must be verified and stripped before use.
//!
//! Firefox / Zen store cookies unencrypted in `cookies.sqlite` (`moz_cookies`).
//!
//! All reads happen on a temporary `DatabaseCopy` so running
//! source browsers are never blocked or modified. Decrypted values become
//! [`ImportedCookie`]s that the browser shell maps into CEF's `CefCookieManager`
//! (encrypted under Orbit's own storage key).

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::Connection;
use sha2::{Digest, Sha256};

use super::history::DatabaseCopy;

/// A cookie read from another browser, ready to be mapped into CEF's cookie store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCookie {
    /// A URL the cookie belongs to, such as `https://github.com/`; the store
    /// checks the cookie against it.
    pub url: String,
    pub name: String,
    pub value: String,
    /// The domain, with a leading dot for a domain cookie; empty for a
    /// host-only cookie.
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Seconds since the Unix epoch; `None` for a session cookie.
    pub expires: Option<i64>,
    pub same_site: SameSite,
}

/// A cookie's `SameSite` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SameSite {
    #[default]
    Unspecified,
    None,
    Lax,
    Strict,
}

/// Chromium counts microseconds since 1601-01-01; this is the gap to 1970-01-01 in seconds.
const CHROMIUM_EPOCH_SECS: i64 = 11_644_473_600;
const CHROMIUM_PBKDF2_SALT: &[u8] = b"saltysalt";
const CHROMIUM_PBKDF2_ROUNDS: u32 = 1003;
const CHROMIUM_AES_IV: [u8; 16] = [b' '; 16];
/// Chromium 130+ (Cookie DB schema v24+) prefixes decrypted values with SHA256(host_key).
const CHROMIUM_DOMAIN_HASH_VERSION: i64 = 24;

/// Result of reading and decrypting cookies from a single source profile.
#[derive(Debug, Default)]
pub struct CookieReadOutcome {
    pub cookies: Vec<ImportedCookie>,
    pub skipped: usize,
}

/// Metadata-only summary of cookies for a single normalized domain.
///
/// Built without reading `value`, `encrypted_value`, or macOS Keychain.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CookieDomainSummary {
    pub domain: String,
    pub cookie_count: usize,
    pub active_count: usize,
    pub secure_count: usize,
    pub http_only_count: usize,
    pub has_session_hint: bool,
    pub last_access_unix: Option<i64>,
}

/// Returns the Chromium cookie SQLite path inside a profile directory, if present.
pub fn chromium_db_path(profile_dir: &Path) -> Option<PathBuf> {
    let network = profile_dir.join("Network/Cookies");
    if network.is_file() {
        return Some(network);
    }
    let legacy = profile_dir.join("Cookies");
    if legacy.is_file() {
        return Some(legacy);
    }
    None
}

/// Returns the Firefox/Zen cookie SQLite path inside a profile directory, if present.
pub fn firefox_db_path(profile_dir: &Path) -> Option<PathBuf> {
    let path = profile_dir.join("cookies.sqlite");
    path.is_file().then_some(path)
}

/// Derives Chromium's 16-byte AES-128 key on macOS from a Safe Storage secret.
pub fn derive_chromium_key(secret: &[u8]) -> Result<[u8; 16], String> {
    crypto::pbkdf2_hmac_sha1_16(secret, CHROMIUM_PBKDF2_SALT, CHROMIUM_PBKDF2_ROUNDS)
}

/// Decrypts a Chromium `v10` cookie blob, stripping the 32-byte `SHA256(host_key)`
/// prefix on DB schema version >= 24.
pub fn decrypt_chromium_v10(
    encrypted: &[u8],
    key: &[u8; 16],
    host_key: &str,
    db_version: i64,
) -> Option<String> {
    let ciphertext = encrypted.strip_prefix(b"v10")?;
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return None;
    }
    let plaintext = crypto::aes128_cbc_decrypt(key, &CHROMIUM_AES_IV, ciphertext).ok()?;
    let value_bytes = if db_version >= CHROMIUM_DOMAIN_HASH_VERSION {
        if plaintext.len() < 32 {
            return None;
        }
        let expected_hash = Sha256::digest(host_key.as_bytes());
        if plaintext[..32] != expected_hash[..] {
            return None;
        }
        &plaintext[32..]
    } else {
        &plaintext[..]
    };
    String::from_utf8(value_bytes.to_vec()).ok()
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Converts Chromium's `expires_utc` (microseconds since 1601) to Unix seconds.
/// Returns `Ok(None)` for session cookies (`0`), `Err(())` if already expired.
fn chromium_expiry(expires_utc: i64, now_unix: i64) -> Result<Option<i64>, ()> {
    if expires_utc <= 0 {
        return Ok(None);
    }
    let unix = (expires_utc / 1_000_000) - CHROMIUM_EPOCH_SECS;
    if unix <= now_unix {
        return Err(());
    }
    Ok(Some(unix))
}

/// Converts Firefox's `expiry` (Unix seconds, or ms on legacy DBs) to Unix seconds.
fn firefox_expiry(expiry: i64, now_unix: i64) -> Result<Option<i64>, ()> {
    if expiry <= 0 {
        return Ok(None);
    }
    let unix = if expiry > 10_000_000_000 {
        expiry / 1000
    } else {
        expiry
    };
    if unix <= now_unix {
        return Err(());
    }
    Ok(Some(unix))
}

struct RawCookie<'a> {
    host_key: &'a str,
    name: String,
    value: String,
    path: String,
    secure: bool,
    http_only: bool,
    expires: Option<i64>,
    same_site: SameSite,
}

fn build_cookie_spec(raw: RawCookie<'_>) -> Option<ImportedCookie> {
    let RawCookie {
        host_key,
        name,
        value,
        path,
        secure,
        http_only,
        expires,
        same_site,
    } = raw;
    let host_key = host_key.trim();
    if host_key.is_empty() || name.is_empty() {
        return None;
    }
    let is_domain = host_key.starts_with('.');
    let host_for_url = host_key.trim_start_matches('.');
    if host_for_url.is_empty()
        || host_for_url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/')
    {
        return None;
    }
    let scheme = if secure { "https" } else { "http" };
    let url = format!("{scheme}://{host_for_url}/");
    // Per ImportedCookie docs: leading dot for domain cookie, empty string for host-only cookie.
    let domain = if is_domain {
        host_key.to_string()
    } else {
        String::new()
    };
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path
    };
    Some(ImportedCookie {
        url,
        name,
        value,
        domain,
        path,
        secure,
        http_only,
        expires,
        same_site,
    })
}

fn map_samesite(raw: i64) -> SameSite {
    match raw {
        0 => SameSite::None,
        1 => SameSite::Lax,
        2 => SameSite::Strict,
        _ => SameSite::Unspecified,
    }
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> bool {
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let found = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|name| name.eq_ignore_ascii_case(column));
    found
}

fn read_cookie_db<R>(
    db_path: Option<PathBuf>,
    label: &str,
    table: &str,
    partition_col: &str,
    base_sql: &str,
    map_row: fn(&rusqlite::Row<'_>) -> rusqlite::Result<R>,
    mut to_spec: impl FnMut(&Connection, R, i64) -> Option<ImportedCookie>,
) -> Result<CookieReadOutcome, String> {
    let Some(db_path) = db_path else {
        return Ok(CookieReadOutcome::default());
    };
    let copy = DatabaseCopy::of(&db_path, &std::env::temp_dir())
        .map_err(|e| format!("could not copy {label} cookies database: {e}"))?;
    // Open the isolated temp copy read-write so SQLite can create `-shm` and
    // replay an uncheckpointed `-wal` log; the source browser's DB is untouched.
    let conn = Connection::open(copy.path())
        .map_err(|e| format!("could not open {label} cookies database: {e}"))?;
    let mut outcome = CookieReadOutcome::default();
    let sql = if table_has_column(&conn, table, partition_col) {
        let partitioned: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE coalesce({partition_col}, '') != ''"),
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        outcome.skipped += usize::try_from(partitioned.max(0)).unwrap_or(0);
        format!("{base_sql} WHERE coalesce({partition_col}, '') = ''")
    } else {
        base_sql.to_string()
    };
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("could not read {label} cookies table: {e}"))?;
    let now = now_unix_secs();
    let rows = stmt
        .query_map([], map_row)
        .map_err(|e| format!("could not query {label} cookies: {e}"))?;
    for row in rows {
        match row.ok().and_then(|r| to_spec(&conn, r, now)) {
            Some(spec) => outcome.cookies.push(spec),
            None => outcome.skipped += 1,
        }
    }
    Ok(outcome)
}

/// Reads and decrypts all non-expired cookies from a Chromium profile directory.
pub fn read_chromium_cookies(
    profile_dir: &Path,
    key: &[u8; 16],
) -> Result<CookieReadOutcome, String> {
    let mut db_version = None;
    read_cookie_db(
        chromium_db_path(profile_dir),
        "Chromium",
        "cookies",
        "top_frame_site_key",
        "SELECT host_key, name, value, encrypted_value, path, expires_utc,
                is_secure, is_httponly, samesite
         FROM cookies",
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2).unwrap_or_default(),
                row.get::<_, Vec<u8>>(3).unwrap_or_default(),
                row.get::<_, String>(4).unwrap_or_else(|_| "/".to_string()),
                row.get::<_, i64>(5).unwrap_or(0),
                row.get::<_, i64>(6).unwrap_or(0) != 0,
                row.get::<_, i64>(7).unwrap_or(0) != 0,
                row.get::<_, i64>(8).unwrap_or(-1),
            ))
        },
        |conn,
         (
            host_key,
            name,
            plain_value,
            encrypted_value,
            path,
            expires_utc,
            is_secure,
            is_httponly,
            samesite,
        ),
         now| {
            let ver = *db_version.get_or_insert_with(|| {
                conn.query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
                    let text: String = row.get(0)?;
                    Ok(text.parse::<i64>().unwrap_or(0))
                })
                .unwrap_or(0)
            });
            let expires = chromium_expiry(expires_utc, now).ok()?;
            let value = if encrypted_value.is_empty() {
                plain_value
            } else {
                decrypt_chromium_v10(&encrypted_value, key, &host_key, ver)?
            };
            build_cookie_spec(RawCookie {
                host_key: &host_key,
                name,
                value,
                path,
                secure: is_secure,
                http_only: is_httponly,
                expires,
                same_site: map_samesite(samesite),
            })
        },
    )
}

/// Reads all non-expired cookies from a Firefox / Zen profile directory.
pub fn read_firefox_cookies(profile_dir: &Path) -> Result<CookieReadOutcome, String> {
    read_cookie_db(
        firefox_db_path(profile_dir),
        "Firefox",
        "moz_cookies",
        "originAttributes",
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, sameSite
         FROM moz_cookies",
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2).unwrap_or_default(),
                row.get::<_, String>(3).unwrap_or_else(|_| "/".to_string()),
                row.get::<_, i64>(4).unwrap_or(0),
                row.get::<_, i64>(5).unwrap_or(0) != 0,
                row.get::<_, i64>(6).unwrap_or(0) != 0,
                row.get::<_, i64>(7).unwrap_or(-1),
            ))
        },
        |_conn, (host, name, value, path, expiry, is_secure, is_httponly, samesite), now| {
            let expires = firefox_expiry(expiry, now).ok()?;
            build_cookie_spec(RawCookie {
                host_key: &host,
                name,
                value,
                path,
                secure: is_secure,
                http_only: is_httponly,
                expires,
                same_site: map_samesite(samesite),
            })
        },
    )
}

const DEFAULT_COOKIE_DOMAIN_LIMIT: usize = 200;

const SESSION_HINT_KEYWORDS: &[&str] = &[
    "session",
    "sess",
    "sid",
    "token",
    "auth",
    "login",
    "jwt",
    "user",
    "account",
    "csrf",
    "xsrf",
    "logged_in",
    "sso",
];

fn chromium_last_access_unix(last_access_utc: i64) -> Option<i64> {
    if last_access_utc <= 0 {
        return None;
    }
    let unix = (last_access_utc / 1_000_000) - CHROMIUM_EPOCH_SECS;
    (unix > 0).then_some(unix)
}

/// Reads metadata-only cookie domain summaries from a Chromium profile directory.
///
/// Queries only `host_key`, `name`, `expires_utc`, `last_access_utc`, `is_secure`,
/// and `is_httponly` via a WAL-safe `DatabaseCopy`, never touching `value`,
/// `encrypted_value`, or macOS Keychain.
pub fn read_chromium_cookie_domains(
    profile_dir: &Path,
    domain_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<CookieDomainSummary>, String> {
    use std::collections::HashMap;

    let Some(db_path) = chromium_db_path(profile_dir) else {
        return Ok(Vec::new());
    };
    let copy = DatabaseCopy::of(&db_path, &std::env::temp_dir())
        .map_err(|e| format!("could not copy Chromium cookies database: {e}"))?;
    let conn = Connection::open(copy.path())
        .map_err(|e| format!("could not open Chromium cookies database: {e}"))?;

    let has_last_access = table_has_column(&conn, "cookies", "last_access_utc");
    let last_access_expr = if has_last_access {
        "last_access_utc"
    } else {
        "0"
    };
    let where_clause = if table_has_column(&conn, "cookies", "top_frame_site_key") {
        " WHERE coalesce(top_frame_site_key, '') = ''"
    } else {
        ""
    };
    let sql = format!(
        "SELECT host_key, name, expires_utc, {last_access_expr}, is_secure, is_httponly FROM cookies{where_clause}"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("could not read Chromium cookies table: {e}"))?;

    let filter_lower = domain_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let now = now_unix_secs();

    #[derive(Default)]
    struct DomainAcc {
        cookie_count: usize,
        active_count: usize,
        secure_count: usize,
        http_only_count: usize,
        has_keyword_hint: bool,
        active_http_only_secure_count: usize,
        last_access_unix: Option<i64>,
    }

    let mut by_domain: HashMap<String, DomainAcc> = HashMap::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1).unwrap_or_default(),
                row.get::<_, i64>(2).unwrap_or(0),
                row.get::<_, i64>(3).unwrap_or(0),
                row.get::<_, i64>(4).unwrap_or(0) != 0,
                row.get::<_, i64>(5).unwrap_or(0) != 0,
            ))
        })
        .map_err(|e| format!("could not query Chromium cookies: {e}"))?;

    for row in rows {
        let Ok((host_key, name, expires_utc, last_access_utc, is_secure, is_httponly)) = row else {
            continue;
        };
        let domain = host_key.trim().trim_start_matches('.').to_ascii_lowercase();
        if domain.is_empty() {
            continue;
        }
        if let Some(filter) = filter_lower.as_deref() {
            if !domain.contains(filter) {
                continue;
            }
        }
        let acc = by_domain.entry(domain).or_default();
        acc.cookie_count += 1;
        if is_secure {
            acc.secure_count += 1;
        }
        if is_httponly {
            acc.http_only_count += 1;
        }
        if let Some(access_unix) = chromium_last_access_unix(last_access_utc) {
            acc.last_access_unix = Some(
                acc.last_access_unix
                    .map_or(access_unix, |prev| prev.max(access_unix)),
            );
        }
        if chromium_expiry(expires_utc, now).is_ok() {
            acc.active_count += 1;
            if is_httponly && is_secure {
                acc.active_http_only_secure_count += 1;
            }
            if (is_httponly || is_secure) && !acc.has_keyword_hint {
                let lower_name = name.to_ascii_lowercase();
                if SESSION_HINT_KEYWORDS
                    .iter()
                    .any(|kw| lower_name.contains(kw))
                {
                    acc.has_keyword_hint = true;
                }
            }
        }
    }

    let mut summaries: Vec<CookieDomainSummary> = by_domain
        .into_iter()
        .map(|(domain, acc)| CookieDomainSummary {
            domain,
            cookie_count: acc.cookie_count,
            active_count: acc.active_count,
            secure_count: acc.secure_count,
            http_only_count: acc.http_only_count,
            has_session_hint: acc.has_keyword_hint || acc.active_http_only_secure_count >= 2,
            last_access_unix: acc.last_access_unix,
        })
        .collect();

    summaries.sort_by(|a, b| {
        b.has_session_hint
            .cmp(&a.has_session_hint)
            .then_with(|| b.last_access_unix.cmp(&a.last_access_unix))
            .then_with(|| b.active_count.cmp(&a.active_count))
            .then_with(|| a.domain.cmp(&b.domain))
    });

    let effective_limit = if limit == 0 {
        DEFAULT_COOKIE_DOMAIN_LIMIT
    } else {
        limit
    };
    summaries.truncate(effective_limit);
    Ok(summaries)
}

mod crypto {
    use std::{ffi::c_void, num::NonZeroU32};

    const K_CC_SUCCESS: i32 = 0;
    const K_CC_DECRYPT: u32 = 1;
    #[cfg(test)]
    const K_CC_ENCRYPT: u32 = 0;
    const K_CC_ALGORITHM_AES128: u32 = 0;
    const K_CC_OPTION_PKCS7_PADDING: u32 = 1;

    extern "C" {
        fn CCCrypt(
            op: u32,
            alg: u32,
            options: u32,
            key: *const c_void,
            key_length: usize,
            iv: *const c_void,
            data_in: *const c_void,
            data_in_length: usize,
            data_out: *mut c_void,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;
    }

    pub fn pbkdf2_hmac_sha1_16(
        password: &[u8],
        salt: &[u8],
        rounds: u32,
    ) -> Result<[u8; 16], String> {
        let rounds =
            NonZeroU32::new(rounds).ok_or_else(|| "PBKDF2 rounds must be > 0".to_string())?;
        let mut derived = [0u8; 16];
        ring::pbkdf2::derive(
            ring::pbkdf2::PBKDF2_HMAC_SHA1,
            rounds,
            salt,
            password,
            &mut derived,
        );
        Ok(derived)
    }

    pub fn aes128_cbc_decrypt(
        key: &[u8; 16],
        iv: &[u8; 16],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; ciphertext.len() + 16];
        let mut moved = 0usize;
        // SAFETY: buffers are valid and out has sufficient capacity for decrypted output.
        let status = unsafe {
            CCCrypt(
                K_CC_DECRYPT,
                K_CC_ALGORITHM_AES128,
                K_CC_OPTION_PKCS7_PADDING,
                key.as_ptr().cast(),
                key.len(),
                iv.as_ptr().cast(),
                ciphertext.as_ptr().cast(),
                ciphertext.len(),
                out.as_mut_ptr().cast(),
                out.len(),
                &mut moved,
            )
        };
        if status == K_CC_SUCCESS {
            out.truncate(moved);
            Ok(out)
        } else {
            Err(format!("AES-128-CBC decrypt failed with status {status}"))
        }
    }

    #[cfg(test)]
    pub fn aes128_cbc_encrypt(
        key: &[u8; 16],
        iv: &[u8; 16],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; plaintext.len() + 16];
        let mut moved = 0usize;
        // SAFETY: buffers are valid and out has sufficient capacity for PKCS7 padded output.
        let status = unsafe {
            CCCrypt(
                K_CC_ENCRYPT,
                K_CC_ALGORITHM_AES128,
                K_CC_OPTION_PKCS7_PADDING,
                key.as_ptr().cast(),
                key.len(),
                iv.as_ptr().cast(),
                plaintext.as_ptr().cast(),
                plaintext.len(),
                out.as_mut_ptr().cast(),
                out.len(),
                &mut moved,
            )
        };
        if status == K_CC_SUCCESS {
            out.truncate(moved);
            Ok(out)
        } else {
            Err(format!("AES-128-CBC encrypt failed with status {status}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "orbit-cookies-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn encrypt_v10(key: &[u8; 16], host_key: &str, value: &str, db_version: i64) -> Vec<u8> {
        let mut plain = Vec::new();
        if db_version >= CHROMIUM_DOMAIN_HASH_VERSION {
            plain.extend_from_slice(&Sha256::digest(host_key.as_bytes()));
        }
        plain.extend_from_slice(value.as_bytes());
        let cipher = crypto::aes128_cbc_encrypt(key, &CHROMIUM_AES_IV, &plain).unwrap();
        let mut out = b"v10".to_vec();
        out.extend_from_slice(&cipher);
        out
    }

    #[test]
    fn decrypts_v10_before_and_after_v24_domain_hash() {
        let key = derive_chromium_key(b"test-safe-storage-secret").unwrap();

        let enc_v20 = encrypt_v10(&key, ".github.com", "session_abc", 20);
        assert_eq!(
            decrypt_chromium_v10(&enc_v20, &key, ".github.com", 20).as_deref(),
            Some("session_abc")
        );

        let enc_v24 = encrypt_v10(&key, ".github.com", "session_xyz", 24);
        assert_eq!(
            decrypt_chromium_v10(&enc_v24, &key, ".github.com", 24).as_deref(),
            Some("session_xyz")
        );

        // Wrong host_key must be rejected on v24+.
        assert_eq!(decrypt_chromium_v10(&enc_v24, &key, ".evil.com", 24), None);
    }

    #[test]
    fn reads_chromium_sqlite_filters_expired_and_maps_host_only_vs_domain() {
        let dir = temp_dir("chromium");
        let network = dir.join("Network");
        fs::create_dir_all(&network).unwrap();
        let db = network.join("Cookies");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
             INSERT INTO meta VALUES ('version', '24');
             CREATE TABLE cookies (
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                encrypted_value BLOB NOT NULL,
                path TEXT NOT NULL,
                expires_utc INTEGER NOT NULL,
                is_secure INTEGER NOT NULL,
                is_httponly INTEGER NOT NULL,
                samesite INTEGER NOT NULL
             );",
        )
        .unwrap();

        let key = derive_chromium_key(b"chrome-secret").unwrap();
        let future_utc = (now_unix_secs() + 3600 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let past_utc = (now_unix_secs() - 3600 + CHROMIUM_EPOCH_SECS) * 1_000_000;

        let enc_domain = encrypt_v10(&key, ".github.com", "gh_tok", 24);
        let enc_host = encrypt_v10(&key, "app.linear.app", "lin_tok", 24);
        let enc_expired = encrypt_v10(&key, ".old.example", "expired", 24);

        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/', ?4, 1, 1, 1)",
            rusqlite::params![".github.com", "user_session", enc_domain, future_utc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/api', 0, 1, 0, 2)",
            rusqlite::params!["app.linear.app", "token", enc_host],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/', ?4, 1, 1, 0)",
            rusqlite::params![".old.example", "old", enc_expired, past_utc],
        )
        .unwrap();
        drop(conn);

        let outcome = read_chromium_cookies(&dir, &key).unwrap();
        assert_eq!(outcome.skipped, 1);
        assert_eq!(outcome.cookies.len(), 2);

        let gh = &outcome.cookies[0];
        assert_eq!(gh.url, "https://github.com/");
        assert_eq!(gh.domain, ".github.com");
        assert_eq!(gh.value, "gh_tok");
        assert_eq!(gh.same_site, SameSite::Lax);
        assert!(gh.expires.is_some());

        let lin = &outcome.cookies[1];
        assert_eq!(lin.url, "https://app.linear.app/");
        assert_eq!(lin.domain, "");
        assert_eq!(lin.path, "/api");
        assert_eq!(lin.value, "lin_tok");
        assert_eq!(lin.same_site, SameSite::Strict);
        assert_eq!(lin.expires, None);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reads_firefox_cookies_sqlite() {
        let dir = temp_dir("firefox");
        let db = dir.join("cookies.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE moz_cookies (
                host TEXT,
                name TEXT,
                value TEXT,
                path TEXT,
                expiry INTEGER,
                isSecure INTEGER,
                isHttpOnly INTEGER,
                sameSite INTEGER
             );",
        )
        .unwrap();
        let future = now_unix_secs() + 7200;
        let past = now_unix_secs() - 60;
        conn.execute(
            "INSERT INTO moz_cookies VALUES ('.mozilla.org', 'sid', 'abc123', '/', ?1, 1, 1, 1)",
            rusqlite::params![future],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO moz_cookies VALUES ('expired.test', 'old', 'dead', '/', ?1, 0, 0, 0)",
            rusqlite::params![past],
        )
        .unwrap();
        drop(conn);

        let outcome = read_firefox_cookies(&dir).unwrap();
        assert_eq!(outcome.skipped, 1);
        assert_eq!(outcome.cookies.len(), 1);
        assert_eq!(outcome.cookies[0].url, "https://mozilla.org/");
        assert_eq!(outcome.cookies[0].domain, ".mozilla.org");
        assert_eq!(outcome.cookies[0].value, "abc123");
        assert_eq!(outcome.cookies[0].same_site, SameSite::Lax);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_cookie_spec_rejects_invalid_hosts_and_normalizes_empty_path() {
        let make = |host: &str, name: &str, path: &str, secure: bool| {
            build_cookie_spec(RawCookie {
                host_key: host,
                name: name.into(),
                value: "v".into(),
                path: path.into(),
                secure,
                http_only: false,
                expires: None,
                same_site: SameSite::Unspecified,
            })
        };

        for bad_host in [
            "",
            "   ",
            ".",
            "...",
            "bad host.com",
            "bad\nhost",
            "bad/path",
        ] {
            assert!(
                make(bad_host, "sid", "/", true).is_none(),
                "expected reject for {bad_host:?}"
            );
        }
        assert!(make("example.com", "", "/", true).is_none());

        let insecure = make("  example.com  ", "sid", "", false).unwrap();
        assert_eq!(insecure.url, "http://example.com/");
        assert_eq!(insecure.domain, "");
        assert_eq!(insecure.path, "/");
        assert_eq!(insecure.same_site, SameSite::Unspecified);

        let domain = make(".example.com", "sid", "/app", true).unwrap();
        assert_eq!(domain.url, "https://example.com/");
        assert_eq!(domain.domain, ".example.com");
        assert_eq!(domain.path, "/app");
    }

    #[test]
    fn firefox_expiry_handles_session_seconds_and_millis_threshold() {
        let now = 1_700_000_000;
        assert_eq!(firefox_expiry(0, now), Ok(None));
        assert_eq!(firefox_expiry(-5, now), Ok(None));
        // Seconds (below 10_000_000_000 threshold).
        assert_eq!(firefox_expiry(now + 60, now), Ok(Some(now + 60)));
        assert_eq!(firefox_expiry(now - 1, now), Err(()));
        // Milliseconds (above 10_000_000_000 threshold).
        assert_eq!(firefox_expiry((now + 120) * 1000, now), Ok(Some(now + 120)));
        assert_eq!(firefox_expiry((now - 10) * 1000, now), Err(()));
    }

    #[test]
    fn chromium_db_path_prefers_network_and_falls_back_to_legacy() {
        let dir = temp_dir("db-path");
        assert_eq!(chromium_db_path(&dir), None);

        let legacy = dir.join("Cookies");
        fs::write(&legacy, b"").unwrap();
        assert_eq!(chromium_db_path(&dir), Some(legacy.clone()));

        let network_dir = dir.join("Network");
        fs::create_dir_all(&network_dir).unwrap();
        let network = network_dir.join("Cookies");
        fs::write(&network, b"").unwrap();
        assert_eq!(chromium_db_path(&dir), Some(network));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn samesite_mapping_covers_unspecified() {
        assert_eq!(map_samesite(0), SameSite::None);
        assert_eq!(map_samesite(1), SameSite::Lax);
        assert_eq!(map_samesite(2), SameSite::Strict);
        assert_eq!(map_samesite(-1), SameSite::Unspecified);
        assert_eq!(map_samesite(42), SameSite::Unspecified);
        assert_eq!(map_samesite(99), SameSite::Unspecified);
    }

    #[test]
    fn decrypt_chromium_v10_rejects_non_v10_and_corrupt_blobs_and_reads_plaintext_rows() {
        let key = derive_chromium_key(b"edge-secret").unwrap();
        // Non-v10 prefix, empty ciphertext, non-block-aligned ciphertext, corrupt ciphertext.
        assert_eq!(
            decrypt_chromium_v10(b"v110123456789abcdef", &key, "a.com", 20),
            None
        );
        assert_eq!(decrypt_chromium_v10(b"plaintext", &key, "a.com", 20), None);
        assert_eq!(decrypt_chromium_v10(b"v10", &key, "a.com", 20), None);
        assert_eq!(decrypt_chromium_v10(b"v10short", &key, "a.com", 20), None);
        assert_eq!(
            decrypt_chromium_v10(b"v100123456789abcdef", &key, "a.com", 24),
            None
        );

        // SQLite with a plaintext row (empty encrypted_value) and a corrupt encrypted row.
        let dir = temp_dir("chromium-plain-corrupt");
        let db = dir.join("Cookies"); // also exercises legacy path
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                encrypted_value BLOB NOT NULL,
                path TEXT NOT NULL,
                expires_utc INTEGER NOT NULL,
                is_secure INTEGER NOT NULL,
                is_httponly INTEGER NOT NULL,
                samesite INTEGER NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('plain.test', 'k', 'plain_val', X'', '', 0, 0, 0, -1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('bad.test', 'k', '', ?1, '/', 0, 1, 0, 1)",
            rusqlite::params![b"v11notvalid".as_slice()],
        )
        .unwrap();
        drop(conn);

        let outcome = read_chromium_cookies(&dir, &key).unwrap();
        assert_eq!(outcome.skipped, 1);
        assert_eq!(outcome.cookies.len(), 1);
        assert_eq!(outcome.cookies[0].url, "http://plain.test/");
        assert_eq!(outcome.cookies[0].path, "/");
        assert_eq!(outcome.cookies[0].value, "plain_val");
        assert_eq!(outcome.cookies[0].same_site, SameSite::Unspecified);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reads_firefox_wal_mode_cookies_with_uncheckpointed_frames() {
        let dir = temp_dir("firefox-wal");
        let db = dir.join("cookies.sqlite");
        let conn = Connection::open(&db).unwrap();
        let future = now_unix_secs() + 7200;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE moz_cookies (
                originAttributes TEXT NOT NULL DEFAULT '',
                host TEXT,
                name TEXT,
                value TEXT,
                path TEXT,
                expiry INTEGER,
                isSecure INTEGER,
                isHttpOnly INTEGER,
                sameSite INTEGER
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO moz_cookies VALUES ('', '.wal.example', 'sid', 'from_wal', '/', ?1, 1, 1, 1)",
            rusqlite::params![future],
        )
        .unwrap();
        // Hold the database locked while WAL frames remain uncheckpointed, as a running browser does.
        conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .unwrap();
        let wal = dir.join("cookies.sqlite-wal");
        assert!(wal.is_file());
        assert!(fs::metadata(&wal).unwrap().len() > 0);
        let before = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());

        let outcome = read_firefox_cookies(&dir).unwrap();
        assert_eq!(outcome.skipped, 0);
        assert_eq!(outcome.cookies.len(), 1);
        assert_eq!(outcome.cookies[0].url, "https://wal.example/");
        assert_eq!(outcome.cookies[0].value, "from_wal");

        let after = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
        assert_eq!(before, after);

        conn.execute_batch("ROLLBACK;").unwrap();
        drop(conn);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reads_chromium_wal_mode_cookies_with_uncheckpointed_frames() {
        let dir = temp_dir("chromium-wal");
        let network = dir.join("Network");
        fs::create_dir_all(&network).unwrap();
        let db = network.join("Cookies");
        let conn = Connection::open(&db).unwrap();
        let key = derive_chromium_key(b"wal-chrome-secret").unwrap();
        let future_utc = (now_unix_secs() + 3600 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let enc = encrypt_v10(&key, ".wal.example", "wal_tok", 24);
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
             INSERT INTO meta VALUES ('version', '24');
             CREATE TABLE cookies (
                top_frame_site_key TEXT NOT NULL DEFAULT '',
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                encrypted_value BLOB NOT NULL,
                path TEXT NOT NULL,
                expires_utc INTEGER NOT NULL,
                is_secure INTEGER NOT NULL,
                is_httponly INTEGER NOT NULL,
                samesite INTEGER NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('', '.wal.example', 'session', '', ?1, '/', ?2, 1, 1, 1)",
            rusqlite::params![enc, future_utc],
        )
        .unwrap();
        conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .unwrap();
        let wal = network.join("Cookies-wal");
        assert!(wal.is_file());
        assert!(fs::metadata(&wal).unwrap().len() > 0);

        let outcome = read_chromium_cookies(&dir, &key).unwrap();
        assert_eq!(outcome.skipped, 0);
        assert_eq!(outcome.cookies.len(), 1);
        assert_eq!(outcome.cookies[0].value, "wal_tok");

        conn.execute_batch("ROLLBACK;").unwrap();
        drop(conn);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn firefox_filters_container_and_partitioned_origin_attributes() {
        let dir = temp_dir("firefox-origin-attrs");
        let db = dir.join("cookies.sqlite");
        let conn = Connection::open(&db).unwrap();
        let future = now_unix_secs() + 7200;
        conn.execute_batch(
            "CREATE TABLE moz_cookies (
                originAttributes TEXT NOT NULL DEFAULT '',
                host TEXT,
                name TEXT,
                value TEXT,
                path TEXT,
                expiry INTEGER,
                isSecure INTEGER,
                isHttpOnly INTEGER,
                sameSite INTEGER
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO moz_cookies VALUES ('', '.example.com', 'sid', 'default_val', '/', ?1, 1, 1, 1)",
            rusqlite::params![future],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO moz_cookies VALUES ('^userContextId=1', '.example.com', 'sid', 'container_val', '/', ?1, 1, 1, 1)",
            rusqlite::params![future],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO moz_cookies VALUES ('^partitionKey=(https,top.example)', '.example.com', 'sid', 'partitioned_val', '/', ?1, 1, 1, 1)",
            rusqlite::params![future],
        )
        .unwrap();
        drop(conn);

        let outcome = read_firefox_cookies(&dir).unwrap();
        assert_eq!(outcome.skipped, 2);
        assert_eq!(outcome.cookies.len(), 1);
        assert_eq!(outcome.cookies[0].value, "default_val");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn chromium_filters_chips_partitioned_cookies() {
        let dir = temp_dir("chromium-chips");
        let network = dir.join("Network");
        fs::create_dir_all(&network).unwrap();
        let db = network.join("Cookies");
        let conn = Connection::open(&db).unwrap();
        let key = derive_chromium_key(b"chips-secret").unwrap();
        let future_utc = (now_unix_secs() + 3600 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let enc_first_party = encrypt_v10(&key, ".example.com", "first_party", 24);
        let enc_chips = encrypt_v10(&key, ".example.com", "chips_embedded", 24);
        conn.execute_batch(
            "CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
             INSERT INTO meta VALUES ('version', '24');
             CREATE TABLE cookies (
                top_frame_site_key TEXT NOT NULL DEFAULT '',
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL,
                encrypted_value BLOB NOT NULL,
                path TEXT NOT NULL,
                expires_utc INTEGER NOT NULL,
                is_secure INTEGER NOT NULL,
                is_httponly INTEGER NOT NULL,
                samesite INTEGER NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('', '.example.com', 'sid', '', ?1, '/', ?2, 1, 1, 1)",
            rusqlite::params![enc_first_party, future_utc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('https://embedder.example', '.example.com', 'sid', '', ?1, '/', ?2, 1, 1, 0)",
            rusqlite::params![enc_chips, future_utc],
        )
        .unwrap();
        drop(conn);

        let outcome = read_chromium_cookies(&dir, &key).unwrap();
        assert_eq!(outcome.skipped, 1);
        assert_eq!(outcome.cookies.len(), 1);
        assert_eq!(outcome.cookies[0].value, "first_party");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_chromium_cookie_domains_metadata_only_and_sorting() {
        let missing_dir = temp_dir("chromium-domains-missing");
        assert_eq!(
            read_chromium_cookie_domains(&missing_dir, None, 0).unwrap(),
            Vec::new()
        );
        fs::remove_dir_all(&missing_dir).ok();

        let dir = temp_dir("chromium-domains");
        let network = dir.join("Network");
        fs::create_dir_all(&network).unwrap();
        let db = network.join("Cookies");
        let conn = Connection::open(&db).unwrap();
        let now = now_unix_secs();
        let future_utc = (now + 3600 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let past_utc = (now - 3600 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let access_old = (now - 500 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let access_new = (now - 10 + CHROMIUM_EPOCH_SECS) * 1_000_000;
        let access_mid = (now - 100 + CHROMIUM_EPOCH_SECS) * 1_000_000;

        // Intentionally omit `value` and `encrypted_value` to prove metadata-only SQL never touches them.
        conn.execute_batch(
            "CREATE TABLE cookies (
                top_frame_site_key TEXT NOT NULL DEFAULT '',
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                expires_utc INTEGER NOT NULL,
                last_access_utc INTEGER NOT NULL,
                is_secure INTEGER NOT NULL,
                is_httponly INTEGER NOT NULL
             );",
        )
        .unwrap();

        // github.com: 1 active keyword session cookie + 1 expired cookie
        conn.execute(
            "INSERT INTO cookies VALUES ('', '.GitHub.com', 'user_session', ?1, ?2, 1, 1)",
            rusqlite::params![future_utc, access_old],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('', 'github.com', 'old_tok', ?1, ?2, 1, 1)",
            rusqlite::params![past_utc, access_old],
        )
        .unwrap();

        // app.example.com: 2 active http_only && secure cookies without keyword -> has_session_hint = true, newer last_access
        conn.execute(
            "INSERT INTO cookies VALUES ('', 'app.example.com', 'c1', 0, ?1, 1, 1)",
            rusqlite::params![access_new],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES ('', 'app.example.com', 'c2', ?1, ?2, 1, 1)",
            rusqlite::params![future_utc, access_mid],
        )
        .unwrap();

        // tracker.net: active keyword name, but neither secure nor httponly -> has_session_hint = false
        conn.execute(
            "INSERT INTO cookies VALUES ('', '.tracker.net', 'session_id', ?1, ?2, 0, 0)",
            rusqlite::params![future_utc, access_new],
        )
        .unwrap();

        // expired-only.org: expired session cookie -> active_count = 0, has_session_hint = false
        conn.execute(
            "INSERT INTO cookies VALUES ('', 'expired-only.org', 'auth_token', ?1, ?2, 1, 1)",
            rusqlite::params![past_utc, access_new],
        )
        .unwrap();

        // CHIPS partitioned cookie should be excluded
        conn.execute(
            "INSERT INTO cookies VALUES ('https://top.site', 'chips.org', 'sid', ?1, ?2, 1, 1)",
            rusqlite::params![future_utc, access_new],
        )
        .unwrap();

        drop(conn);

        let all = read_chromium_cookie_domains(&dir, None, 0).unwrap();
        assert_eq!(all.len(), 4);

        // Sorted: has_session_hint desc, then last_access_unix desc, then active_count desc
        assert_eq!(all[0].domain, "app.example.com");
        assert!(all[0].has_session_hint);
        assert_eq!(all[0].cookie_count, 2);
        assert_eq!(all[0].active_count, 2);
        assert_eq!(all[0].secure_count, 2);
        assert_eq!(all[0].http_only_count, 2);
        assert_eq!(all[0].last_access_unix, Some(now - 10));

        assert_eq!(all[1].domain, "github.com");
        assert!(all[1].has_session_hint);
        assert_eq!(all[1].cookie_count, 2);
        assert_eq!(all[1].active_count, 1);
        assert_eq!(all[1].last_access_unix, Some(now - 500));

        assert_eq!(all[2].domain, "tracker.net");
        assert!(!all[2].has_session_hint);
        assert_eq!(all[2].active_count, 1);

        assert_eq!(all[3].domain, "expired-only.org");
        assert!(!all[3].has_session_hint);
        assert_eq!(all[3].active_count, 0);

        // Filter & limit
        let filtered = read_chromium_cookie_domains(&dir, Some("HUB"), 10).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].domain, "github.com");

        let capped = read_chromium_cookie_domains(&dir, None, 2).unwrap();
        assert_eq!(capped.len(), 2);

        fs::remove_dir_all(&dir).ok();
    }
}
