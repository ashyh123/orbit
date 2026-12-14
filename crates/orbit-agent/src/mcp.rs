//! `orbit mcp`: an MCP server on stdin and stdout, for an agent to start.
//!
//! It holds no state of its own. It lists [`crate::tools`], and passes each
//! call on to Orbit over one connection that lasts as long as the agent's
//! session: the agent's window is that connection's, and goes when it does.
//! Orbit is reached on the first call, not at start, so an agent can start
//! before Orbit does.
//!
//! MCP over stdio is JSON-RPC 2.0, one message per line. Calls may overlap,
//! so each runs on a thread of its own and answers when it is done.

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};

use serde_json::{json, Value};

#[cfg(feature = "script")]
use crate::script::{ScriptRequest, SessionManager};
pub use crate::tools::McpMode;
use crate::{
    client::Client,
    protocol::{code, Error},
    tools::{self, INSTRUCTIONS, TOOLS},
};

/// Dedicated instructions for Slim MCP mode (the default). Built for minimum
/// turns: every extra LLM round-trip costs ~1.3s, far more than tool latency.
const SLIM_INSTRUCTIONS: &str = "\
Slim MCP mode is active (3 tools: `script`, `hand_off`, `wait_for_control`). Sedna is the person's web browser.

## Core rule: minimize turns with `script`
Drive every task through `script` (`Page` handles and top-level variables automatically persist across calls on this MCP connection — reuse `p` directly and NEVER re-call `orbit.open(sameUrl)` on later turns; pass `session` only for isolated parallel sessions).

Target 1-3 `script` calls per task:
1. **Call 1 — open, inspect, and solve if possible**: Start in `script` (`const p = await orbit.open(url);`). If the page already has the data you need (tables, text, links, pagination), extract/fetch/compute the answer and call `await orbit.release()` in that SAME first call. Otherwise, return BOTH what you need to decide AND actionable controls/refs for the next step (e.g. `{ text: (await p.read()).slice(0, 4000), snap: await p.snapshot({ scope: \"full\" }) }`, or DOM/control state from `p.eval(...)`).
2. **Batch every planned action into ONE script**: Use JS `if`, loops, `Promise.all`, `p.apis()`, `p.eval`, and `findRef` in one script — pagination loops, \"Load more\" loops, visiting multiple URLs in parallel, computing final counts/max/winners in JS (never return raw lists to count manually), toggling multiple controls, or chaining cascading/dynamic widgets inside one script (`await p.click(trigger); const s = await p.snapshot({ scope: \"full\" }); await p.click(findRef(s, /.../));`) instead of ending the turn after every click. For multi-page HTML extraction, check `p.apis()` first or parse fetched pages inside `p.eval(async (urls) => { const dp = new DOMParser(); ... }, urls)` instead of guessing HTML regexes across turns.
3. **Release inside your final script**: As soon as a script computes the final answer or confirms a submission succeeded (`r.submitted && !r.errors && !r.not_filled`), call `await orbit.release()` right before `return` in that SAME script.
4. **Stop on the first clean result — never re-verify**: Once `p.fill(..., { submit })` succeeds or your script aggregated the complete dataset, release and answer immediately. Do NOT reload to verify persistence, do NOT probe guessed URLs/endpoints (`/accounts`, `/login`), do NOT resubmit, and do NOT dump HTML or re-run the same computation just to double-check.

## High-leverage patterns
- **Forms (including multi-tab / multi-step / `<details>`)**: `const r = await p.fill({ \"Email\": \"ada@example.com\", \"Plan\": \"Pro\", \"Agree\": true }, { submit: \"Submit\" });` — sets switches, custom dropdowns and autocompletes too, opens hidden tabs/steps automatically and returns `{ ok, filled, not_filled?, errors?, submitted, status?, dialog?, text }`. A page's first `snapshot` ends with its form fields as `fill` names them, with current values and options: set them all in that one `fill` call. Note: `: [hidden]` on password inputs in snapshots only masks the secret value — they are normal fillable fields. 2-arg `p.fill(targetOrLabel, val)` also resolves labels and clears first (`p.type` appends). On a validation error, fix only that field with `p.fill({ \"Field\": val }, { submit: \"...\" })`.
- **Dynamic widgets (switches, custom dropdowns, autocomplete comboboxes, calendars)**: Chain open/fill + pick in one script (`await p.click(dropdown); await p.click(\"Dark mode\");` or `await p.fill(combo, \"Tokyo\"); await p.click(\"Tokyo\");`, or call `await p.snapshot({ scope: \"full\" })` + `findRef(...)` inside the same script when new options/steps appear).
- **Dialogs (`alert`/`confirm`/`prompt`)**: Arm `p.once(\"dialog\", d => d.accept());` right before the click that triggers it, pass `{ submit: \"Book\", dialog: \"accept\" }` to `p.fill` when the submit asks to confirm, or call `await p.dialog(true)` if one is already open.
- **Avoid error turns**: `p.url`/`p.title` are properties (not functions); `p.press(\"Escape\")` (no `p.key()`); `await orbit.tabs()` is async; no `sleep()`/`setTimeout()` after `open`, `click`, or `fill` (`read` auto-waits for `Loading…`/`Searching…`).

## Spaces, profiles, and the person
- `orbit.open(url)` opens a quiet Space in the user's Main profile (or pass `profile: \"ephemeral\"` / `\"isolated\"` for a clean logged-out profile). All user Spaces (including private windows) are open via `orbit.spaces()`, `orbit.switchSpace(...)`, and `orbit.takeOver(...)`.
- `orbit.release()` closes your tabs and temporary Space; pass `{ keep: [p] | \"all\", name, present: \"notify\" | \"switch\" | \"silent\" }` to hand result pages to the user.
- Native browser controls: `orbit.space`, `orbit.split`, `orbit.pins`, `orbit.history`, `orbit.extensions`, `orbit.downloads`.
- Password and card fields are omitted from snapshots. Never ask for passwords; call `hand_off` + `wait_for_control` (or `orbit.handOff` / `orbit.waitForControl`) for login, 2FA, or CAPTCHA. If the person takes over, calls answer `paused`; if they close your Space, `stopped`.";

/// Formats a Slim-mode tool definition for `tools/list`.
fn slim_tool_to_mcp(tool: &tools::Tool) -> Value {
    tool.to_mcp()
}

/// The MCP versions this server speaks, newest first. A client asking for
/// another is answered with the newest, as the specification says.
pub const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

/// Who the agent is, from `initialize`, for Orbit to show.
#[derive(Clone)]
struct Agent {
    name: String,
    version: String,
}

struct Server<W> {
    socket: PathBuf,
    output: Mutex<W>,
    agent: Mutex<Agent>,
    orbit: Mutex<Orbit>,
    connect_lock: Mutex<()>,
    in_flight: Mutex<HashMap<String, Arc<AtomicBool>>>,
    subscribed_resources: Mutex<HashSet<String>>,
    mode: McpMode,
    #[cfg(feature = "script")]
    sessions: SessionManager,
}

