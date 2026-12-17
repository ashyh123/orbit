//! One in-flight request per connection. Never consume a second line to
//! resynchronize: a timed-out request may have already dispatched an action.

use crate::protocol::{code, PilotError, ACTIONS};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Match Sedna's local JSONL transport, including base64 screenshots.
const MAX_REPLY_BYTES: usize = 48 * 1024 * 1024;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns true when the stream can no longer be used for another request.
pub fn is_transport_error(err: &PilotError) -> bool {
    err.code == code::DISCONNECTED
}

/// Newline-delimited JSON-RPC client over a local Unix domain socket.
pub struct SocketClient {
    path: PathBuf,
    stream: Option<UnixStream>,
    next_id: u64,
    pub default_method: String,
}

impl SocketClient {
    pub fn connect(path: &Path, default_method: impl Into<String>) -> Result<Self, PilotError> {
        let stream = UnixStream::connect(path)
            .map_err(|e| PilotError::disconnected(format!("connect {}: {e}", path.display())))?;
        Ok(Self {
            path: path.to_owned(),
            stream: Some(stream),
            next_id: 1,
            default_method: default_method.into(),
        })
    }

    pub(super) fn reconnect(&self) -> Result<Self, PilotError> {
        let mut client = Self::connect(&self.path, self.default_method.clone())?;
        client.hello()?;
        Ok(client)
    }

    pub(super) fn broken(&self) -> bool {
        self.stream.is_none()
    }

    pub(super) fn invalidate(&mut self) {
        self.stream = None;
    }

    pub fn hello(&mut self) -> Result<Value, PilotError> {
        self.call("hello", json!({ "protocol": 1 }))
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, PilotError> {
        self.call_with_timeout(method, params, None)
    }

    pub fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PilotError> {
        let stream = self.stream.as_ref().ok_or_else(|| {
            PilotError::disconnected("Connection lost. Reconnect before sending another request.")
        })?;
        let deadline = Instant::now()
            .checked_add(timeout.unwrap_or(DEFAULT_TIMEOUT))
            .ok_or_else(|| PilotError::bad_request("Invalid socket timeout"))?;
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|e| PilotError::failed(e.to_string()))?;
        line.push(b'\n');

        let reply = exchange(stream, &line, deadline)
            .and_then(|bytes| decode(&bytes, id))
            .and_then(|result| {
                if method == "hello" {
                    if result["protocol"].as_u64() != Some(1) {
                        return Err(PilotError::disconnected("Invalid hello protocol"));
                    }
                } else if method == self.default_method {
                    validate_ui(&params, &result)?;
                }
                Ok(result)
            });
        if reply.as_ref().is_err_and(is_transport_error) {
            self.invalidate();
        }
        reply
    }

    pub fn call_ui(&mut self, params: Value) -> Result<Value, PilotError> {
        self.call_ui_with_timeout(params, None)
    }

    pub fn call_ui_with_timeout(
        &mut self,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PilotError> {
        let method = self.default_method.clone();
        self.call_with_timeout(&method, params, timeout)
    }
}

fn timed_out() -> PilotError {
    PilotError::disconnected("timed out waiting for reply")
}

fn io_error(err: io::Error) -> PilotError {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => timed_out(),
        _ => PilotError::disconnected(format!("socket I/O failed: {err}")),
    }
}

fn remaining(deadline: Instant) -> Result<Duration, PilotError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(timed_out)
}

fn exchange(
    mut stream: &UnixStream,
    mut request: &[u8],
    deadline: Instant,
) -> Result<Vec<u8>, PilotError> {
    // SO_RCVTIMEO/SO_SNDTIMEO bound a single syscall. A partial reply must
    // consume the same time budget, even if more bytes keep arriving.
    let write_deadline = deadline.min(Instant::now() + WRITE_TIMEOUT);
    while !request.is_empty() {
        stream
            .set_write_timeout(Some(remaining(write_deadline)?))
            .map_err(io_error)?;
        match stream.write(request) {
            Ok(0) => return Err(PilotError::disconnected("socket write failed")),
            Ok(n) => request = &request[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io_error(err)),
        }
    }

    read_reply(stream, deadline, MAX_REPLY_BYTES, |s, timeout| {
        s.set_read_timeout(Some(timeout)).map_err(io_error)
    })
}

