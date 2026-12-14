//! Thin GPUI glue around [`orbit_agent_core::audit`].

use std::{path::PathBuf, time::Duration};

use gpui::App;
use orbit_agent::protocol::{self, Error};
use serde_json::Value;

pub use orbit_agent_core::audit::{
    activity_seq, civil_from_days, clear_recent_activity, record_entry, write_prepared,
    ActivityEntry, PreparedAudit,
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

    Some(PreparedAudit {
        path,
        connection,
        agent,
        tool: tool.to_string(),
        space,
        ok: outcome.is_ok(),
        error_code: outcome.as_ref().err().map(|err| err.code.to_string()),
        ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        params: params.clone(),
        peer_pid,
        peer_exe_path,
    })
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