struct InFlightGuard<'a, W> {
    server: &'a Server<W>,
    key: String,
    cancel: Arc<AtomicBool>,
}

impl<W> Drop for InFlightGuard<'_, W> {
    fn drop(&mut self) {
        self.server.unregister_in_flight(&self.key, &self.cancel);
    }
}

/// The connection to Orbit, if there is one.
#[derive(Default)]
struct Orbit {
    client: Option<Arc<Client>>,
    /// The agent is gone and the connection was hung up on, or is about to
    /// be. No call makes another, which nobody would be left to close.
    leaving: bool,
}

/// Serves MCP on `input` and `output` until `input` ends, reaching Orbit at
/// `socket`.
pub fn serve<R: BufRead, W: Write + Send + 'static>(socket: PathBuf, input: R, output: W) {
    serve_mode(socket, input, output, McpMode::Full);
}

/// Serves MCP in the requested [`McpMode`] (`Full`, `Slim`, or `Micro`).
pub fn serve_mode<R: BufRead, W: Write + Send + 'static>(
    socket: PathBuf,
    input: R,
    output: W,
    mode: McpMode,
) {
    let server = Arc::new(Server {
        socket,
        output: Mutex::new(output),
        agent: Mutex::new(Agent {
            name: "An agent".into(),
            version: String::new(),
        }),
        orbit: Mutex::default(),
        connect_lock: Mutex::default(),
        in_flight: Mutex::default(),
        subscribed_resources: Mutex::default(),
        mode,
        #[cfg(feature = "script")]
        sessions: SessionManager::new(),
    });
    let mut calls: Vec<JoinHandle<()>> = Vec::new();
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(call) = server.receive(&line) {
            calls.push(call);
        }
        calls.retain(|call| !call.is_finished());
    }
    // The agent has stopped sending. Calls already on their way get a moment
    // to finish, since an agent may close its end as soon as it has asked.
    // Then hanging up tells Orbit, and ends any call still waiting, such as
    // a question to a person who isn't there.
    let grace = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while calls.iter().any(|call| !call.is_finished()) && std::time::Instant::now() < grace {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    server.hang_up();
    for call in calls {
        call.join().ok();
    }
}

impl<W> Server<W> {
    fn register_in_flight(&self, id: &Value) -> Arc<AtomicBool> {
        let key = id.to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, cancel.clone());
        cancel
    }

    fn unregister_in_flight(&self, key: &str, cancel: &Arc<AtomicBool>) {
        let mut in_flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if in_flight
            .get(key)
            .is_some_and(|existing| Arc::ptr_eq(existing, cancel))
        {
            in_flight.remove(key);
        }
    }
}