fn read_reply<R: Read>(
    mut reader: R,
    deadline: Instant,
    max_bytes: usize,
    mut before_read: impl FnMut(&mut R, Duration) -> Result<(), PilotError>,
) -> Result<Vec<u8>, PilotError> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        before_read(&mut reader, remaining(deadline)?)?;
        let n = match reader.read(&mut buf) {
            Ok(0) => return Err(PilotError::disconnected("peer closed connection")),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io_error(err)),
        };
        remaining(deadline)?;
        if bytes.len() + n > max_bytes {
            return Err(PilotError::disconnected("Oversized socket reply"));
        }
        bytes.extend_from_slice(&buf[..n]);
        if let Some(end) = buf[..n].iter().position(|b| *b == b'\n') {
            if end + 1 != n {
                return Err(PilotError::disconnected("Unexpected data after reply"));
            }
            return Ok(bytes);
        }
    }
}

// Deserialize the envelope directly so duplicate IDs, mixed result/error
// replies, and malformed host errors cannot be accepted as a valid reply.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply {
    Success { id: u64, result: Value },
    Error { id: u64, error: Value },
}

fn decode(bytes: &[u8], expected: u64) -> Result<Value, PilotError> {
    let reply: Reply = serde_json::from_slice(bytes)
        .map_err(|_| PilotError::disconnected("Invalid socket reply envelope"))?;
    match reply {
        Reply::Success { id, result } if id == expected => Ok(result),
        Reply::Error { id, error } if id == expected => {
            let (Some(code), Some(message)) = (error["code"].as_str(), error["message"].as_str())
            else {
                return Err(PilotError::disconnected("Invalid socket error reply"));
            };
            Err(match code {
                code::BAD_REQUEST => PilotError::bad_request(message),
                code::STALE_REF => PilotError::stale_ref(message),
                code::DISCONNECTED => PilotError::disconnected(message),
                "" => PilotError::disconnected("Invalid socket reply error code"),
                _ => PilotError::failed(message),
            })
        }
        _ => Err(PilotError::disconnected(format!(
            "Socket reply ID does not match request {expected}"
        ))),
    }
}

