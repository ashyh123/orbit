//! Thin GPUI glue around [`orbit_agent_core::audit`].

use std::{path::PathBuf, time::Duration};

use gpui::App;
use orbit_agent::protocol::{self, Error};
use serde_json::Value;

pub use orbit_agent_core::audit::{
    activity_seq, clear_recent_activity, record_entry, write_prepared, ActivityEntry, PreparedAudit,
};

use super::Agents;

/// Resolves the active audit log path from the current agent socket path.
///
/// Always `None` in unit tests: there the socket path resolves to the real user
/// profile, so tests that dispatch tool calls (such as the fast router's) would
/// append to the user's audit log and push into the global recent-activity ring.
pub(crate) fn log_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    super::socket_path()?
        .parent()
        .map(protocol::audit_log_for_profile)
}

/// Captures the main-thread state needed to write an audit entry off the main thread.
pub(crate) fn prepare(
    connection: u64,
    tool: &str,
    params: &Value,
    outcome: &Result<Value, Error>,
    elapsed: Duration,
    cx: &App,
) -> Option<PreparedAudit> {
    let path = log_path()?;

    let (agent, space_id, peer_pid, peer_exe_path) = cx
        .global::<Agents>()
        .agents
        .get(&connection)
        .map(|agent| {
            (
                agent.name.clone(),
                agent.space_id,
                agent.peer_pid,
                agent.peer_exe_path.clone(),
            )
        })
        .unwrap_or((None, None, None, None));

    let space = space_id.map(|id| {
        crate::browser::space_names(cx)
            .into_iter()
            .find(|(sid, _)| *sid == id)
            .map(|(_, label)| label)
            .unwrap_or_else(|| format!("space:{id}"))
    });

    let params = if tool == "auth" {
        sanitize_auth_audit_params(params, outcome)
    } else {
        params.clone()
    };

    Some(PreparedAudit {
        path,
        connection,
        agent,
        tool: tool.to_string(),
        space,
        ok: outcome.is_ok(),
        error_code: outcome.as_ref().err().map(|err| err.code.to_string()),
        ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        params,
        peer_pid,
        peer_exe_path,
    })
}

fn sanitize_auth_audit_params(params: &Value, outcome: &Result<Value, Error>) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(action) = params.get("action").and_then(Value::as_str) {
        out.insert("action".into(), Value::String(action.to_string()));
    }
    if let Some(id) = params
        .get("id")
        .or_else(|| params.get("credential_id"))
        .and_then(Value::as_str)
    {
        out.insert("id".into(), Value::String(id.to_string()));
    }
    if let Some(field) = params.get("field").and_then(Value::as_str) {
        out.insert("field".into(), Value::String(field.to_string()));
    }
    out.insert("ok".into(), Value::Bool(outcome.is_ok()));
    if let Ok(val) = outcome {
        if let Some(logged_in) = val.get("logged_in").and_then(Value::as_bool) {
            out.insert("logged_in".into(), Value::Bool(logged_in));
        }
        if let Some(needs_handoff) = val.get("needs_handoff").and_then(Value::as_bool) {
            out.insert("needs_handoff".into(), Value::Bool(needs_handoff));
        }
    }
    Value::Object(out)
}

/// Returns up to `limit` most recent activity entries (newest first), optionally filtered by space label.
pub fn recent_activity(limit: usize, space_filter: Option<&str>) -> Vec<ActivityEntry> {
    let path = log_path();
    orbit_agent_core::audit::recent_activity_from(limit, space_filter, path.as_deref())
}

/// Returns the most recent activity entry for `space`, if any.
pub fn latest_for_space(space: &str) -> Option<ActivityEntry> {
    let path = log_path();
    orbit_agent_core::audit::latest_for_space_from(space, path.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitize_auth_audit_params_only_keeps_safe_fields() {
        let params = json!({
            "action": "login",
            "id": "cred-1",
            "field": "password",
            "password": "super-secret-value",
            "username": "alice",
            "totp": "123456"
        });
        let outcome = Ok(json!({
            "ok": true,
            "logged_in": false,
            "needs_handoff": true,
            "url": "https://example.com/mfa"
        }));
        let sanitized = sanitize_auth_audit_params(&params, &outcome);
        assert_eq!(
            sanitized,
            json!({
                "action": "login",
                "id": "cred-1",
                "field": "password",
                "ok": true,
                "logged_in": false,
                "needs_handoff": true
            })
        );
    }
}
