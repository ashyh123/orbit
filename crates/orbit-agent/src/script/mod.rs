//! Embedded QuickJS-NG script runtime for Orbit Agent programmable control flow.

pub mod host;
mod located;
pub mod runtime;
pub mod session_host;
pub mod transform;

use std::sync::{atomic::AtomicBool, Arc};

use serde_json::{json, Value};

use crate::protocol::{code, Error};

pub use runtime::SessionManager;

/// High-level Orbit JavaScript SDK loaded once per QuickJS context.
pub const SDK_JS: &str = include_str!("sdk.js");

/// Default script execution timeout in milliseconds (60 seconds).
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;

/// Maximum allowed script execution timeout in milliseconds (10 minutes).
pub const MAX_TIMEOUT_MS: u64 = 600_000;

/// The most JSON a script's returned value may take, in bytes (32 KB). A
/// bigger value comes back as its first 32 KB of JSON, as a string, with a
/// note asking the model to filter inside the script, so one careless
/// `return` cannot flood the model's context.
pub const MAX_RETURN_BYTES: usize = 32 * 1024;

/// `value`, or, when its JSON is longer than [`MAX_RETURN_BYTES`], the start
/// of that JSON with a note saying it was cut and what to do instead.
pub fn bound_return_value(value: Value) -> Value {
    let json = serde_json::to_string(&value).unwrap_or_default();
    if json.len() <= MAX_RETURN_BYTES {
        return value;
    }
    let mut cut = MAX_RETURN_BYTES;
    while !json.is_char_boundary(cut) {
        cut -= 1;
    }
    Value::String(format!(
        "{}\n[Orbit cut this result off: it was {} bytes of JSON, and a script may return at most {MAX_RETURN_BYTES}. \
         Filter, slice or summarize inside the script and return only what you need, \
         or save it with fs.writeJson(path, value) and return the path.]",
        &json[..cut],
        json.len(),
    ))
}

/// A request to execute a JavaScript snippet in the embedded QuickJS-NG runtime.
#[derive(Debug, Clone)]
pub struct ScriptRequest {
    pub code: String,
    pub session: Option<String>,
    pub reset: bool,
    pub timeout_ms: u64,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl ScriptRequest {
    /// Parses a `run` tool argument object into a validated `ScriptRequest`.
    pub fn from_args(params: &Value) -> Result<Self, Error> {
        let script_code = params
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Error::new(
                    code::BAD_REQUEST,
                    "script requires a string `code` argument.",
                )
            })?
            .to_string();
        let session = match params.get("session") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::String(_)) => None,
            Some(_) => {
                return Err(Error::new(code::BAD_REQUEST, "`session` must be a string."));
            }
        };
        let reset = match params.get("reset") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return Err(Error::new(code::BAD_REQUEST, "`reset` must be a boolean."));
            }
        };
        let timeout_ms = match params.get("timeout_ms") {
            None | Some(Value::Null) => DEFAULT_TIMEOUT_MS,
            Some(v) => v
                .as_u64()
                .ok_or_else(|| {
                    Error::new(
                        code::BAD_REQUEST,
                        "`timeout_ms` must be a positive integer.",
                    )
                })?
                .clamp(100, MAX_TIMEOUT_MS),
        };
        Ok(Self {
            code: script_code,
            session,
            reset,
            timeout_ms,
            cancel: None,
        })
    }
}

/// The result of executing a JavaScript snippet.
#[derive(Debug, Clone)]
pub struct ScriptOutput {
    pub value: Value,
    pub logs: Vec<String>,
    pub duration_ms: u64,
}

impl ScriptOutput {
    /// Converts this script output into the standard Orbit tool result JSON object:
    /// `{ "text": formatted_text, "value": self.value, "logs": self.logs, "duration_ms": self.duration_ms }`.
    pub fn to_tool_value(&self) -> Value {
        let formatted_text = format_output_text(&self.value, &self.logs);
        json!({
            "text": formatted_text,
            "value": self.value,
            "logs": self.logs,
            "duration_ms": self.duration_ms,
        })
    }
}

fn format_output_text(value: &Value, logs: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !logs.is_empty() {
        parts.push(logs.join("\n"));
    }
    match value {
        Value::Null => {
            if parts.is_empty() {
                parts.push("Done.".to_string());
            }
        }
        Value::String(s) => parts.push(s.clone()),
        Value::Bool(b) => parts.push(b.to_string()),
        Value::Number(n) => parts.push(n.to_string()),
        Value::Array(_) | Value::Object(_) => {
            let formatted =
                serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
            parts.push(formatted);
        }
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_values_past_the_limit_are_cut_on_a_char_boundary() {
        let small = json!({ "rows": [1, 2, 3] });
        assert_eq!(bound_return_value(small.clone()), small);

        let at_limit = Value::String("a".repeat(MAX_RETURN_BYTES - 2));
        assert_eq!(bound_return_value(at_limit.clone()), at_limit);

        // Three-byte characters, so the cut lands inside one unless it moves.
        let big = json!({ "text": "界".repeat(MAX_RETURN_BYTES) });
        let Value::String(cut) = bound_return_value(big) else {
            panic!("a cut value is a string");
        };
        let (kept, note) = cut.split_once("\n[Orbit cut this result off").unwrap();
        assert!(kept.len() <= MAX_RETURN_BYTES && kept.len() > MAX_RETURN_BYTES - 4);
        assert!(kept.starts_with("{\"text\":\"界界"));
        assert!(note.contains(&format!("{} bytes of JSON", 3 * MAX_RETURN_BYTES + 11)));
        assert!(note.contains("inside the script"));
    }
}