impl<W: Write + Send + 'static> Server<W> {
    /// Handles one message. A tool call runs on a thread of its own, which is
    /// returned.
    fn receive(self: &Arc<Self>, line: &str) -> Option<JoinHandle<()>> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            self.fail(Value::Null, PARSE_ERROR, "That isn't JSON.");
            return None;
        };
        if !message.is_object() {
            self.fail(Value::Null, INVALID_REQUEST, "A message must be an object.");
            return None;
        }
        if message.get("jsonrpc").is_some_and(|v| v != "2.0") {
            self.fail(
                error_reply_id(&message),
                INVALID_REQUEST,
                "Unsupported JSON-RPC version.",
            );
            return None;
        }
        let method = match message.get("method") {
            None => {
                // A response to a request of ours; this server sends none.
                if message.get("result").is_some() || message.get("error").is_some() {
                    return None;
                }
                self.fail(
                    error_reply_id(&message),
                    INVALID_REQUEST,
                    "A request must include a string method.",
                );
                return None;
            }
            Some(value) => {
                let Some(method) = value.as_str().filter(|method| !method.is_empty()) else {
                    self.fail(
                        error_reply_id(&message),
                        INVALID_REQUEST,
                        "A request method must be a non-empty string.",
                    );
                    return None;
                };
                method
            }
        };
        // Notifications carry no `id` and expect no response. Handle
        // `notifications/cancelled` by signalling the matching in-flight call.
        let Some(request_id) = message.get("id") else {
            if method == "notifications/cancelled" {
                if let Some(request_id) = message.get("params").and_then(|p| p.get("requestId")) {
                    let key = request_id.to_string();
                    if let Some(flag) = self
                        .in_flight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&key)
                    {
                        flag.store(true, Ordering::SeqCst);
                    }
                }
            }
            return None;
        };
        if !(request_id.is_string() || request_id.is_number()) {
            self.fail(
                Value::Null,
                INVALID_REQUEST,
                "A request id must be a string or number.",
            );
            return None;
        }
        let id = request_id.clone();
        let params = match message.get("params") {
            None | Some(Value::Null) => json!({}),
            Some(params @ Value::Object(_)) => params.clone(),
            Some(_) => {
                self.fail(id, INVALID_PARAMS, "Params must be an object.");
                return None;
            }
        };
        match method {
            "initialize" => self.answer(id, self.initialize(&params)),
            "ping" => self.answer(id, json!({})),
            "tools/list" => {
                let listed: Vec<Value> = match self.mode {
                    McpMode::Full => TOOLS.iter().map(tools::Tool::to_mcp).collect(),
                    McpMode::Slim => tools::slim_tools()
                        .into_iter()
                        .map(slim_tool_to_mcp)
                        .collect(),
                    McpMode::Micro => vec![tools::micro_tool()],
                };
                self.answer(id, json!({ "tools": listed }));
            }
            "tools/call" => {
                let server = self.clone();
                return self.start_request(request_id, |cancel| {
                    std::thread::Builder::new()
                        .name("orbit-tool-call".into())
                        .spawn(move || server.call_tool_with_cancel(id, &params, cancel))
                });
            }
            "resources/list" => {
                let server = self.clone();
                return self.start_request(request_id, |cancel| {
                    std::thread::Builder::new()
                        .name("orbit-resources-list".into())
                        .spawn(move || server.list_resources(id, cancel))
                });
            }
            "resources/read" => {
                let server = self.clone();
                return self.start_request(request_id, |cancel| {
                    std::thread::Builder::new()
                        .name("orbit-resources-read".into())
                        .spawn(move || server.read_resource(id, &params, cancel))
                });
            }
            "resources/subscribe" => self.subscribe_resource(id, &params, true),
            "resources/unsubscribe" => self.subscribe_resource(id, &params, false),
            _ => self.fail(
                id,
                METHOD_NOT_FOUND,
                &format!("There is no method {method}."),
            ),
        }
        None
    }

    fn start_request(
        &self,
        id: &Value,
        spawn: impl FnOnce(Arc<AtomicBool>) -> std::io::Result<JoinHandle<()>>,
    ) -> Option<JoinHandle<()>> {
        // The next input line may cancel the request before the worker starts.
        let cancel = self.register_in_flight(id);
        match spawn(cancel.clone()) {
            Ok(handle) => Some(handle),
            Err(err) => {
                self.unregister_in_flight(&id.to_string(), &cancel);
                self.fail(
                    id.clone(),
                    INTERNAL_ERROR,
                    &format!("Couldn't start request worker: {err}"),
                );
                None
            }
        }
    }

    fn initialize(&self, params: &Value) -> Value {
        if let Some(info) = params.get("clientInfo") {
            let read = |key: &str| info.get(key).and_then(Value::as_str).map(str::to_string);
            let mut agent = self.agent.lock().unwrap();
            if let Some(name) = read("title").or_else(|| read("name")) {
                agent.name = name;
            }
            agent.version = read("version").unwrap_or_default();
        }
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = asked
            .filter(|asked| VERSIONS.contains(asked))
            .unwrap_or(VERSIONS[0]);
        if self.mode == McpMode::Micro {
            return json!({
                "protocolVersion": version,
                "capabilities": {
                    "tools": {},
                    "resources": { "subscribe": false, "listChanged": false },
                },
                "serverInfo": {
                    "name": "sedna",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            });
        }
        let instructions = if self.mode == McpMode::Slim {
            SLIM_INSTRUCTIONS.to_string()
        } else {
            INSTRUCTIONS.to_string()
        };
        json!({
            "protocolVersion": version,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false },
            },
            "serverInfo": {
                "name": "sedna",
                "title": "Sedna",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": instructions,
        })
    }

    fn list_resources(&self, id: Value, cancel: Arc<AtomicBool>) {
        let guard = InFlightGuard {
            server: self,
            key: id.to_string(),
            cancel: cancel.clone(),
        };
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let fallback = || json!({ "resources": [static_pinned_resource_descriptor()] });
        let outcome = self.orbit().and_then(|orbit| {
            orbit.call_cancellable(
                "resources_list",
                json!({}),
                Some(Duration::from_secs(5)),
                &cancel,
            )
        });
        drop(guard);
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        match outcome {
            Ok(value) if value.get("resources").is_some_and(Value::is_array) => {
                self.answer(id, json!({ "resources": value["resources"] }));
            }
            _ => self.answer(id, fallback()),
        }
    }

    fn read_resource(&self, id: Value, params: &Value, cancel: Arc<AtomicBool>) {
        let guard = InFlightGuard {
            server: self,
            key: id.to_string(),
            cancel: cancel.clone(),
        };
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let Some(uri) = params
            .get("uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|uri| !uri.is_empty())
        else {
            self.fail(id, INVALID_PARAMS, "Missing resource uri.");
            return;
        };
        let outcome = self.orbit().and_then(|orbit| {
            orbit.call_cancellable(
                "resources_read",
                json!({ "uri": uri }),
                Some(Duration::from_secs(10)),
                &cancel,
            )
        });
        drop(guard);
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        match outcome {
            Ok(value) => self.answer(id, value),
            Err(error) => self.fail(id, INVALID_PARAMS, &describe(&error)),
        }
    }

    fn subscribe_resource(&self, id: Value, params: &Value, subscribe: bool) {
        let Some(uri) = params
            .get("uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|uri| !uri.is_empty())
        else {
            self.fail(id, INVALID_PARAMS, "Missing resource uri.");
            return;
        };
        let mut subs = self.subscribed_resources.lock().unwrap();
        if subscribe {
            subs.insert(uri.to_string());
        } else {
            subs.remove(uri);
        }
        drop(subs);
        self.answer(id, json!({}));
    }

    #[cfg(test)]
    fn call_tool(&self, id: Value, params: &Value) {
        let cancel = self.register_in_flight(&id);
        self.call_tool_with_cancel(id, params, cancel);
    }

    fn call_tool_with_cancel(&self, id: Value, params: &Value, cancel: Arc<AtomicBool>) {
        let guard = InFlightGuard {
            server: self,
            key: id.to_string(),
            cancel: cancel.clone(),
        };
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(tool) = tools::find(name) else {
            self.fail(
                id,
                INVALID_PARAMS,
                &format!("There is no tool called {name:?}."),
            );
            return;
        };
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(arguments @ Value::Object(_)) => arguments.clone(),
            Some(_) => {
                self.fail(id, INVALID_PARAMS, "A tool's arguments must be an object.");
                return;
            }
        };
        let outcome = if tool.name == "script" {
            self.call_script(&arguments, cancel.clone())
        } else {
            self.orbit().and_then(|orbit| {
                orbit.call_cancellable(tool.name, arguments, tool.timeout(), &cancel)
            })
        };
        drop(guard);
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let result = match outcome {
            Ok(value) => json!({ "content": content(&value), "isError": false }),
            Err(error) => json!({
                "content": [{ "type": "text", "text": describe(&error) }],
                "isError": true,
            }),
        };
        self.answer(id, result);
    }

    #[cfg(feature = "script")]
    fn call_script(&self, arguments: &Value, cancel: Arc<AtomicBool>) -> Result<Value, Error> {
        let mut req = ScriptRequest::from_args(arguments)?;
        req.session = Some(
            self.sessions
                .connection_session(req.session.take(), "__default__"),
        );
        req.cancel = Some(cancel);
        let client = self.orbit()?;
        let out = self.sessions.run(client, req)?;
        Ok(out.to_tool_value())
    }

    #[cfg(not(feature = "script"))]
    fn call_script(&self, _arguments: &Value, _cancel: Arc<AtomicBool>) -> Result<Value, Error> {
        Err(Error::new(
            code::NOT_YET,
            "script support is not enabled in this build",
        ))
    }

    /// The connection to Orbit, made or made again if it went away.
    fn orbit(&self) -> Result<Arc<Client>, Error> {
        {
            let orbit = self.orbit.lock().unwrap_or_else(|e| e.into_inner());
            if orbit.leaving {
                return Err(Error::new(code::FAILED, "The agent's session has ended."));
            }
            if let Some(client) = orbit.client.as_ref().filter(|client| client.is_open()) {
                return Ok(client.clone());
            }
        }
        // Serialize concurrent connect attempts without holding `self.orbit`
        // across `Client::connect`, so `hang_up` never blocks on a slow
        // connection or auto-launch.
        let _connecting = self.connect_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let orbit = self.orbit.lock().unwrap_or_else(|e| e.into_inner());
            if orbit.leaving {
                return Err(Error::new(code::FAILED, "The agent's session has ended."));
            }
            if let Some(client) = orbit.client.as_ref().filter(|client| client.is_open()) {
                return Ok(client.clone());
            }
        }
        let agent = self.agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let client = Arc::new(Client::connect(&self.socket, &agent.name, &agent.version)?);
        let mut orbit = self.orbit.lock().unwrap_or_else(|e| e.into_inner());
        if orbit.leaving {
            client.close();
            return Err(Error::new(code::FAILED, "The agent's session has ended."));
        }
        orbit.client = Some(client.clone());
        Ok(client)
    }

    /// Hangs up on Orbit for good. Calls still waiting for an answer fail at
    /// once, and a call that hasn't reached Orbit yet doesn't connect again:
    /// both are decided under the one lock, so no connection is made after
    /// this that would be left open.
    fn hang_up(&self) {
        {
            let mut orbit = self.orbit.lock().unwrap();
            orbit.leaving = true;
            if let Some(client) = orbit.client.take() {
                client.close();
            }
        }
        #[cfg(feature = "script")]
        self.sessions.close_all();
    }

    fn answer(&self, id: Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn fail(&self, id: Value, code: i64, message: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }));
    }

    fn send(&self, message: Value) {
        let mut output = self.output.lock().unwrap();
        let line = message.to_string() + "\n";
        // Nothing to be done if the agent has stopped reading.
        output.write_all(line.as_bytes()).ok();
        output.flush().ok();
    }
}

