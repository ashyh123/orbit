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

/// The whole TypeScript declaration surface of the Orbit JavaScript SDK, for
/// `orbit.help()`: the core the `script` tool carries, then the rest.
pub const SDK_DTS: &str = concat!(include_str!("sdk.d.ts"), include_str!("sdk-more.d.ts"));

/// The less common part of [`SDK_DTS`], for `orbit.help("more")`.
pub const SDK_DTS_MORE: &str = include_str!("sdk-more.d.ts");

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

/// Extracts a top-level inline `{ "image": { "data": <non-empty str>, "mime"|"mimeType"? } }`
/// object from `value` before [`bound_return_value`] runs, so large base64
/// screenshots pass through as MCP `ImageContent` without being truncated at 32 KB.
pub fn extract_inline_image(value: &mut Value) -> Option<Value> {
    let obj = value.as_object_mut()?;
    let img_obj = obj.get("image")?.as_object()?;
    let data = img_obj
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let mime = img_obj
        .get("mime")
        .or_else(|| img_obj.get("mimeType"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("image/png")
        .to_string();
    obj.remove("image");
    Some(json!({ "data": data, "mime": mime }))
}

/// The result of executing a JavaScript snippet.
#[derive(Debug, Clone)]
pub struct ScriptOutput {
    pub value: Value,
    pub image: Option<Value>,
    pub logs: Vec<String>,
    pub duration_ms: u64,
    /// The run opened a tab and did not `release`: without a session, its
    /// Space and Page handles end with the run.
    pub left_tabs_open: bool,
}

impl ScriptOutput {
    /// Converts this script output into the standard Orbit tool result JSON object.
    ///
    /// Emits top-level `"image"` when an inline image was extracted, and omits
    /// `"text"` when only an image was returned (`logs` empty and remaining
    /// `value` is `null` or `{}`).
    pub fn to_tool_value(&self) -> Value {
        let mut obj = serde_json::Map::new();
        let only_image = self.image.is_some()
            && self.logs.is_empty()
            && match &self.value {
                Value::Null => true,
                Value::Object(map) => map.is_empty(),
                _ => false,
            };
        if !only_image {
            obj.insert(
                "text".to_string(),
                Value::String(format_output_text(&self.value, &self.logs)),
            );
        }
        if let Some(ref image) = self.image {
            obj.insert("image".to_string(), image.clone());
        }
        obj.insert("value".to_string(), self.value.clone());
        obj.insert("logs".to_string(), json!(self.logs));
        obj.insert("duration_ms".to_string(), json!(self.duration_ms));
        Value::Object(obj)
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
                parts.push(
                    "Done. (No output returned or logged; end with `return <value>` or `console.log(...)` to see a value.)".to_string(),
                );
            }
        }
        Value::String(s) => parts.push(s.clone()),
        Value::Bool(b) => parts.push(b.to_string()),
        Value::Number(n) => parts.push(n.to_string()),
        Value::Array(_) | Value::Object(_) => {
            let formatted = serde_json::to_string(value).unwrap_or_else(|_| value.to_string());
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

    #[test]
    fn extract_inline_image_pulls_large_image_before_bounding_and_omits_text_when_alone() {
        let big_b64 = "A".repeat(45_000);
        let mut val = json!({
            "image": { "data": big_b64, "mimeType": "image/jpeg" }
        });
        let extracted = extract_inline_image(&mut val).expect("should extract image");
        assert_eq!(extracted["data"], Value::String(big_b64.clone()));
        assert_eq!(extracted["mime"], Value::String("image/jpeg".to_string()));
        assert_eq!(val, json!({}));

        let out = ScriptOutput {
            value: bound_return_value(val),
            image: Some(extracted),
            logs: vec![],
            duration_ms: 12,
            left_tabs_open: false,
        };
        let tool_val = out.to_tool_value();
        assert!(tool_val.get("text").is_none());
        assert_eq!(tool_val["image"]["data"], Value::String(big_b64));
        assert_eq!(
            tool_val["image"]["mime"],
            Value::String("image/jpeg".to_string())
        );
    }

    #[test]
    fn extract_inline_image_ignores_empty_or_missing_data_and_keeps_text_with_logs() {
        let mut empty = json!({ "image": { "data": "", "mime": "image/png" } });
        assert!(extract_inline_image(&mut empty).is_none());

        let mut with_extra = json!({
            "image": { "data": "iVBOR" },
            "ok": true
        });
        let extracted = extract_inline_image(&mut with_extra).expect("should extract image");
        assert_eq!(extracted, json!({ "data": "iVBOR", "mime": "image/png" }));
        assert_eq!(with_extra, json!({ "ok": true }));

        let out = ScriptOutput {
            value: with_extra,
            image: Some(extracted),
            logs: vec!["captured".to_string()],
            duration_ms: 5,
            left_tabs_open: false,
        };
        let tool_val = out.to_tool_value();
        assert_eq!(
            tool_val["text"],
            Value::String("captured\n{\"ok\":true}".to_string())
        );
        assert_eq!(
            tool_val["image"]["data"],
            Value::String("iVBOR".to_string())
        );
    }
}
