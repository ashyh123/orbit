//! Output sanitization for untrusted web page data returned to agents.
//!
//! Pure module that strips invisible/BiDi characters, redacts accidental
//! outbound secret patterns, and wraps untrusted page payloads in per-session
//! nonce boundaries.

use std::{
    fmt::Write as _,
    time::{SystemTime, UNIX_EPOCH},
};

use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;

use crate::policy::AgentSecurityMode;

const REDACTED_SECRET: &str = "[REDACTED_SECRET]";

/// Generates a 16-character lowercase hexadecimal nonce for untrusted data boundaries.
pub fn generate_nonce() -> String {
    let mut bytes = [0u8; 8];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mixed = (nanos as u64) ^ (u64::from(std::process::id()).rotate_left(17));
        bytes = mixed.to_le_bytes();
    }
    let mut out = String::with_capacity(16);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Strips zero-width and bidirectional override characters that can hide prompt
/// injections or spoof displayed text.
pub fn strip_invisible_and_bidi(input: &str) -> String {
    input
        .chars()
        .filter(|&c| !is_invisible_or_bidi(c))
        .collect()
}

fn is_invisible_or_bidi(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{FEFF}'
            | '\u{2060}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// Redacts common outbound secrets (Bearer tokens, API keys, AWS keys, JWTs,
/// and Luhn-valid 13–19 digit payment card numbers) with `[REDACTED_SECRET]`.
pub fn redact_outbound_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if let Some(end) = match_secret_at(input, i) {
            out.push_str(REDACTED_SECRET);
            i = end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

fn is_ident_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_')
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_jwt_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_bearer_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

fn match_secret_at(input: &str, idx: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if !input.is_char_boundary(idx) {
        return None;
    }

    // 1. Bearer <token>
    if is_ident_boundary_before(bytes, idx)
        && bytes.len() >= idx + 7
        && bytes[idx..idx + 7].eq_ignore_ascii_case(b"Bearer ")
    {
        let mut end = idx + 7;
        while end < bytes.len() && is_bearer_token_char(bytes[end]) {
            end += 1;
        }
        if end > idx + 7 {
            return Some(end);
        }
    }

    // 2. github_pat_[A-Za-z0-9_]{20,}
    if is_ident_boundary_before(bytes, idx) && bytes[idx..].starts_with(b"github_pat_") {
        let start = idx + 11;
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        if end - start >= 20 {
            return Some(end);
        }
    }

    // 3. ghp_[A-Za-z0-9]{20,}
    if is_ident_boundary_before(bytes, idx) && bytes[idx..].starts_with(b"ghp_") {
        let start = idx + 4;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            end += 1;
        }
        if end - start >= 20 {
            return Some(end);
        }
    }

    // 4. sk-[A-Za-z0-9_-]{16,}
    if is_ident_boundary_before(bytes, idx) && bytes[idx..].starts_with(b"sk-") {
        let start = idx + 3;
        let mut end = start;
        while end < bytes.len() && is_token_char(bytes[end]) {
            end += 1;
        }
        if end - start >= 16 {
            return Some(end);
        }
    }

    // 5. AKIA[0-9A-Z]{16}
    if is_ident_boundary_before(bytes, idx) && bytes[idx..].starts_with(b"AKIA") {
        let start = idx + 4;
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end].is_ascii_uppercase())
        {
            end += 1;
        }
        if end - start == 16 && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric()) {
            return Some(end);
        }
    }

    // 6. 3-segment JWT: eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+
    if is_ident_boundary_before(bytes, idx) && bytes[idx..].starts_with(b"eyJ") {
        if let Some(end) = match_jwt(bytes, idx) {
            return Some(end);
        }
    }

    // 7. 13-19 digit Luhn-valid card number (allowing single space or '-' separators)
    if bytes[idx].is_ascii_digit() && (idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric()) {
        if let Some(end) = match_luhn_card(bytes, idx) {
            return Some(end);
        }
    }

    None
}

fn match_jwt(bytes: &[u8], idx: usize) -> Option<usize> {
    let mut pos = idx;
    for seg in 0..3 {
        let seg_start = pos;
        while pos < bytes.len() && is_jwt_char(bytes[pos]) {
            pos += 1;
        }
        if pos == seg_start {
            return None;
        }
        if seg < 2 {
            if pos >= bytes.len() || bytes[pos] != b'.' {
                return None;
            }
            pos += 1;
        }
    }
    if pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
        return None;
    }
    Some(pos)
}