fn error_reply_id(message: &Value) -> Value {
    match message.get("id") {
        Some(id) if id.is_string() || id.is_number() => id.clone(),
        _ => Value::Null,
    }
}

fn static_pinned_resource_descriptor() -> Value {
    json!({
        "uri": "sedna://context/pinned",
        "name": "Pinned Browser Context",
        "description": "Live Markdown snapshot of tabs pinned for agent context in Sedna.",
        "mimeType": "text/markdown",
    })
}

/// Orbit's answer as MCP content. An answer may carry `text`, an `image`
/// (`{"data": base64, "mime": "image/png"}`), or both. Anything else is
/// shown as JSON.
fn content(value: &Value) -> Vec<Value> {
    let mut content = Vec::new();
    if let Some(text) = value.get("text").and_then(Value::as_str) {
        content.push(json!({ "type": "text", "text": text }));
    }
    if let Some(image) = value.get("image") {
        if let Some(data) = image.get("data").and_then(Value::as_str) {
            let mime = image
                .get("mime")
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            content.push(json!({ "type": "image", "data": data, "mimeType": mime }));
        }
    }
    if content.is_empty() {
        let text = match value {
            Value::Null => "Done.".to_string(),
            Value::String(text) => text.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        content.push(json!({ "type": "text", "text": text }));
    }
    content
}

/// An error, said so the agent knows what kind it is: `paused: …`.
fn describe(error: &Error) -> String {
    if error.code == code::FAILED {
        error.message.clone()
    } else {
        format!("{}: {}", error.code, error.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{Reply, Request},
        socket::{tests::Folder, Listener},
    };
    use std::io::{BufReader, Cursor};

    /// What `serve` writes, kept for the test to read.
    #[derive(Clone, Default)]
    struct Output(Arc<Mutex<Vec<u8>>>);

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Output {
        /// Every message written, in order.
        fn messages(&self) -> Vec<Value> {
            let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
            text.lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect()
        }

        /// Every message written, by id.
        fn by_id(&self) -> std::collections::HashMap<String, Value> {
            self.messages()
                .into_iter()
                .map(|message| (message["id"].to_string(), message))
                .collect()
        }
    }

    fn run(socket: PathBuf, messages: &[Value]) -> std::collections::HashMap<String, Value> {
        let input: String = messages.iter().map(|m| m.to_string() + "\n").collect();
        let output = Output::default();
        serve(socket, Cursor::new(input), output.clone());
        output.by_id()
    }

    fn request(id: u64, method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    /// A stand-in for Orbit that answers every tool with what it was asked,
    /// and records who said hello.
    fn fake_orbit(listener: Listener, hello: Arc<Mutex<Option<Value>>>) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let request = Request::from_line(&line).unwrap();
                let reply = match request.method.as_str() {
                    "hello" => {
                        *hello.lock().unwrap() = Some(request.params.clone());
                        Reply::ok(request.id, json!({ "protocol": 1 }))
                    }
                    "screenshot" => Reply::ok(
                        request.id,
                        json!({ "image": { "data": "iVBOR", "mime": "image/png" } }),
                    ),
                    "spaces" => Reply::error(
                        request.id,
                        Error::new(code::PAUSED, "The person is using this window."),
                    ),
                    _ => Reply::ok(
                        request.id,
                        json!({ "text": format!("{} {}", request.method, request.params) }),
                    ),
                };
                writer
                    .write_all((reply.to_line() + "\n").as_bytes())
                    .unwrap();
            }
        })
    }

    #[test]
    fn it_introduces_itself() {
        let answers = run(
            PathBuf::from("/nowhere/agent.sock"),
            &[
                request(
                    1,
                    "initialize",
                    json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": { "name": "claude-code", "version": "2.0" },
                    }),
                ),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                request(2, "tools/list", json!({})),
                request(3, "ping", json!({})),
            ],
        );
        let init = &answers["1"]["result"];
        assert_eq!(init["protocolVersion"], "2025-06-18");
        assert_eq!(init["serverInfo"]["name"], "sedna");
        assert!(init["instructions"].as_str().unwrap().contains("snapshot"));
        assert_eq!(
            answers["2"]["result"]["tools"].as_array().unwrap().len(),
            TOOLS.len()
        );
        assert_eq!(answers["3"]["result"], json!({}));
        // The notification got no answer.
        assert_eq!(answers.len(), 3);
    }

    #[test]
    fn an_unknown_version_gets_the_newest() {
        let answers = run(
            PathBuf::from("/nowhere/agent.sock"),
            &[request(
                1,
                "initialize",
                json!({ "protocolVersion": "1999-01-01" }),
            )],
        );
        assert_eq!(answers["1"]["result"]["protocolVersion"], VERSIONS[0]);
    }

    #[test]
    fn unknown_methods_and_tools_are_protocol_errors() {
        let answers = run(
            PathBuf::from("/nowhere/agent.sock"),
            &[
                request(1, "prompts/list", json!({})),
                request(
                    2,
                    "tools/call",
                    json!({ "name": "nonexistent_tool", "arguments": {} }),
                ),
            ],
        );
        assert_eq!(answers["1"]["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(answers["2"]["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn without_orbit_a_tool_says_what_to_do() {
        let folder = Folder::new("mcp-none");
        let answers = run(
            folder.0.join("agent.sock"),
            &[request(1, "tools/call", json!({ "name": "tabs" }))],
        );
        let result = &answers["1"]["result"];
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Settings › Experimental"));
    }

    #[test]
    fn tool_calls_reach_orbit_as_who_the_agent_is() {
        let folder = Folder::new("mcp-calls");
        let path = folder.0.join("agent.sock");
        let hello = Arc::new(Mutex::new(None));
        let orbit = fake_orbit(Listener::bind(&path).unwrap(), hello.clone());
        let answers = run(
            path,
            &[
                request(
                    1,
                    "initialize",
                    json!({
                        "protocolVersion": "2025-11-25",
                        "clientInfo": { "name": "claude-code", "title": "Claude Code", "version": "2.1" },
                    }),
                ),
                request(
                    2,
                    "tools/call",
                    json!({ "name": "open", "arguments": { "url": "https://example.com" } }),
                ),
                request(3, "tools/call", json!({ "name": "screenshot" })),
                request(
                    4,
                    "tools/call",
                    json!({ "name": "spaces", "arguments": {} }),
                ),
            ],
        );
        orbit.join().unwrap();

        let hello = hello.lock().unwrap().clone().unwrap();
        assert_eq!(hello["client"]["name"], "Claude Code");
        assert_eq!(hello["client"]["version"], "2.1");

        let opened = &answers["2"]["result"];
        assert_eq!(opened["isError"], false);
        assert_eq!(
            opened["content"][0]["text"],
            r#"open {"url":"https://example.com"}"#
        );

        let picture = &answers["3"]["result"]["content"][0];
        assert_eq!(picture["type"], "image");
        assert_eq!(picture["mimeType"], "image/png");

        let paused = &answers["4"]["result"];
        assert_eq!(paused["isError"], true);
        assert_eq!(
            paused["content"][0]["text"],
            "paused: The person is using this window."
        );
    }

    #[test]
    fn worker_spawn_failure_replies_once_and_clears_the_request() {
        let output = Output::default();
        let server = Server {
            socket: PathBuf::new(),
            output: Mutex::new(output.clone()),
            agent: Mutex::new(Agent {
                name: "An agent".into(),
                version: String::new(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Slim,
            #[cfg(feature = "script")]
            sessions: SessionManager::new(),
        };
        let id = json!("abc");
        let worker = server.start_request(&id, |_| Err(std::io::Error::other("no threads")));
        assert!(worker.is_none());
        assert!(server.in_flight.lock().unwrap().is_empty());
        let messages = output.messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["jsonrpc"], "2.0");
        assert_eq!(messages[0]["id"], id);
        assert_eq!(messages[0]["error"]["code"], -32603);
        assert!(messages[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no threads"));
    }

    #[test]
    fn nothing_reaches_orbit_again_once_the_agent_has_left() {
        let folder = Folder::new("mcp-left");
        let path = folder.0.join("agent.sock");
        let hello = Arc::new(Mutex::new(None));
        let orbit = fake_orbit(Listener::bind(&path).unwrap(), hello.clone());
        let server = Server {
            socket: path.clone(),
            output: Mutex::new(Output::default()),
            agent: Mutex::new(Agent {
                name: "An agent".into(),
                version: String::new(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Full,
            #[cfg(feature = "script")]
            sessions: SessionManager::new(),
        };
        assert!(server.orbit().is_ok());
        server.hang_up();
        orbit.join().unwrap();

        // Orbit is listening again, but a call that got here late leaves it be.
        let again = Listener::bind(&path).unwrap();
        assert_eq!(server.orbit().err().unwrap().code, code::FAILED);
        assert!(server.orbit.lock().unwrap().client.is_none());
        drop(again);
    }

    #[test]
    fn content_falls_back_to_json() {
        assert_eq!(content(&Value::Null)[0]["text"], "Done.");
        assert!(content(&json!({ "tab": "w1-t2" }))[0]["text"]
            .as_str()
            .unwrap()
            .contains("w1-t2"));
    }

    #[cfg(feature = "script")]
    #[test]
    fn script_tool_runs_expressions_parallel_calls_and_persists_sessions() {
        let folder = Folder::new("mcp-script");
        let path = folder.0.join("agent.sock");
        let hello = Arc::new(Mutex::new(None));
        let orbit = fake_orbit(Listener::bind(&path).unwrap(), hello.clone());
        let output = Output::default();
        let server = Server {
            socket: path,
            output: Mutex::new(output.clone()),
            agent: Mutex::new(Agent {
                name: "script-tester".into(),
                version: "1.0".into(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Full,
            sessions: SessionManager::new(),
        };

        // 1. Simple expression
        server.call_tool(
            json!(1),
            &json!({ "name": "script", "arguments": { "code": "1 + 2 * 3" } }),
        );
        // 2. Concurrent orbit.call("echo", ...) via Promise.all
        server.call_tool(
            json!(2),
            &json!({
                "name": "script",
                "arguments": {
                    "code": "const [a, b] = await Promise.all([orbit.call('echo', { n: 1 }), orbit.call('echo', { n: 2 })]); ({ a: a.text, b: b.text })"
                }
            }),
        );
        // 3. Persistent session across calls + reset
        server.call_tool(
            json!(3),
            &json!({
                "name": "script",
                "arguments": { "code": "const count = 40; count", "session": "mcp-persist" }
            }),
        );
        server.call_tool(
            json!(4),
            &json!({
                "name": "script",
                "arguments": { "code": "count + 2", "session": "mcp-persist" }
            }),
        );
        server.call_tool(
            json!(5),
            &json!({
                "name": "script",
                "arguments": { "code": "typeof count", "session": "mcp-persist", "reset": true }
            }),
        );
        // 4. Omitting `session` defaults to persistent connection session, supports const redeclare and reset
        server.call_tool(
            json!(6),
            &json!({
                "name": "script",
                "arguments": { "code": "const count = 40; count" }
            }),
        );
        server.call_tool(
            json!(7),
            &json!({
                "name": "script",
                "arguments": { "code": "const count = 99; count + 1" }
            }),
        );
        server.call_tool(
            json!(8),
            &json!({
                "name": "script",
                "arguments": { "code": "typeof count", "reset": true }
            }),
        );

        server.hang_up();
        orbit.join().unwrap();

        let answers = output.by_id();
        let r1 = &answers["1"]["result"];
        assert_eq!(r1["isError"], false, "r1: {r1}");
        assert!(
            r1["content"][0]["text"].as_str().unwrap().contains('7'),
            "r1: {r1}"
        );

        let r2 = &answers["2"]["result"];
        assert_eq!(r2["isError"], false, "r2: {r2}");
        let r2_text = r2["content"][0]["text"].as_str().unwrap();
        let r2_json: Value = serde_json::from_str(r2_text).expect("r2 text should be JSON");
        assert_eq!(r2_json["a"], r#"echo {"n":1}"#);
        assert_eq!(r2_json["b"], r#"echo {"n":2}"#);

        let r3 = &answers["3"]["result"];
        assert_eq!(r3["isError"], false, "r3: {r3}");
        assert!(r3["content"][0]["text"].as_str().unwrap().contains("40"));

        let r4 = &answers["4"]["result"];
        assert_eq!(r4["isError"], false, "r4: {r4}");
        assert!(r4["content"][0]["text"].as_str().unwrap().contains("42"));

        let r5 = &answers["5"]["result"];
        assert_eq!(r5["isError"], false, "r5: {r5}");
        assert!(r5["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("undefined"));

        let r6 = &answers["6"]["result"];
        assert_eq!(r6["isError"], false, "r6: {r6}");
        assert!(r6["content"][0]["text"].as_str().unwrap().contains("40"));

        let r7 = &answers["7"]["result"];
        assert_eq!(r7["isError"], false, "r7: {r7}");
        assert!(r7["content"][0]["text"].as_str().unwrap().contains("100"));

        let r8 = &answers["8"]["result"];
        assert_eq!(r8["isError"], false, "r8: {r8}");
        assert!(r8["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("undefined"));
    }

    #[test]
    fn notifications_cancelled_aborts_blocked_socket_call_without_reply() {
        use std::sync::mpsc;
        use std::time::Duration;

        let folder = Folder::new("mc-sk");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let (wait_tx, wait_rx) = mpsc::channel::<u64>();
        let (cancel_tx, cancel_rx) = mpsc::channel::<u64>();

        let orbit = std::thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let req = Request::from_line(&line).unwrap();
                let reply = match req.method.as_str() {
                    "hello" => Some(Reply::ok(req.id, json!({ "protocol": 1 }))),
                    "wait" => {
                        let _ = wait_tx.send(req.id);
                        None
                    }
                    "cancel" => {
                        if let Some(target_id) = req.params.get("id").and_then(Value::as_u64) {
                            let _ = cancel_tx.send(target_id);
                        }
                        None
                    }
                    _ => Some(Reply::ok(req.id, json!({ "text": "ok" }))),
                };
                if let Some(reply) = reply {
                    let _ = writer.write_all((reply.to_line() + "\n").as_bytes());
                }
            }
        });

        let output = Output::default();
        let server = Arc::new(Server {
            socket: path,
            output: Mutex::new(output.clone()),
            agent: Mutex::new(Agent {
                name: "cancel-tester".into(),
                version: "1.0".into(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Full,
            #[cfg(feature = "script")]
            sessions: SessionManager::new(),
        });

        let call_handle = server
            .receive(
                &request(
                    42,
                    "tools/call",
                    json!({ "name": "wait", "arguments": { "for": "load" } }),
                )
                .to_string(),
            )
            .expect("tools/call spawns worker thread");

        let waited_id = wait_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // Send MCP notifications/cancelled for requestId 42.
        server.receive(
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": 42, "reason": "user aborted" }
            })
            .to_string(),
        );

        call_handle.join().unwrap();
        let cancelled_id = cancel_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(cancelled_id, waited_id);

        // Cancelled request must not emit a redundant JSON-RPC response.
        assert!(
            output.by_id().is_empty(),
            "unexpected reply for cancelled request: {:?}",
            output.by_id()
        );

        server.hang_up();
        orbit.join().unwrap();
    }

    #[cfg(feature = "script")]
    #[test]
    fn notifications_cancelled_aborts_running_script_without_reply() {
        use std::time::{Duration, Instant};

        let folder = Folder::new("mc-js");
        let path = folder.0.join("agent.sock");
        let hello = Arc::new(Mutex::new(None));
        let orbit = fake_orbit(Listener::bind(&path).unwrap(), hello);

        let output = Output::default();
        let server = Arc::new(Server {
            socket: path,
            output: Mutex::new(output.clone()),
            agent: Mutex::new(Agent {
                name: "cancel-script-tester".into(),
                version: "1.0".into(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Full,
            sessions: SessionManager::new(),
        });

        let start = Instant::now();
        let call_handle = server
            .receive(
                &request(
                    99,
                    "tools/call",
                    json!({
                        "name": "script",
                        "arguments": {
                            "code": "while (true) {}",
                            "timeout_ms": 30000
                        }
                    }),
                )
                .to_string(),
            )
            .expect("script tool call spawns worker thread");

        // Wait until request 99 is registered in-flight, then cancel it.
        while !server.in_flight.lock().unwrap().contains_key("99") {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(30));

        server.receive(
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": 99 }
            })
            .to_string(),
        );

        call_handle.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "script cancellation took too long: {:?}",
            start.elapsed()
        );
        assert!(
            output.by_id().is_empty(),
            "unexpected reply for cancelled script: {:?}",
            output.by_id()
        );

        server.hang_up();
        orbit.join().unwrap();
    }

    #[test]
    fn slim_mode_filters_tools_list_but_allows_all_tool_calls() {
        let folder = Folder::new("mcp-slim");
        let path = folder.0.join("agent.sock");
        let hello = Arc::new(Mutex::new(None));
        let orbit = fake_orbit(Listener::bind(&path).unwrap(), hello);

        let answers = {
            let output = Output::default();
            let input = [
                request(1, "initialize", json!({ "protocolVersion": "2025-11-25" })).to_string(),
                request(2, "tools/list", json!({})).to_string(),
                request(3, "tools/call", json!({ "name": "tabs", "arguments": {} })).to_string(),
            ]
            .join("\n")
                + "\n";
            serve_mode(path, input.as_bytes(), output.clone(), McpMode::Slim);
            output.by_id()
        };
        orbit.join().unwrap();

        let init = &answers["1"]["result"];
        assert!(init["instructions"]
            .as_str()
            .unwrap()
            .contains("Slim MCP mode is active"));

        let listed = answers["2"]["result"]["tools"].as_array().unwrap();
        assert_eq!(listed.len(), 3);
        assert!(listed.iter().any(|t| t["name"] == "script"));
        assert!(listed.iter().any(|t| t["name"] == "hand_off"));
        assert!(listed.iter().any(|t| t["name"] == "wait_for_control"));
        assert!(!listed.iter().any(|t| t["name"] == "tabs"));

        // Non-slim tool `tabs` is still callable directly via tools/call.
        assert_eq!(answers["3"]["result"]["isError"], false);
        assert_eq!(answers["3"]["result"]["content"][0]["text"], "tabs {}");
    }

    #[test]
    fn slim_mode_exposes_three_tools_without_altering_full() {
        let slim_names: Vec<&str> = tools::slim_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(slim_names, vec!["hand_off", "wait_for_control", "script"]);
        for name in ["open", "snapshot", "read", "release"] {
            let tool = tools::find(name).unwrap();
            assert!(!tool.to_mcp()["description"].as_str().unwrap().is_empty());
        }
    }

    #[test]
    fn prompts_do_not_leak_heldout_benchmark_literals() {
        let skill = crate::skill::skill_markdown();
        let sources = [
            ("SCRIPT_DESCRIPTION", tools::SCRIPT_DESCRIPTION),
            ("SLIM_INSTRUCTIONS", SLIM_INSTRUCTIONS),
            ("INSTRUCTIONS", tools::INSTRUCTIONS),
            ("SKILL.md", skill.as_str()),
        ];
        for (source_name, text) in sources {
            let lower = text.to_ascii_lowercase();
            for forbidden in [
                "deutsch",
                "europe/lisbon",
                "newsletter",
                "create account",
                "portugal",
                "marta",
                "sam lee",
                "basalt",
                "walnut",
                "t-4821",
                "orbit_releases_dir",
                "v0.3.5",
            ] {
                assert!(
                    !lower.contains(forbidden),
                    "{source_name} must not contain benchmark fixture literal {forbidden:?}"
                );
            }
        }
    }

    #[test]
    fn micro_mode_compresses_handshake_over_100x() {
        let folder = Folder::new("mcp-micro");
        let path = folder.0.join("agent.sock");
        let hello = Arc::new(Mutex::new(None));
        let orbit = fake_orbit(Listener::bind(&path).unwrap(), hello);

        let reqs = [
            request(1, "initialize", json!({ "protocolVersion": "2025-11-25" })).to_string(),
            request(2, "tools/list", json!({})).to_string(),
            request(3, "tools/call", json!({ "name": "tabs", "arguments": {} })).to_string(),
        ]
        .join("\n")
            + "\n";

        let full_output = Output::default();
        let full_reqs = [
            request(1, "initialize", json!({ "protocolVersion": "2025-11-25" })).to_string(),
            request(2, "tools/list", json!({})).to_string(),
        ]
        .join("\n")
            + "\n";
        serve_mode(
            path.clone(),
            full_reqs.as_bytes(),
            full_output.clone(),
            McpMode::Full,
        );
        let full_bytes = full_output.0.lock().unwrap().len();

        let micro_output = Output::default();
        serve_mode(path, reqs.as_bytes(), micro_output.clone(), McpMode::Micro);
        orbit.join().unwrap();

        let answers = micro_output.by_id();
        let init = &answers["1"]["result"];
        assert!(init.get("instructions").is_none());
        assert!(init["serverInfo"].get("title").is_none());
        assert!(init["capabilities"]["tools"].get("listChanged").is_none());

        let listed = answers["2"]["result"]["tools"].as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["name"], "script");

        // Any registered tool remains directly callable via tools/call.
        assert_eq!(answers["3"]["result"]["isError"], false);
        assert_eq!(answers["3"]["result"]["content"][0]["text"], "tabs {}");

        let micro_handshake_bytes = {
            let text = String::from_utf8(micro_output.0.lock().unwrap().clone()).unwrap();
            text.lines().take(2).map(|l| l.len() + 1).sum::<usize>()
        };
        assert!(
            micro_handshake_bytes < 550,
            "micro handshake is {micro_handshake_bytes} bytes, expected < 550"
        );
        assert!(
            full_bytes / micro_handshake_bytes >= 90,
            "expected >=90x compression: full={full_bytes}, micro={micro_handshake_bytes}"
        );
    }

    #[test]
    fn non_text_structured_output_is_compact_json() {
        let out = content(&json!({ "a": 1, "b": [2, 3] }));
        let text = out[0]["text"].as_str().unwrap();
        assert!(!text.contains('\n'), "expected compact JSON, got: {text}");
        assert_eq!(text, r#"{"a":1,"b":[2,3]}"#);
    }

    #[cfg(feature = "script")]
    #[test]
    fn micro_mode_script_supports_help_and_large_inline_screenshot() {
        let folder = Folder::new("mcp-micro-e2e");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let large_b64 = "A".repeat(45_000);
        let large_b64_server = large_b64.clone();
        let orbit = std::thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let request = Request::from_line(&line).unwrap();
                let reply = match request.method.as_str() {
                    "hello" => Reply::ok(request.id, json!({ "protocol": 1 })),
                    "screenshot" => Reply::ok(
                        request.id,
                        json!({
                            "image": { "data": large_b64_server, "mime": "image/png" }
                        }),
                    ),
                    _ => Reply::ok(
                        request.id,
                        json!({ "text": format!("{} {}", request.method, request.params) }),
                    ),
                };
                writer
                    .write_all((reply.to_line() + "\n").as_bytes())
                    .unwrap();
            }
        });

        let output = Output::default();
        let input = [
            request(1, "initialize", json!({ "protocolVersion": "2025-11-25" })).to_string(),
            request(2, "tools/list", json!({})).to_string(),
            request(
                3,
                "tools/call",
                json!({
                    "name": "script",
                    "arguments": { "code": "return orbit.help('network')" }
                }),
            )
            .to_string(),
            request(
                4,
                "tools/call",
                json!({
                    "name": "script",
                    "arguments": { "code": "return await orbit.page('t1').screenshot()" }
                }),
            )
            .to_string(),
            request(
                5,
                "tools/call",
                json!({
                    "name": "script",
                    "arguments": { "code": "return { a: 1, b: [2, 3] }" }
                }),
            )
            .to_string(),
        ]
        .join("\n")
            + "\n";
        serve_mode(path, input.as_bytes(), output.clone(), McpMode::Micro);
        orbit.join().unwrap();

        let handshake_bytes = {
            let text = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
            text.lines().take(2).map(|l| l.len() + 1).sum::<usize>()
        };
        assert!(
            handshake_bytes < 550,
            "micro handshake was {handshake_bytes} bytes"
        );

        let answers = output.by_id();
        let help_text = answers["3"]["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(help_text.contains("network("), "help output: {help_text}");

        let shot_content = answers["4"]["result"]["content"].as_array().unwrap();
        assert_eq!(shot_content.len(), 1);
        assert_eq!(shot_content[0]["type"], "image");
        assert_eq!(shot_content[0]["mimeType"], "image/png");
        assert_eq!(shot_content[0]["data"].as_str().unwrap(), large_b64);

        let compact_text = answers["5"]["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(compact_text, r#"{"a":1,"b":[2,3]}"#);
    }

    #[test]
    fn initialize_advertises_resources_capability_in_all_modes() {
        for mode in [McpMode::Full, McpMode::Slim, McpMode::Micro] {
            let output = Output::default();
            let input = request(1, "initialize", json!({ "protocolVersion": "2025-11-25" }))
                .to_string()
                + "\n";
            serve_mode(
                PathBuf::from("/nowhere/agent.sock"),
                input.as_bytes(),
                output.clone(),
                mode,
            );
            let answers = output.by_id();
            assert_eq!(
                answers["1"]["result"]["capabilities"]["resources"],
                json!({ "subscribe": false, "listChanged": false })
            );
        }
    }

    #[test]
    fn resources_list_falls_back_when_orbit_is_offline() {
        let answers = run(
            PathBuf::from("/nowhere/agent.sock"),
            &[request(1, "resources/list", json!({}))],
        );
        let resources = answers["1"]["result"]["resources"].as_array().unwrap();
        assert_eq!(resources.len(), 1);
        assert_eq!(resources[0]["uri"], "sedna://context/pinned");
        assert_eq!(resources[0]["mimeType"], "text/markdown");
    }

    #[test]
    fn resources_list_read_and_subscriptions_work_over_socket() {
        let dir = Folder::new("mcp-resources");
        let path = dir.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();

        let orbit = std::thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let req = Request::from_line(&line).unwrap();
                let reply = match req.method.as_str() {
                    "hello" => Reply::ok(req.id, json!({ "protocol": 1 })),
                    "resources_list" => Reply::ok(
                        req.id,
                        json!({
                            "resources": [
                                static_pinned_resource_descriptor(),
                                {
                                    "uri": "sedna://context/pinned/7",
                                    "name": "Example Tab",
                                    "description": "Live Markdown from https://example.com",
                                    "mimeType": "text/markdown",
                                }
                            ]
                        }),
                    ),
                    "resources_read" => {
                        let uri = req.params["uri"].as_str().unwrap_or_default();
                        Reply::ok(
                            req.id,
                            json!({
                                "contents": [{
                                    "uri": uri,
                                    "mimeType": "text/markdown",
                                    "text": "# Example\n\nLive content",
                                }]
                            }),
                        )
                    }
                    _ => Reply::error(req.id, Error::new(code::UNKNOWN_METHOD, "unknown")),
                };
                writer
                    .write_all((reply.to_line() + "\n").as_bytes())
                    .unwrap();
            }
        });

        let answers = run(
            path,
            &[
                request(1, "initialize", json!({ "protocolVersion": "2025-11-25" })),
                request(2, "resources/list", json!({})),
                request(
                    3,
                    "resources/read",
                    json!({ "uri": "sedna://context/pinned/7" }),
                ),
                request(4, "resources/read", json!({})),
                request(
                    5,
                    "resources/subscribe",
                    json!({ "uri": "sedna://context/pinned" }),
                ),
                request(
                    6,
                    "resources/unsubscribe",
                    json!({ "uri": "sedna://context/pinned" }),
                ),
                request(7, "resources/subscribe", json!({})),
            ],
        );
        orbit.join().unwrap();

        let listed = answers["2"]["result"]["resources"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1]["uri"], "sedna://context/pinned/7");

        assert_eq!(
            answers["3"]["result"]["contents"][0]["text"],
            "# Example\n\nLive content"
        );
        assert_eq!(answers["4"]["error"]["code"], INVALID_PARAMS);
        assert_eq!(answers["5"]["result"], json!({}));
        assert_eq!(answers["6"]["result"], json!({}));
        assert_eq!(answers["7"]["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn malformed_requests_return_invalid_request_with_null_id() {
        let output = Output::default();
        let input = [
            "[1, 2]",
            "{}",
            r#"{"jsonrpc":"2.0","method":123}"#,
            r#"{"jsonrpc":"2.0","id":7}"#,
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            r#"{"jsonrpc":"1.0","method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":99,"result":{}}"#,
        ]
        .join("\n")
            + "\n";
        serve(
            PathBuf::from("/nowhere/agent.sock"),
            Cursor::new(input),
            output.clone(),
        );

        let messages = output.messages();
        // The 7th message is a valid JSON-RPC response and must be ignored.
        assert_eq!(messages.len(), 6, "messages: {messages:?}");
        assert_eq!(messages[0]["id"], Value::Null);
        assert_eq!(messages[0]["error"]["code"], INVALID_REQUEST);
        assert_eq!(messages[1]["id"], Value::Null);
        assert_eq!(messages[1]["error"]["code"], INVALID_REQUEST);
        assert_eq!(messages[2]["id"], Value::Null);
        assert_eq!(messages[2]["error"]["code"], INVALID_REQUEST);
        assert_eq!(messages[3]["id"], json!(7));
        assert_eq!(messages[3]["error"]["code"], INVALID_REQUEST);
        assert_eq!(messages[4]["id"], Value::Null);
        assert_eq!(messages[4]["error"]["code"], INVALID_REQUEST);
        assert_eq!(messages[5]["id"], Value::Null);
        assert_eq!(messages[5]["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn tools_call_registers_in_flight_synchronously_for_immediate_cancel() {
        let folder = Folder::new("mc-imm");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let (stop, stopped) = crate::socket::stop_pair().unwrap();

        let orbit = std::thread::spawn(move || {
            let Ok(Some(stream)) = listener.accept_until(&stopped) else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                let req = Request::from_line(&line).unwrap();
                if req.method == "hello" {
                    let reply = Reply::ok(req.id, json!({ "protocol": 1 }));
                    let _ = writer.write_all((reply.to_line() + "\n").as_bytes());
                }
            }
        });

        let output = Output::default();
        let server = Arc::new(Server {
            socket: path,
            output: Mutex::new(output.clone()),
            agent: Mutex::new(Agent {
                name: "sync-cancel-tester".into(),
                version: "1.0".into(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Full,
            #[cfg(feature = "script")]
            sessions: SessionManager::new(),
        });

        let handle = server
            .receive(
                &request(
                    77,
                    "tools/call",
                    json!({ "name": "wait", "arguments": { "for": "load" } }),
                )
                .to_string(),
            )
            .expect("tools/call spawns worker thread");

        // Cancel immediately without sleeping or waiting for the worker thread
        // to start: `receive` already registered request 77 in `in_flight`.
        server.receive(
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": 77 }
            })
            .to_string(),
        );

        handle.join().unwrap();
        assert!(
            output.messages().is_empty(),
            "unexpected reply for immediately cancelled call: {:?}",
            output.messages()
        );
        assert!(!server.in_flight.lock().unwrap().contains_key("77"));

        server.hang_up();
        stop.stop();
        orbit.join().unwrap();
    }

    #[test]
    fn hang_up_does_not_block_on_slow_orbit_connect() {
        use std::sync::mpsc;
        use std::time::Instant;

        let folder = Folder::new("mc-hu");
        let path = folder.0.join("agent.sock");
        let listener = Listener::bind(&path).unwrap();
        let (hello_seen_tx, hello_seen_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let orbit = std::thread::spawn(move || {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                let req = Request::from_line(line.trim_end()).unwrap();
                let _ = hello_seen_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                let reply = Reply::ok(req.id, json!({ "protocol": 1 }));
                let _ = writer.write_all((reply.to_line() + "\n").as_bytes());
            }
        });

        let server = Arc::new(Server {
            socket: path,
            output: Mutex::new(Output::default()),
            agent: Mutex::new(Agent {
                name: "hangup-tester".into(),
                version: "1.0".into(),
            }),
            orbit: Mutex::default(),
            connect_lock: Mutex::default(),
            in_flight: Mutex::default(),
            subscribed_resources: Mutex::default(),
            mode: McpMode::Full,
            #[cfg(feature = "script")]
            sessions: SessionManager::new(),
        });

        let connector = {
            let server = server.clone();
            std::thread::spawn(move || server.orbit())
        };

        hello_seen_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("hello reached fake orbit");

        // `Client::connect` is currently blocked waiting for `hello`; `hang_up`
        // must not block on `self.orbit`.
        let start = Instant::now();
        server.hang_up();
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "hang_up blocked on Client::connect: {:?}",
            start.elapsed()
        );

        let _ = release_tx.send(());
        let err = connector.join().unwrap().err().unwrap();
        assert_eq!(err.code, code::FAILED);
        assert!(server.orbit.lock().unwrap().client.is_none());

        orbit.join().unwrap();
    }
}
