//! Stdio MCP JSON-RPC 2.0 protocol framing and tool definitions for `gpui-pilot --mcp`.

use serde_json::{json, Value};

use crate::client::Session;

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "ui_snapshot",
            "description": "Settle layout and observe the current UI accessibility tree without taking a screenshot.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "ui_screenshot",
            "description": "Settle layout, capture a composited PNG screenshot, and return the current UI tree.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "ui_find",
            "description": "Find UI nodes matching a snapshot ref or semantic selector.",
            "inputSchema": {
                "type": "object",
                "properties": { "target": { "description": "Snapshot ref string or selector object" } },
                "required": ["target"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_click",
            "description": "Click a single target control via GPUI pointer dispatch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {},
                    "right": { "type": "boolean" },
                    "double": { "type": "boolean" }
                },
                "required": ["target"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_hover",
            "description": "Hover over a single target control.",
            "inputSchema": {
                "type": "object",
                "properties": { "target": {} },
                "required": ["target"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_drag",
            "description": "Drag from a single target control by logical pixel delta (dx, dy).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {},
                    "dx": { "type": "number" },
                    "dy": { "type": "number" }
                },
                "required": ["target", "dx", "dy"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_scroll",
            "description": "Scroll at a single target control by logical pixel delta (dx, dy).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {},
                    "dx": { "type": "number" },
                    "dy": { "type": "number" }
                },
                "required": ["target", "dx", "dy"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_type",
            "description": "Type text into the focused plain text input.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {},
                    "text": { "type": "string" }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_press",
            "description": "Send a GPUI keystroke to the focused control or window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {},
                    "key": { "type": "string" }
                },
                "required": ["key"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_resize",
            "description": "Resize the primary window within 320x240..4096x3072.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {},
                    "width": { "type": "number" },
                    "height": { "type": "number" }
                },
                "required": ["width", "height"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_diff",
            "description": "Return the diff produced by the most recent action.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "ui_expect",
            "description": "Poll until state, layer, focus, or selector target assertions hold.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "state": { "type": "object" },
                    "layer": { "type": "string" },
                    "focus": { "type": "string" },
                    "target": { "type": "object" },
                    "count": { "type": "integer" },
                    "timeout": { "type": "number" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "ui_note",
            "description": "Record a review note into the session report.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["defect", "friction", "unverified", "task"] },
                    "text": { "type": "string" },
                    "priority": { "type": "string", "enum": ["P0", "P1", "P2", "P3"] }
                },
                "required": ["kind", "text"],
                "additionalProperties": false
            }
        }),
    ]
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.into() },
    })
}

/// Handle a single MCP JSON-RPC 2.0 request. Returns `None` for notifications.
pub fn handle_message(msg: Value, session: Option<&mut Session>) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let id = msg.get("id").cloned();

    // Notifications carry no `id` and expect no reply.
    if method == "notifications/initialized" || id.is_none() {
        return None;
    }
    let id = id.unwrap();

    match method {
        "initialize" => Some(rpc_ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "gpui-pilot",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )),
        "tools/list" => Some(rpc_ok(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let Some(session) = session else {
                return Some(rpc_err(id, -32603, "No active UI review session"));
            };
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let Some(op) = name.strip_prefix("ui_") else {
                return Some(rpc_err(id, -32602, format!("Unknown tool: {name}")));
            };
            let mut cmd = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            cmd.insert("op".to_owned(), Value::String(op.to_owned()));
            let out = session.request(Value::Object(cmd));
            let is_error = out.get("ok").and_then(Value::as_bool) != Some(true);
            let text = serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_owned());
            Some(rpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error,
                }),
            ))
        }
        other => Some(rpc_err(id, -32601, format!("Method not found: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_and_tools_list_framing() {
        let init = handle_message(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": MCP_PROTOCOL_VERSION }
            }),
            None,
        )
        .unwrap();
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "gpui-pilot");

        assert!(handle_message(
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            None,
        )
        .is_none());

        let list = handle_message(
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            None,
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        for expected in [
            "ui_snapshot",
            "ui_find",
            "ui_click",
            "ui_hover",
            "ui_drag",
            "ui_scroll",
            "ui_type",
            "ui_press",
            "ui_resize",
            "ui_diff",
            "ui_expect",
            "ui_screenshot",
            "ui_note",
        ] {
            assert!(names.contains(&expected), "missing MCP tool {expected}");
        }
        assert_eq!(names.len(), 13);
    }
}