fn match_luhn_card(bytes: &[u8], idx: usize) -> Option<usize> {
    let mut digits = Vec::with_capacity(19);
    let mut pos = idx;
    let mut last_digit_end = idx;

    while pos < bytes.len() && digits.len() < 19 {
        let b = bytes[pos];
        if b.is_ascii_digit() {
            digits.push(b - b'0');
            pos += 1;
            last_digit_end = pos;
        } else if matches!(b, b' ' | b'-')
            && pos + 1 < bytes.len()
            && bytes[pos + 1].is_ascii_digit()
        {
            pos += 1;
        } else {
            break;
        }
    }

    if !(13..=19).contains(&digits.len()) {
        return None;
    }
    if last_digit_end < bytes.len() && bytes[last_digit_end].is_ascii_alphanumeric() {
        return None;
    }
    if is_luhn_valid(&digits) {
        Some(last_digit_end)
    } else {
        None
    }
}

fn is_luhn_valid(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) || digits.iter().all(|&d| d == 0) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = u32::from(d);
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Wraps untrusted page output in a per-session nonce boundary.
pub fn wrap_untrusted_page_data(text: &str, nonce: &str) -> String {
    format!("<<<SEDNA_UNTRUSTED_PAGE_DATA_{nonce}>>>\n{text}\n<<<END_SEDNA_UNTRUSTED_PAGE_DATA_{nonce}>>>")
}

/// Sanitizes untrusted page output according to `mode`.
pub fn sanitize_page_output(
    text: &str,
    mode: AgentSecurityMode,
    nonce: &str,
    wrap_boundary: bool,
) -> String {
    if mode == AgentSecurityMode::Unrestricted {
        return text.to_string();
    }
    let stripped = strip_invisible_and_bidi(text);
    let redacted = redact_outbound_secrets(&stripped);
    if wrap_boundary {
        wrap_untrusted_page_data(&redacted, nonce)
    } else {
        redacted
    }
}

/// Recursively sanitizes every string value inside a JSON payload according to `mode`.
pub fn sanitize_json_strings(value: &mut Value, mode: AgentSecurityMode, nonce: &str) {
    match value {
        Value::String(s) => {
            *s = sanitize_page_output(s, mode, nonce, false);
        }
        Value::Array(arr) => {
            for item in arr {
                sanitize_json_strings(item, mode, nonce);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                sanitize_json_strings(v, mode, nonce);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_is_16_lowercase_hex_chars() {
        let a = generate_nonce();
        let b = generate_nonce();
        assert_eq!(a.len(), 16);
        assert_eq!(b.len(), 16);
        assert!(a.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert_ne!(a, b);
    }

    #[test]
    fn strips_zero_width_and_bidi_chars() {
        let dirty = "he\u{200B}l\u{200C}l\u{200D}o\u{FEFF}\u{2060} \u{202E}dlrow\u{202C}\u{2066}!\u{2069}\u{200E}\u{200F}";
        assert_eq!(strip_invisible_and_bidi(dirty), "hello dlrow!");
    }

    #[test]
    fn redacts_all_secret_patterns() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let input = format!(
            "auth: Bearer tok_abc123.xyz\n\
             openai: sk-proj1234567890abcdef\n\
             gh: ghp_1234567890abcdefghij\n\
             gh_pat: github_pat_1234567890abcdefghij\n\
             aws: AKIAIOSFODNN7EXAMPLE\n\
             jwt: {jwt}"
        );
        let out = redact_outbound_secrets(&input);
        assert!(!out.contains("tok_abc123"));
        assert!(!out.contains("sk-proj"));
        assert!(!out.contains("ghp_"));
        assert!(!out.contains("github_pat_"));
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!out.contains("eyJhbGci"));
        assert_eq!(out.matches(REDACTED_SECRET).count(), 6);
    }

    #[test]
    fn luhn_card_redaction_distinguishes_valid_and_invalid_numbers() {
        // 4111 1111 1111 1111 is Luhn-valid; 4111 1111 1111 1112 is invalid
        let text = "card1=4111-1111-1111-1111 card2=4111 1111 1111 1112 short=123456";
        let out = redact_outbound_secrets(text);
        assert_eq!(
            out,
            "card1=[REDACTED_SECRET] card2=4111 1111 1111 1112 short=123456"
        );
    }

    #[test]
    fn sanitize_page_output_respects_mode_and_nonce_boundary() {
        let raw = "hi\u{200B} sk-1234567890abcdef";
        assert_eq!(
            sanitize_page_output(
                raw,
                AgentSecurityMode::Unrestricted,
                "0123456789abcdef",
                true
            ),
            raw
        );

        let balanced =
            sanitize_page_output(raw, AgentSecurityMode::Balanced, "0123456789abcdef", true);
        assert_eq!(
            balanced,
            "<<<SEDNA_UNTRUSTED_PAGE_DATA_0123456789abcdef>>>\nhi [REDACTED_SECRET]\n<<<END_SEDNA_UNTRUSTED_PAGE_DATA_0123456789abcdef>>>"
        );

        let unwrapped =
            sanitize_page_output(raw, AgentSecurityMode::Strict, "0123456789abcdef", false);
        assert_eq!(unwrapped, "hi [REDACTED_SECRET]");
    }
}