fn validate_ui(params: &Value, result: &Value) -> Result<(), PilotError> {
    match params["op"].as_str() {
        Some("list_windows") if !valid_listing(result) => {
            Err(PilotError::disconnected("Invalid window list reply"))
        }
        Some("observe") if !valid_observation(params, result) => {
            Err(PilotError::disconnected("Invalid observation reply"))
        }
        Some(op) if ACTIONS.contains(&op) => {
            if result["dispatched"] != true
                || !result["frame"].is_u64()
                || result.as_object().is_none_or(|obj| obj.len() != 2)
            {
                return Err(PilotError::disconnected("Invalid dispatch acknowledgement"));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// Only the observation path runs expose(). A listing must not pass through
// arbitrary fields (in particular a stale frame's nodes or screenshot).
fn valid_listing(result: &Value) -> bool {
    let Some(windows) = result["windows"].as_array() else {
        return false;
    };
    let mut ids = HashSet::new();
    result.as_object().is_some_and(|obj| obj.len() == 1)
        && windows.iter().all(|window| {
            window["window"].as_u64().is_some_and(|id| ids.insert(id))
                && fields_match(window, |key, value| match key {
                    "window" => true,
                    "kind" | "title" => value.is_string(),
                    "focused" | "active" => value.is_boolean(),
                    _ => false,
                })
        })
}

fn fields_match(object: &Value, valid: fn(&str, &Value) -> bool) -> bool {
    object
        .as_object()
        .is_some_and(|obj| obj.iter().all(|(key, value)| valid(key, value)))
}

fn valid_observation(params: &Value, result: &Value) -> bool {
    if result["ready"] == false {
        return result.as_object().is_some_and(|obj| obj.len() == 1);
    }
    let Some(nodes) = result["nodes"].as_array() else {
        return false;
    };
    let mut keys = HashSet::new();
    result["ready"] == true
        && result["surface"].is_u64()
        && result["frame"].is_u64()
        && (params["window"].is_null() || result["window"] == params["window"])
        && (params["capture"] == true) == result["png"].is_string()
        && fields_match(result, |key, value| match key {
            "window" => value.is_u64(),
            "state" => value.is_object(),
            "layer" | "focus" | "png" => value.is_string(),
            "ready" | "frame" | "surface" | "nodes" => true,
            _ => false,
        })
        && nodes.iter().all(|node| {
            node["key"]
                .as_str()
                .is_some_and(|key| !key.is_empty() && keys.insert(key))
                && valid_node(node)
        })
}

fn valid_node(node: &Value) -> bool {
    node["token"]
        .as_str()
        .is_some_and(|token| !token.is_empty())
        && node["id"].is_string()
        && node["role"].is_string()
        && fields_match(node, |key, value| match key {
            "key" | "token" | "focus_key" | "role" | "id" => true,
            "name" | "toggled" | "value" => value.is_string(),
            "focused" | "clickable" | "hit" | "selected" | "expanded" | "disabled" => {
                value.is_boolean()
            }
            "children" => value
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string)),
            "bounds" => value
                .as_array()
                .is_some_and(|a| a.len() == 4 && a.iter().all(Value::is_number)),
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_require_one_outcome_and_the_exact_unsigned_request_id() {
        for line in [
            "garbage",
            r#"[1,{}]"#,
            r#"{"result":{}}"#,
            r#"{"id":1}"#,
            r#"{"id":"1","result":{}}"#,
            r#"{"id":1.0,"result":{}}"#,
            r#"{"id":2,"result":{}}"#,
            r#"{"id":2,"error":{"code":"bad_request","message":"wrong call"}}"#,
            r#"{"id":2,"id":1,"result":{}}"#,
            r#"{"id":1,"error":null}"#,
            r#"{"id":1,"result":{},"error":null}"#,
            r#"{"id":1,"result":{},"error":{"code":"failed","message":"secret"}}"#,
            r#"{"id":1,"error":{"code":"failed"}}"#,
            r#"{"id":1,"error":{"code":23,"message":"secret"}}"#,
            r#"{"id":1,"error":["bad_request","secret"]}"#,
        ] {
            let error = decode(line.as_bytes(), 1).expect_err(line);
            assert!(is_transport_error(&error), "{line}: {error}");
            assert!(!error.message.contains("secret"));
        }

        let error = decode(
            br#"{"id":1,"error":{"code":"stale_ref","message":"moved"}}"#,
            1,
        )
        .unwrap_err();
        assert_eq!(error, PilotError::stale_ref("moved"));
    }

    #[test]
    fn results_must_match_the_requested_operation_and_window() {
        let list = json!({"op":"list_windows"});
        let observe = json!({"op":"observe", "window": 2});
        let press = json!({"op":"press"});
        let frame = json!({
            "ready":true, "window":2, "surface":4, "frame":1,
            "nodes":[{"key":"a","id":"root","role":"Window","token":"secret"}]
        });
        let listing = json!({"windows":[{"window":2}]});
        let ack = json!({"dispatched":true, "frame":1});
        validate_ui(&observe, &frame).unwrap();
        validate_ui(&observe, &json!({"ready":false})).unwrap();
        validate_ui(&list, &listing).unwrap();
        validate_ui(&press, &ack).unwrap();

        for (command, result) in [
            (&list, frame.clone()),
            (&list, json!({"windows":[], "nodes":frame["nodes"]})),
            (&list, json!({"windows":[{"window":2,"png":"secret"}]})),
            (&list, json!({"windows":[{"window":2},{"window":2}]})),
            (&list, json!({"windows":[{"window":"2"}]})),
            (&observe, listing),
            (&observe, json!({"ready":true})),
            (&observe, json!({"ready":"false"})),
            (&press, frame.clone()),
            (&press, json!({"dispatched":false, "frame":1})),
            (&press, json!({"dispatched":true})),
        ] {
            assert!(validate_ui(command, &result).is_err(), "{command} {result}");
        }
        for (key, value) in [
            ("window", json!(3)),
            ("surface", Value::Null),
            ("frame", json!(1.25)),
            ("nodes", json!([null])),
            ("nodes", json!([frame["nodes"][0], frame["nodes"][0]])),
            ("token", json!("secret")),
            ("png", json!("secret")),
        ] {
            let mut malformed = frame.clone();
            malformed[key] = value;
            assert!(validate_ui(&observe, &malformed).is_err(), "{key}");
        }
    }

    #[test]
    fn oversized_reply_is_rejected_at_max_reply_bytes_without_large_allocation() {
        let deadline = Instant::now() + Duration::from_secs(5);
        let ok_line = br#"{"id":1,"result":{}}"#.to_vec();
        let mut at_limit = ok_line.clone();
        at_limit.push(b'\n');
        let limit = at_limit.len();

        let bytes = read_reply(io::Cursor::new(&at_limit), deadline, limit, |_, _| Ok(())).unwrap();
        assert_eq!(bytes, at_limit);

        let over_limit = format!("{{\"id\":1,\"result\":\"{}\"}}\n", "x".repeat(limit));
        let err = read_reply(
            io::Cursor::new(over_limit.as_bytes()),
            deadline,
            limit,
            |_, _| Ok(()),
        )
        .unwrap_err();
        assert!(is_transport_error(&err));
        assert!(err.message.contains("Oversized socket reply"));
        const { assert!(MAX_REPLY_BYTES >= 48 * 1024 * 1024) };
    }
}
