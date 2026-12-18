//! Read-only waits shared by standalone assertions and action postconditions.

use super::{poll_until_deadline, Session};
use crate::protocol::{diff, matches, validate_condition, PilotError};
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

pub(super) fn timeout(args: &mut Map<String, Value>) -> Result<Duration, PilotError> {
    let Some(value) = args.remove("timeout") else {
        return Ok(Duration::from_secs(5));
    };
    value
        .as_f64()
        .filter(|v| *v > 0.0 && *v <= 60.0)
        .map(Duration::from_secs_f64)
        .ok_or_else(|| PilotError::bad_request("timeout must be in (0, 60]"))
}

pub(super) struct Expectation {
    condition: Value,
    timeout: Duration,
}

impl Expectation {
    pub(super) fn parse(mut condition: Value) -> Result<Self, PilotError> {
        let fields = condition
            .as_object_mut()
            .ok_or_else(|| PilotError::bad_request("expect must be an object"))?;
        let timeout = timeout(fields)?;
        validate_condition(&condition)?;
        Ok(Self { condition, timeout })
    }

    pub(super) fn verify(self, session: &mut Session) -> Result<Value, PilotError> {
        let deadline = Instant::now() + self.timeout;
        poll_until_deadline(deadline, &self.condition.to_string(), |dl| {
            let frame = session.observe_until(false, None, dl)?;
            Ok(matches(&frame, &self.condition)?.then_some(()))
        })?;
        Ok(self.condition)
    }
}

impl Session {
    /// Wait for a semantic change to the latest observation. The frame counter
    /// advances on every draw, so it cannot serve as a change signal.
    pub(super) fn next_snapshot(
        &mut self,
        mut args: Map<String, Value>,
    ) -> Result<Value, PilotError> {
        let since = args
            .remove("since")
            .and_then(|value| value.as_u64())
            .ok_or_else(|| PilotError::bad_request("since must be the latest revision"))?;
        let deadline = Instant::now() + timeout(&mut args)?;
        if !args.is_empty() {
            return Err(PilotError::bad_request(
                "snapshot accepts only since and timeout",
            ));
        }
        let baseline = self
            .frame
            .clone()
            .filter(|_| since == self.revision)
            .ok_or_else(|| {
                PilotError::stale_ref("Take a fresh snapshot before waiting for changes")
            })?;
        // A successful sample is usable even if the remaining budget cannot
        // accommodate another round trip. Never suppress an actual I/O error.
        let mut reserve = Duration::from_millis(20);
        loop {
            let started = Instant::now();
            let mut public = match self.observe_until(false, None, deadline) {
                Ok(public) => public,
                Err(err) => {
                    if !self.transport_broken() {
                        self.frame = Some(baseline);
                        self.revision = since;
                    }
                    return Err(err);
                }
            };
            let delta = diff(&baseline, self.frame.as_ref().unwrap());
            let changed = ["added", "removed", "changed"]
                .iter()
                .any(|key| delta[key].as_array().is_some_and(|a| !a.is_empty()))
                || delta["state"].as_object().is_some_and(|s| !s.is_empty())
                || ["layer", "focus", "window", "surface"]
                    .iter()
                    .any(|key| delta.get(key).is_some());
            reserve = reserve.max(started.elapsed().saturating_mul(2));
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !changed && remaining > reserve {
                std::thread::sleep(Duration::from_millis(100).min(remaining / 2));
                if deadline.saturating_duration_since(Instant::now()) > reserve {
                    continue;
                }
            }
            public["changed"] = json!(changed);
            public["diff"] = delta;
            return Ok(public);
        }
    }
}
