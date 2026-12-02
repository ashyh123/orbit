//! Embedded QuickJS-NG script runtime for Orbit Agent programmable control flow.

pub mod host;
mod located;
pub mod runtime;
pub mod session_host;
pub mod transform;

use std::sync::{atomic::AtomicBool, Arc};

use serde_json::{json, Value};

pub use runtime::SessionManager;

/// High-level Orbit JavaScript SDK loaded once per QuickJS context.
pub const SDK_JS: &str = include_str!("sdk.js");

/// Default script execution timeout in milliseconds (60 seconds).
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;

/// Maximum allowed script execution timeout in milliseconds (10 minutes).
pub const MAX_TIMEOUT_MS: u64 = 600_000;

/// A request to execute a JavaScript snippet in the embedded QuickJS-NG runtime.
#[derive(Debug, Clone)]
pub struct ScriptRequest {
    pub code: String,
    pub session: Option<String>,
    pub reset: bool,
    pub timeout_ms: u64,
    pub cancel: Option<Arc<AtomicBool>>,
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
