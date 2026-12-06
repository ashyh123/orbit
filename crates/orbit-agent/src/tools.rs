//! The tools Orbit offers an agent, as MCP lists them.
//!
//! Each tool is also a method on the socket, by the same name and with the
//! same arguments, so `orbit mcp` passes calls through unchanged. The names
//! and the snapshot loop follow agent-browser's: take a snapshot, act on a
//! ref, take a new snapshot once the page has changed.

use std::time::Duration;

#[cfg(feature = "cli")]
use serde_json::json;
use serde_json::Value;

/// What a tool does to the browser, as a workspace opened with
/// `read_only: true` judges it. The one place each tool is classified, so
/// the guard and the tool list cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Only looks at pages, tabs, downloads or Orbit's state (it may write
    /// what it saw to a local file, as `screenshot` or `pdf` do).
    Reads,
    /// Goes to an address. Allowed in a read-only workspace; held to the
    /// workspace's `allowed_domains`.
    Navigates,
    /// Manages the agent's own workspace or session, or runs other tools,
    /// each of which is judged on its own as it reaches Orbit (`batch`,
    /// `script`).
    Manages,
    /// Changes a page, the browser, or what a site sees.
    Acts,
    /// Reads when `param` (or `default` when it is left out) is one of
    /// `reads`; acts otherwise.
    ReadsWhen {
        param: &'static str,
        default: Option<&'static str>,
        reads: &'static [&'static str],
    },
}

impl Effect {
    /// Whether a call with `args` acts, so a read-only workspace refuses it.
    pub fn acts(&self, args: &Value) -> bool {
        match self {
            Self::Reads | Self::Navigates | Self::Manages => false,
            Self::Acts => true,
            Self::ReadsWhen {
                param,
                default,
                reads,
            } => {
                let given = args.get(param).and_then(Value::as_str).or(*default);
                !given.is_some_and(|value| reads.contains(&value))
            }
        }
    }
}

/// Lightweight metadata for one tool, always compiled even without the `cli`
/// feature so `orbit-browser` does not link dead MCP schema strings.
pub struct ToolMeta {
    pub name: &'static str,
    pub effect: Effect,
    pub asks_the_person: bool,
}

impl ToolMeta {
    /// Whether a call of this tool with `args` acts, so a read-only
    /// workspace refuses it.
    pub fn acts(&self, args: &Value) -> bool {
        self.effect.acts(args)
    }

    /// How long to wait for Orbit to answer a call of this tool.
    pub fn timeout(&self) -> Option<Duration> {
        if self.asks_the_person {
            // The person may be away; their answer is worth waiting for.
            None
        } else {
            Some(Duration::from_secs(120))
        }
    }
}

/// Metadata for every tool, in the exact same order as `TOOLS`.
pub static TOOL_METAS: &[ToolMeta] = &[
    ToolMeta {
        name: "open",
        effect: Effect::Navigates,
        asks_the_person: false,
    },
    ToolMeta {
        name: "tabs",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "navigate",
        effect: Effect::Navigates,
        asks_the_person: false,
    },
    ToolMeta {
        name: "close_tab",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "snapshot",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "read",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "click",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "type",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "press",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "scroll",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "select",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "hover",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "wait",
        effect: Effect::ReadsWhen {
            param: "for",
            default: None,
            reads: &["load", "text", "url", "selector", "networkidle", "watch"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "screenshot",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "batch",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "eval",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "fetch",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "console",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "network",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list", "body", "har", "apis"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "dialog",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "spaces",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "switch_space",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "take_over",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "paste",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "upload",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "downloads",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "wait_for_download",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "mouse",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "drag_and_drop",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "hand_off",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "wait_for_control",
        effect: Effect::Reads,
        asks_the_person: true,
    },
    ToolMeta {
        name: "script",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "cdp",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "cookies",
        effect: Effect::ReadsWhen {
            param: "action",
            default: None,
            reads: &["get", "export_state"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "pdf",
        effect: Effect::Reads,
        asks_the_person: false,
    },
    ToolMeta {
        name: "set_audio_muted",
        effect: Effect::Acts,
        asks_the_person: false,
    },
    ToolMeta {
        name: "task",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "release",
        effect: Effect::Manages,
        asks_the_person: false,
    },
    ToolMeta {
        name: "space",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("info"),
            reads: &["info", "list_tabs"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "split",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("status"),
            reads: &["status"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "pins",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "history",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("recent"),
            reads: &["recent", "search"],
        },
        asks_the_person: false,
    },
    ToolMeta {
        name: "extensions",
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list", "info"],
        },
        asks_the_person: false,
    },
];

/// Metadata for the tool called `name`.
pub fn find_meta(name: &str) -> Option<&'static ToolMeta> {
    TOOL_METAS.iter().find(|meta| meta.name == name)
}

/// One tool.
#[cfg(feature = "cli")]
pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Its arguments, as a JSON Schema object.
    pub input: fn() -> Value,
    /// It only looks; it changes nothing in the browser.
    pub read_only: bool,
    /// What a call of it does, as an agent's `read_only` workspace judges
    /// it: see [`Effect`].
    pub effect: Effect,
    /// It may wait for the person to answer a question, which takes as long
    /// as it takes.
    pub asks_the_person: bool,
}

#[cfg(feature = "cli")]
impl Tool {
    /// The tool as MCP's `tools/list` gives it.
    pub fn to_mcp(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": (self.input)(),
            "annotations": {
                "title": self.title,
                "readOnlyHint": self.read_only,
                "destructiveHint": false,
                "openWorldHint": true,
            },
        })
    }

    /// How long to wait for Orbit to answer a call of this tool.
    pub fn timeout(&self) -> Option<Duration> {
        if self.asks_the_person {
            // The person may be away; their answer is worth waiting for.
            None
        } else {
            Some(Duration::from_secs(120))
        }
    }
}

/// The `script` tool's description: how to use it, then the whole script API
/// as TypeScript declarations (`script/sdk.d.ts`, checked against `sdk.js`).
#[cfg(feature = "cli")]
pub const SCRIPT_DESCRIPTION: &str = concat!(
    "Runs JavaScript in Orbit's embedded QuickJS-NG runtime, so one call can do a whole multi-step browser task ",
    "(await, if/else, loops, try/catch, Promise.all) instead of one tool call per step. ",
    "The code is the body of an async function: `return` a value, or end with a bare expression, and it comes back as JSON; ",
    "console.log lines come back as logs. Keep the result small: JSON over 32 KB is cut off, so filter inside the script. ",
    "If the script throws or times out, the error names the failing line and the orbit calls that finished first. ",
    "With `session`, top-level const/let/var/function and Page handles persist across calls; `reset` starts it over. ",
    "This is not a page: there is no DOM, window or global fetch here; use page.eval and page.fetch.\n",
    "Typical: const p = await orbit.open(url); const s = await p.snapshot(); await p.click(findRef(s, \"Sign in\")); return await p.read();\n",
    "API:\n",
    include_str!("script/sdk.d.ts"),
);

#[cfg(feature = "cli")]
impl Tool {
    /// Whether a call of this tool with `args` acts, so a read-only
    /// workspace refuses it.
    pub fn acts(&self, args: &Value) -> bool {
        self.effect.acts(args)
    }
}

/// The tool called `name`.
#[cfg(feature = "cli")]
pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

/// Core tools exposed in `orbit mcp --slim` (Script-First mode): cuts
/// `tools/list` schema overhead by >74% while keeping `script` + `open` +
/// `snapshot` + `read` + human hand-off / release directly addressable.
#[cfg(feature = "cli")]
pub const SLIM_TOOL_NAMES: &[&str] = &[
    "script",
    "open",
    "snapshot",
    "read",
    "hand_off",
    "wait_for_control",
    "release",
];

/// Returns the subset of [`TOOLS`] exposed in `orbit mcp --slim`, preserving
/// declaration order.
#[cfg(feature = "cli")]
pub fn slim_tools() -> Vec<&'static Tool> {
    TOOLS
        .iter()
        .filter(|tool| SLIM_TOOL_NAMES.contains(&tool.name))
        .collect()
}

/// Surface exposed by `orbit mcp`.
#[cfg(feature = "cli")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpMode {
    /// All 43 tools with full schemas and server instructions.
    Full,
    /// 7-tool Script-First surface (`orbit mcp --slim`).
    Slim,
    /// 1-tool Code Mode (`orbit mcp --micro`): >100x schema compression.
    Micro,
}

/// Minimal `script` tool schema for `orbit mcp --micro`.
#[cfg(feature = "cli")]
pub fn micro_tool() -> Value {
    json!({
        "name": "script",
        "description": "Run async JS in Orbit Browser; call orbit.help(topic?) for API.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "session": { "type": "string" },
                "reset": { "type": "boolean" },
                "timeout_ms": { "type": "integer" }
            },
            "required": ["code"]
        }
    })
}

#[cfg(feature = "cli")]
fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

#[cfg(feature = "cli")]
fn tab() -> Value {
    json!({
        "type": "string",
        "description": "A tab id from `tabs` or `open`, such as \"t14\". Leave it out for the tab showing in your window.",
    })
}

#[cfg(feature = "cli")]
fn element() -> Value {
    json!({
        "type": "string",
        "description": "A ref from the latest `snapshot` of the tab, such as \"e12\".",
    })
}

#[cfg(feature = "cli")]
fn locator() -> Value {
    json!({
        "type": "string",
        "description": "Semantic locator expression (alternative to `ref`): supports `text=...`, `role:button[name='...']`, `css:...`, or `href:...`.",
    })
}

#[cfg(feature = "cli")]
fn nth() -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "description": "Zero-based match index when using `locator`.",
    })
}

#[cfg(feature = "cli")]
fn strict() -> Value {
    json!({
        "type": "boolean",
        "default": true,
        "description": "Fail if `locator` matches more than one element (when `nth` is omitted). Defaults to true; pass false to act on the first match.",
    })
}

#[cfg(feature = "cli")]
fn then_snapshot() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Return a fresh snapshot after the action.",
    })
}

/// What `orbit mcp` tells the agent when it connects, before any tool is
/// called.
#[cfg(feature = "cli")]
pub const INSTRUCTIONS: &str = "\
Orbit is the person's web browser. These tools let you use it.

- Orbit uses one unified Space model shared by you and the user. Calling `open` creates a normal Space in the existing Orbit window (using the user's Main profile by default, or profile \"ephemeral\" / \"isolated\" for a clean logged-out profile); pass a concise name for the task if helpful. The person can switch to the Space to watch your cursor and status, or close it (which answers `stopped` from then on).
- If the person presses Take over (or Esc) in your Space, calls that use it answer `paused` until they press Hand back. Tell them what you were doing and wait; take a new snapshot when you go on.
- The loop: `snapshot` gives the page as a list of elements with refs such as e12. Act on a ref with `click`, `type`, `paste`, `select`, `hover` or `scroll`, then take a new `snapshot` to see what changed. Refs from before a page changed answer `stale_ref`.
- `read` gives a page's text, for reading rather than acting. `screenshot` shows how it looks.
- For multi-step workflows with conditionals, loops, or parallel tabs, use `script`. For simpler flows or inspection, you can also use `batch`, `eval`, `fetch`, `console`, `network`, and `dialog`.
- All user Spaces (including private windows) are open to agents by default without No access or Ask gates. `spaces` lists all Spaces; `switch_space` and `take_over` can be called freely (auto-detaching any prior workspace without closing user tabs) so you can work signed in as the person is there.
- `close_tab` can close any tab in the active Space. `open` and `navigate` accept any URL scheme, write paths allow any writable path, `press` forwards all key combos, and `cdp` allows any well-formed Domain.method.
- Call `release` when done: by default (keep omitted or []) it cleans up your tabs and auto-destroys the Space if no user tabs remain; pass keep: [\"t4\"] or keep: \"all\" to retain result pages and smoothly hand the Space to the user as a permanent Space.
- Orbit leaves password and card fields out of snapshots. Don't ask the person for passwords; call `hand_off` and `wait_for_control` when they need to sign in, complete 2FA, or solve a CAPTCHA.";

/// Every tool, in the order MCP lists them.
#[cfg(feature = "cli")]
pub static TOOLS: &[Tool] = &[
    Tool {
        name: "open",
        title: "Open a page",
        description: "Opens an address (any URL scheme) in your space, in a new tab unless new_tab is false. By default the first call creates a Space in Orbit (using the user's Main profile, or profile \"ephemeral\" or \"isolated\" for a clean logged-out profile); pass `space` to attach directly to an existing user Space (or \"Agents\") without creating a new temporary space. Answers with the tab's id.",
        input: || {
            object(
                json!({
                    "url": { "type": "string", "description": "The address, such as https://example.com (any URL scheme accepted)." },
                    "new_tab": { "type": "boolean", "default": true, "description": "Open in a new tab, or in the tab showing." },
                    "name": { "type": "string", "description": "Optional human-readable name for the space when starting a new task (defaults to the first page's host)." },
                    "profile": { "type": "string", "description": "Optional profile for a new space: omit for the user's Main profile, or pass \"ephemeral\" or \"isolated\" for a clean logged-out profile." },
                    "space": { "type": "string", "description": "Optional existing space name or id (from `spaces`) to open this page in directly without creating a new temporary space." },
                    "task_id": { "type": "string", "description": "Optional persistent task id to attach to or resume." },
                    "profile_mode": {
                        "type": "string",
                        "enum": ["ephemeral", "persistent", "clone_space"],
                        "description": "Profile isolation mode for the space."
                    },
                    "source_space_id": { "type": "string", "description": "Source space id to clone when `profile_mode` is \"clone_space\"." },
                    "allowed_domains": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "Optional opt-in guardrail: hosts your tabs may go to, such as [\"example.com\"] (subdomains included). Once set, it holds for the rest of this connection (and for its task_id), and navigation elsewhere is refused. Omit for no limit."
                    },
                    "read_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "Optional opt-in guardrail: refuse every tool that acts on a page or the browser (click, type, eval, cookies set, ...) for the rest of this connection, leaving reading and navigating."
                    },
                }),
                &["url"],
            )
        },
        read_only: false,
        effect: Effect::Navigates,
        asks_the_person: false,
    },
    Tool {
        name: "tabs",
        title: "List tabs",
        description: "The tabs in your window. Each has an id, a title, an address, whether it is loading, and which one shows.",
        input: || object(json!({}), &[]),
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "navigate",
        title: "Go somewhere in a tab",
        description: "Goes to an address (any URL scheme) in a tab, or back, forward, or reloads. Answers with the address it got to.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "url": { "type": "string", "description": "Where to go. Give this or action." },
                    "action": { "type": "string", "enum": ["back", "forward", "reload"] },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Navigates,
        asks_the_person: false,
    },
    Tool {
        name: "close_tab",
        title: "Close a tab",
        description: "Closes any tab in the active Space.",
        input: || object(json!({ "tab": tab() }), &["tab"]),
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "snapshot",
        title: "Snapshot a page",
        description: "The page as a list of its elements, each with a ref to act on, such as `- button \"Sign in\" [ref=e34]`. Interactive elements only, unless interactive is false.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "interactive": { "type": "boolean", "default": true, "description": "Only what can be clicked, typed in or chosen. False adds headings and text." },
                    "selector": { "type": "string", "description": "Only the part of the page matching this CSS selector." },
                    "scope": { "type": "string", "enum": ["viewport", "full", "subtree"], "default": "viewport", "description": "How much of the page to include: what is in view, the whole page, or under root." },
                    "root": { "type": "string", "description": "A ref from a prior `snapshot` to scope to when scope is \"subtree\"." },
                    "diff": { "type": "boolean", "default": false, "description": "Return only added/removed lines compared to the previous snapshot of this tab." },
                    "compact": { "type": "boolean", "default": false, "description": "Compact output: truncates long names (120 chars) and enables list folding unless `fold_lists` is explicitly false." },
                    "fold_lists": { "type": "boolean", "description": "Fold consecutive repeating homogeneous list/card items (keeping first 3 and last 1). Defaults to true when `compact` is true, false otherwise." },
                    "max_bytes": { "type": "integer", "minimum": 1024, "maximum": 65536, "description": "Maximum byte budget for the snapshot body (1024-65536, default 65536)." },
                }),
                &[],
            )
        },
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "read",
        title: "Read a page",
        description: "The page's visible text, for reading.",
        input: || object(json!({ "tab": tab() }), &[]),
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "click",
        title: "Click",
        description: "Clicks an element identified by either `ref` or `locator` (one of `ref` or `locator` is required). If something covers it, such as a cookie banner, nothing is clicked and the answer names the cover; deal with that first.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "locator": locator(),
                    "nth": nth(),
                    "strict": strict(),
                    "double": { "type": "boolean", "default": false },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "force": { "type": "boolean", "default": false, "description": "Click even if another element covers it." },
                    "mode": { "type": "string", "enum": ["auto", "trusted", "fast"], "default": "auto", "description": "Input dispatch mode: auto (fast form tx + trusted clicks), trusted (native browser input), or fast (renderer-direct)." },
                    "then_snapshot": then_snapshot(),
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "type",
        title: "Type text",
        description: "Types text into a field identified by `ref` or `locator`, or into whatever has focus if neither is given.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "locator": locator(),
                    "nth": nth(),
                    "strict": strict(),
                    "text": { "type": "string" },
                    "clear": { "type": "boolean", "default": false, "description": "Empty the field first." },
                    "submit": { "type": "boolean", "default": false, "description": "Press Enter afterwards." },
                    "mode": { "type": "string", "enum": ["auto", "trusted", "fast"], "default": "auto", "description": "Input dispatch mode: auto (fast form tx + trusted clicks), trusted (native browser input), or fast (renderer-direct)." },
                    "then_snapshot": then_snapshot(),
                }),
                &["text"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "press",
        title: "Press a key",
        description: "Presses, holds (action \"down\"), or releases (action \"up\") a key or shortcut combo in the page, such as Enter, Escape, Tab, ArrowDown, a letter, or a combo string like Shift+ArrowDown, Control+a, Meta+z, or ControlOrMeta+a (ControlOrMeta is Command on macOS), forwarding all key combos with modifiers if given. Editing shortcuts such as Meta+a, Meta+z, Meta+c and Alt+ArrowLeft act on the focused field.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "key": { "type": "string" },
                    "modifiers": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["shift", "control", "alt", "meta"] },
                    },
                    "action": { "type": "string", "enum": ["press", "down", "up"], "default": "press" },
                    "then_snapshot": then_snapshot(),
                }),
                &["key"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "scroll",
        title: "Scroll",
        description: "Scrolls an element into view (ref alone), scrolls inside a scrollable container (when both ref and direction are given), or scrolls the page by a number of pixels in a direction.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "amount": { "type": "integer", "minimum": 1, "default": 600, "description": "Pixels." },
                    "then_snapshot": then_snapshot(),
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "select",
        title: "Choose in a list",
        description: "Chooses options in a select element identified by either `ref` or `locator` (one of `ref` or `locator` is required), by their values or labels.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "locator": locator(),
                    "nth": nth(),
                    "strict": strict(),
                    "values": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                    "then_snapshot": then_snapshot(),
                }),
                &["values"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "hover",
        title: "Hover",
        description: "Moves the pointer over an element identified by either `ref` or `locator` (one of `ref` or `locator` is required), for menus that open on hover.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "locator": locator(),
                    "nth": nth(),
                    "strict": strict(),
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "wait",
        title: "Wait",
        description: "Waits until a tab has loaded, some text shows on the page, the address contains something, a CSS selector matches a target state, network requests settle, or a JS predicate function returns truthy. Answers whether it happened in time.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "for": { "type": "string", "enum": ["load", "text", "url", "selector", "networkidle", "function", "watch"] },
                    "value": { "type": "string", "description": "The text, part of the address, CSS selector, or JS predicate function to wait for." },
                    "state": { "type": "string", "enum": ["attached", "visible", "hidden", "detached"], "description": "Optional element state to wait for when `for` is \"selector\"." },
                    "arg": { "description": "Optional JSON argument passed to the predicate when `for` is \"function\"." },
                    "conditions": {
                        "type": "array",
                        "description": "Conditions to race when `for` is \"watch\" ({ for, value?, state?, arg? }).",
                        "items": { "type": "object" }
                    },
                    "timeout_ms": { "type": "integer", "minimum": 0, "maximum": 60000, "default": 10000 },
                }),
                &["for"],
            )
        },
        read_only: true,
        effect: Effect::ReadsWhen {
            param: "for",
            default: None,
            reads: &["load", "text", "url", "selector", "networkidle", "watch"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "screenshot",
        title: "Screenshot",
        description: "A picture of a tab as it looks now, of one element, or of the whole page.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "full_page": { "type": "boolean", "default": false },
                    "format": { "type": "string", "enum": ["jpeg", "png"], "default": "jpeg", "description": "Image format." },
                    "quality": { "type": "integer", "minimum": 1, "maximum": 100, "default": 80, "description": "JPEG quality (1-100)." },
                    "scale": { "type": "string", "enum": ["css", "device"], "default": "css", "description": "Resolution scale: CSS pixels or device pixels." },
                    "path": { "type": "string", "description": "Optional file path to save the image." },
                }),
                &[],
            )
        },
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "batch",
        title: "Run steps in batch",
        description: "Runs a sequence of tool calls in one round trip.",
        input: || {
            object(
                json!({
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tool": { "type": "string" },
                                "args": { "type": "object" },
                            },
                            "required": ["tool"],
                            "additionalProperties": false,
                        },
                        "minItems": 1,
                    },
                    "stop_on_error": { "type": "boolean", "default": true },
                    "mode": { "type": "string", "enum": ["auto", "trusted", "fast"], "default": "auto", "description": "Input dispatch mode: auto (fast form tx + trusted clicks), trusted (native browser input), or fast (renderer-direct)." },
                    "then_snapshot": then_snapshot(),
                }),
                &["steps"],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "eval",
        title: "Evaluate JavaScript",
        description: "Evaluates a JavaScript expression in the page and returns its JSON result.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "expression": { "type": "string", "description": "The JavaScript expression to evaluate." },
                    "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 60000, "default": 10000 },
                }),
                &["expression"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "fetch",
        title: "Fetch a URL",
        description: "Fetches a URL from the page's context using its cookies and session, optionally saving the response body to a file.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "url": { "type": "string", "description": "The URL to fetch." },
                    "method": { "type": "string", "default": "GET" },
                    "headers": { "type": "object" },
                    "body": { "type": "string" },
                    "save_as": { "type": "string", "description": "Optional file path to save the response body." },
                    "requests": {
                        "type": "array",
                        "description": "Batch of requests [{ url, method?, headers?, body? }] to run concurrently.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "url": { "type": "string" },
                                "method": { "type": "string" },
                                "headers": { "type": "object" },
                                "body": { "type": "string" }
                            },
                            "required": ["url"],
                            "additionalProperties": false
                        }
                    },
                    "concurrency": { "type": "integer", "minimum": 1, "maximum": 16, "default": 6, "description": "Max concurrent requests when `requests` is provided." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "console",
        title: "Read console messages",
        description: "Returns recent console messages from the page.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "clear": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 },
                }),
                &[],
            )
        },
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "network",
        title: "Inspect or intercept network requests",
        description: "Inspects recent network requests (default \"list\"), fetches a response body (\"body\"), exports HAR (\"har\"), discovers API endpoints (\"apis\"), blocks URLs (\"block\"), mocks responses (\"mock\"), or clears rules (\"clear_rules\").",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "action": {
                        "type": "string",
                        "enum": ["list", "body", "har", "apis", "block", "mock", "clear_rules"],
                        "default": "list",
                        "description": "Network operation to perform (defaults to \"list\")."
                    },
                    "clear": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 },
                    "filter": { "type": "string", "description": "Optional URL substring filter when action is \"apis\"." },
                    "request_id": { "type": "string", "description": "Request id when action is \"body\"." },
                    "save_as": { "type": "string", "description": "Optional file path to save HAR output when action is \"har\"." },
                    "urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "URL patterns to block when action is \"block\"."
                    },
                    "rules": {
                        "type": "array",
                        "description": "Mock response rules when action is \"mock\".",
                        "items": {
                            "type": "object",
                            "properties": {
                                "url_pattern": { "type": "string" },
                                "status": { "type": "integer" },
                                "headers": { "type": "object" },
                                "body": { "type": "string" }
                            },
                            "required": ["url_pattern", "status"],
                            "additionalProperties": false
                        }
                    },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list", "body", "har", "apis"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "dialog",
        title: "Handle a dialog",
        description: "Accepts or dismisses a JavaScript alert, confirm, or prompt dialog.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "accept": { "type": "boolean", "default": true },
                    "prompt_text": { "type": "string" },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "spaces",
        title: "List spaces",
        description: "Lists all of the person's spaces (including private windows), all open to agents by default, and which one your window is in.",
        input: || object(json!({}), &[]),
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "switch_space",
        title: "Switch space",
        description: "Attaches directly to an existing user Space (including private windows) without creating a duplicate temporary space, or switches to the isolated \"Agents\" space, auto-detaching any prior workspace without closing user tabs, where you are signed in as they are.",
        input: || {
            object(
                json!({
                    "space": { "type": "string", "description": "The space's name or id, from `spaces`." },
                    "reason": { "type": "string", "description": "Why, in a sentence the person will read." },
                }),
                &["space", "reason"],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "take_over",
        title: "Take over a browser window",
        description: "Attaches to any of the person's existing Orbit windows or Spaces (including private windows) so you can inspect and act on its open tabs, signed in as they are. Auto-detaches any prior workspace without closing user tabs; call release to detach without closing their window.",
        input: || {
            object(
                json!({
                    "reason": { "type": "string", "description": "Why you want to take over the window, in a sentence the person will read." },
                    "space": { "type": "string", "description": "Optional space name or id to prefer when multiple windows are open." },
                    "window_id": { "type": "string", "description": "Optional window id (for example \"w1\") from `spaces` to target a specific window." },
                    "space_id": { "type": "string", "description": "Optional space id from `spaces` to target a specific space." },
                    "tab_id": { "type": "string", "description": "Optional tab id (for example \"t3\") to focus when taking over the space." },
                }),
                &["reason"],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "paste",
        title: "Paste text",
        description: "Pastes plain text (and optional HTML) into the focused element using the clipboard.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "text": { "type": "string", "description": "Plain text to paste." },
                    "html": { "type": "string", "description": "Optional HTML representation to place on the clipboard alongside plain text." },
                }),
                &["text"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "upload",
        title: "Upload files",
        description: "Attaches local files to a file input (<input type=\"file\">) by ref, or supplies files to the last intercepted file chooser when ref is omitted. Pass [] to clear.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "ref": element(),
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Absolute paths to local files to attach, or [] to clear." },
                    "then_snapshot": then_snapshot(),
                }),
                &["files"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "downloads",
        title: "Manage downloads",
        description: "Lists recent downloads tracked by Orbit or controls a download (pause, resume, cancel, reveal, forget).",
        input: || {
            object(
                json!({
                    "action": { "type": "string", "enum": ["list", "pause", "resume", "cancel", "reveal", "forget"], "default": "list" },
                    "id": { "type": ["integer", "string"], "description": "Download key (integer or string) for pause, resume, cancel, reveal, or forget." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 },
                    "active_only": { "type": "boolean", "default": false },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "wait_for_download",
        title: "Wait for a download",
        description: "Waits for the next download triggered from a tab to finish, optionally saving it to a specified file path or directory.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "save_as": { "type": "string", "description": "Optional file path or directory to save the next download triggered from this tab." },
                    "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 110000, "default": 30000 },
                    "since_key": { "type": "integer", "minimum": 0, "description": "Only match downloads with key greater than this value." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "mouse",
        title: "Mouse input",
        description: "Dispatches low-level mouse input (click, move, down, up, or wheel) at viewport CSS coordinates (x, y).",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "action": { "type": "string", "enum": ["click", "move", "down", "up", "wheel"] },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "double": { "type": "boolean", "default": false },
                    "delta_x": { "type": "number", "default": 0 },
                    "delta_y": { "type": "number", "default": 0 },
                    "modifiers": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["shift", "control", "alt", "meta"] },
                    },
                    "then_snapshot": then_snapshot(),
                }),
                &["action", "x", "y"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "drag_and_drop",
        title: "Drag and drop",
        description: "Drags from a source element ref or coordinates (source_x, source_y) to a target element ref or coordinates (target_x, target_y) in interpolated steps.",
        input: || {
            object(
                json!({
                    "tab": tab(),
                    "source_ref": element(),
                    "target_ref": element(),
                    "source_x": { "type": "number" },
                    "source_y": { "type": "number" },
                    "target_x": { "type": "number" },
                    "target_y": { "type": "number" },
                    "steps": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 },
                    "then_snapshot": then_snapshot(),
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "hand_off",
        title: "Hand off to the person",
        description: "Asks the person to take over your window (for example for login, 2FA, or CAPTCHA).",
        input: || {
            object(
                json!({
                    "reason": { "type": "string", "description": "Why the person should take over (for example login, 2FA, or CAPTCHA)." },
                    "non_blocking": { "type": "boolean", "default": false, "description": "If true, return immediately after requesting hand-off without waiting for control." },
                }),
                &["reason"],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "wait_for_control",
        title: "Wait for control",
        description: "Waits until the person hands control of the window back to you.",
        input: || {
            object(
                json!({
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000, "default": 300000 },
                }),
                &[],
            )
        },
        read_only: true,
        effect: Effect::Reads,
        asks_the_person: true,
    },
    Tool {
        name: "script",
        title: "Run JavaScript workflow",
        description: SCRIPT_DESCRIPTION,
        input: || {
            object(
                json!({
                    "code": { "type": "string", "description": "JavaScript code to execute." },
                    "session": { "type": "string", "description": "Named session id to persist top-level variables and Page handles across calls." },
                    "reset": { "type": "boolean", "default": false, "description": "Reset the named session before running." },
                    "timeout_ms": { "type": "integer", "minimum": 100, "maximum": 600000, "default": 60000, "description": "Execution timeout in milliseconds." },
                }),
                &["code"],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "cdp",
        title: "Send raw CDP command",
        description: "Raw Chrome DevTools Protocol (CDP) escape hatch for a tab; accepts any well-formed Domain.method command.",
        input: || {
            object(
                json!({
                    "method": { "type": "string", "description": "CDP method name, such as \"Page.getLayoutMetrics\" or \"DOM.getDocument\"." },
                    "params": { "type": "object", "description": "Optional CDP command parameters object." },
                    "tab": tab(),
                }),
                &["method"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "cookies",
        title: "Manage cookies and storage state",
        description: "Gets, sets, deletes, or clears cookies, or exports/imports storage state for a tab.",
        input: || {
            object(
                json!({
                    "action": {
                        "type": "string",
                        "enum": ["get", "set", "delete", "clear", "export_state", "import_state"],
                        "description": "Cookie or storage state action to perform."
                    },
                    "urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional URLs to filter cookies when action is \"get\"."
                    },
                    "cookies": {
                        "type": "array",
                        "items": { "type": "object" },
                        "description": "Cookies to set when action is \"set\"."
                    },
                    "name": { "type": "string", "description": "Cookie name when action is \"delete\"." },
                    "url": { "type": "string", "description": "URL scope when action is \"delete\"." },
                    "domain": { "type": "string", "description": "Domain scope when action is \"delete\"." },
                    "path": { "type": "string", "description": "Path scope when action is \"delete\"." },
                    "state": { "type": "object", "description": "Storage state object to restore when action is \"import_state\"." },
                    "tab": tab(),
                }),
                &["action"],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: None,
            reads: &["get", "export_state"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "pdf",
        title: "Save page as PDF",
        description: "Renders a tab to a PDF file at the given path.",
        input: || {
            object(
                json!({
                    "path": { "type": "string", "description": "File path to save the PDF." },
                    "landscape": { "type": "boolean", "default": false, "description": "Use landscape page orientation." },
                    "print_background": { "type": "boolean", "default": false, "description": "Print background graphics." },
                    "scale": { "type": "number", "minimum": 0.1, "maximum": 2.0, "default": 1.0, "description": "Scale of the webpage rendering." },
                    "tab": tab(),
                }),
                &["path"],
            )
        },
        read_only: false,
        effect: Effect::Reads,
        asks_the_person: false,
    },
    Tool {
        name: "set_audio_muted",
        title: "Mute or unmute tab audio",
        description: "Mutes or unmutes audio playback for a tab.",
        input: || {
            object(
                json!({
                    "muted": { "type": "boolean", "description": "Whether the tab's audio should be muted." },
                    "tab": tab(),
                }),
                &["muted"],
            )
        },
        read_only: false,
        effect: Effect::Acts,
        asks_the_person: false,
    },
    Tool {
        name: "task",
        title: "Manage agent tasks",
        description: "Lists, creates, claims, detaches, or closes persistent agent tasks.",
        input: || {
            object(
                json!({
                    "action": {
                        "type": "string",
                        "enum": ["list", "create", "claim", "detach", "close"],
                        "description": "Task lifecycle action."
                    },
                    "task_id": { "type": "string", "description": "Task id to claim, detach, or close." },
                    "label": { "type": "string", "description": "Optional human-readable label when creating a task." },
                    "keep": {
                        "description": "Which tabs to keep when closing a task: \"all\" or an array of tab ids.",
                        "oneOf": [
                            { "type": "string", "enum": ["all"] },
                            { "type": "array", "items": { "type": "string" } }
                        ]
                    },
                }),
                &["action"],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "release",
        title: "Finish",
        description: "Tells Orbit you are done. Default (keep omitted or []) closes your tabs and auto-destroys the temporary Space with zero residue; pass keep: [\"t4\"] or keep: \"all\" (with optional name & present) to deliver a persistent Space to the user (delivered Spaces sleep when idle, never auto-destroy). On a taken-over user Space, detaches without closing user tabs.",
        input: || {
            object(
                json!({
                    "summary": { "type": "string", "description": "What you did, in a sentence the person will read." },
                    "keep": {
                        "description": "Tabs to keep: omit or [] to dispose the Space; tab id array [\"t4\"] or \"all\" to deliver to the user.",
                        "oneOf": [
                            { "type": "string", "enum": ["all"] },
                            { "type": "array", "items": { "type": "string" } }
                        ]
                    },
                    "name": { "type": "string", "description": "Optional Space name when delivering to the user." },
                    "present": {
                        "type": "string",
                        "enum": ["notify", "switch", "silent"],
                        "default": "notify",
                        "description": "How to present a delivered Space: \"notify\" (sidebar badge, no focus steal), \"switch\", or \"silent\"."
                    },
                    "close": { "type": "boolean", "default": true, "description": "Legacy alias for keep; prefer keep." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::Manages,
        asks_the_person: false,
    },
    Tool {
        name: "space",
        title: "Manage spaces",
        description: "Inspects or manages Orbit Spaces (info, list_tabs, create, rename, delete, set_theme, suspend, wake, set_adblock).",
        input: || {
            object(
                json!({
                    "action": { "type": "string", "enum": ["info", "list_tabs", "create", "rename", "delete", "set_theme", "suspend", "wake", "set_adblock"], "default": "info" },
                    "space": { "type": "string", "description": "Target space name or id (defaults to active space)." },
                    "name": { "type": "string", "description": "Space name for create or rename." },
                    "profile": { "type": "string", "description": "Optional profile name or mode for create." },
                    "theme": { "type": "string", "description": "Preset theme name or index (0-9) for set_theme." },
                    "enabled": { "type": "boolean", "description": "Enable or disable adblock for set_adblock." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("info"),
            reads: &["info", "list_tabs"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "split",
        title: "Manage split view",
        description: "Inspects or controls split-pane layouts in the active Orbit window.",
        input: || {
            object(
                json!({
                    "action": { "type": "string", "enum": ["status", "join", "add", "remove", "set_layout", "separate"], "default": "status" },
                    "tab": tab(),
                    "other_tab": { "type": "string", "description": "Second tab id (e.g. \"t4\") for join." },
                    "layout": { "type": "string", "enum": ["single", "cols2", "cols3", "main_stack", "grid2x2"], "description": "Layout mode for set_layout." },
                    "side": { "type": "string", "enum": ["left", "right"], "description": "Side placement when joining." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("status"),
            reads: &["status"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "pins",
        title: "Manage pins and favorites",
        description: "Lists or manages pinned tabs, favorites, and pin folders in a Space.",
        input: || {
            object(
                json!({
                    "action": { "type": "string", "enum": ["list", "pin", "unpin", "favorite", "unfavorite", "folder_create", "folder_move", "folder_delete"], "default": "list" },
                    "tab": tab(),
                    "folder_id": { "type": ["integer", "string"], "description": "Target folder id for folder_move or folder_delete." },
                    "name": { "type": "string", "description": "Folder name for folder_create." },
                    "space": { "type": "string", "description": "Optional space name or id." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "history",
        title: "Browse history",
        description: "Lists recent history, searches history entries, or forgets a URL from history.",
        input: || {
            object(
                json!({
                    "action": { "type": "string", "enum": ["recent", "search", "forget"], "default": "recent" },
                    "query": { "type": "string", "description": "Search query for search." },
                    "url": { "type": "string", "description": "URL to forget." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("recent"),
            reads: &["recent", "search"],
        },
        asks_the_person: false,
    },
    Tool {
        name: "extensions",
        title: "Manage extensions",
        description: "Lists installed extensions, inspects extension info, enables/disables, or pins extensions.",
        input: || {
            object(
                json!({
                    "action": { "type": "string", "enum": ["list", "info", "set_enabled", "pin"], "default": "list" },
                    "id": { "type": "string", "description": "Extension key or id." },
                    "enabled": { "type": "boolean", "description": "Enable or disable the extension for set_enabled." },
                    "pinned": { "type": "boolean", "description": "Pin or unpin the extension for pin." },
                }),
                &[],
            )
        },
        read_only: false,
        effect: Effect::ReadsWhen {
            param: "action",
            default: Some("list"),
            reads: &["list", "info"],
        },
        asks_the_person: false,
    },
];

#[cfg(test)]
mod meta_tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;

    #[test]
    fn tool_metas_are_unique_and_found() {
        assert_eq!(TOOL_METAS.len(), 43);
        let mut seen = HashSet::new();
        for meta in TOOL_METAS {
            assert!(seen.insert(meta.name), "{} twice", meta.name);
            assert!(std::ptr::eq(find_meta(meta.name).unwrap(), meta));
        }
        assert!(find_meta("nonexistent_tool").is_none());
        assert!(!find_meta("snapshot").unwrap().acts(&json!({})));
        assert!(find_meta("click").unwrap().acts(&json!({})));
        assert!(find_meta("wait_for_control").unwrap().timeout().is_none());
    }
}

#[cfg(all(test, feature = "cli"))]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_are_unique_and_found() {
        let mut seen = HashSet::new();
        for tool in TOOLS {
            assert!(seen.insert(tool.name), "{} twice", tool.name);
            assert!(std::ptr::eq(find(tool.name).unwrap(), tool));
        }
        assert!(find("nonexistent_tool").is_none());
    }

    #[test]
    fn every_schema_is_a_closed_object_whose_required_fields_exist() {
        for tool in TOOLS {
            let schema = (tool.input)();
            assert_eq!(schema["type"], "object", "{}", tool.name);
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
            for required in schema["required"].as_array().unwrap() {
                let name = required.as_str().unwrap();
                assert!(
                    schema["properties"].get(name).is_some(),
                    "{} requires {name}, which it doesn't describe",
                    tool.name
                );
            }
        }
    }

    #[test]
    fn every_tool_is_classified_for_read_only_workspaces() {
        assert_eq!(TOOLS.len(), 43, "a tool was added or removed");
        let reads = |tool: &Tool| !tool.acts(&json!({}));
        let classified: Vec<(&str, Effect)> = TOOLS.iter().map(|t| (t.name, t.effect)).collect();
        for (name, effect) in &classified {
            let tool = find(name).unwrap();
            match effect {
                // An `Effect` that depends on a parameter names one the
                // schema has, and values its enum offers.
                Effect::ReadsWhen {
                    param,
                    default,
                    reads: values,
                } => {
                    let schema = (tool.input)();
                    let property = &schema["properties"][param];
                    let offered: Vec<&str> = property["enum"]
                        .as_array()
                        .unwrap_or_else(|| panic!("{name}.{param} has no enum"))
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    for value in values.iter().chain(default.iter()) {
                        assert!(offered.contains(value), "{name}.{param} has no {value:?}");
                    }
                    if let Some(default) = default {
                        assert_eq!(property["default"], *default, "{name}.{param}");
                    }
                    // Values that are not reads act.
                    for value in offered.iter().filter(|value| !values.contains(value)) {
                        let mut args = serde_json::Map::new();
                        args.insert(param.to_string(), json!(value));
                        assert!(tool.acts(&Value::Object(args)), "{name} {value}");
                    }
                }
                Effect::Acts => assert!(!reads(tool), "{name}"),
                Effect::Reads | Effect::Navigates | Effect::Manages => {
                    assert!(reads(tool), "{name}")
                }
            }
            // MCP's read-only hint never claims a tool that acts only looks.
            if tool.read_only {
                assert!(
                    matches!(effect, Effect::Reads | Effect::ReadsWhen { .. }),
                    "{name} is hinted read-only but is {effect:?}"
                );
            }
        }
    }

    #[test]
    fn read_only_refuses_what_acts_and_leaves_what_reads() {
        let acts = |name: &str, args: Value| find(name).unwrap().acts(&args);
        for name in [
            "click",
            "type",
            "paste",
            "select",
            "press",
            "mouse",
            "drag_and_drop",
            "upload",
            "eval",
            "fetch",
            "cdp",
            "dialog",
            "close_tab",
            "set_audio_muted",
        ] {
            assert!(acts(name, json!({})), "{name}");
        }
        for name in [
            "snapshot",
            "read",
            "screenshot",
            "tabs",
            "console",
            "network",
            "pdf",
            "downloads",
            "wait_for_download",
            "spaces",
            "space",
            "split",
            "pins",
            "history",
            "extensions",
            "wait_for_control",
            "scroll",
            "hover",
            "open",
            "navigate",
            "batch",
            "script",
            "hand_off",
            "release",
            "task",
            "take_over",
            "switch_space",
        ] {
            assert!(!acts(name, json!({})), "{name}");
        }
        assert!(!acts("network", json!({ "action": "har" })));
        assert!(!acts("network", json!({ "action": "apis" })));
        assert!(acts("network", json!({ "action": "mock" })));
        assert!(acts("network", json!({ "action": "block" })));
        assert!(acts("network", json!({ "action": "clear_rules" })));
        assert!(!acts("cookies", json!({ "action": "get" })));
        assert!(!acts("cookies", json!({ "action": "export_state" })));
        for action in ["set", "delete", "clear", "import_state"] {
            assert!(acts("cookies", json!({ "action": action })), "{action}");
        }
        // Left out, a required action is judged as acting.
        assert!(acts("cookies", json!({})));
        assert!(!acts("wait", json!({ "for": "load" })));
        assert!(!acts("wait", json!({ "for": "watch" })));
        // A predicate is JavaScript the page runs.
        assert!(acts("wait", json!({ "for": "function" })));

        // Consolidated native Orbit control tools & extended downloads.
        assert!(!acts("space", json!({})));
        assert!(!acts("space", json!({ "action": "info" })));
        assert!(!acts("space", json!({ "action": "list_tabs" })));
        for action in [
            "create",
            "rename",
            "delete",
            "set_theme",
            "suspend",
            "wake",
            "set_adblock",
        ] {
            assert!(acts("space", json!({ "action": action })), "space {action}");
        }

        assert!(!acts("split", json!({})));
        assert!(!acts("split", json!({ "action": "status" })));
        for action in ["join", "add", "remove", "set_layout", "separate"] {
            assert!(acts("split", json!({ "action": action })), "split {action}");
        }

        assert!(!acts("pins", json!({})));
        assert!(!acts("pins", json!({ "action": "list" })));
        for action in [
            "pin",
            "unpin",
            "favorite",
            "unfavorite",
            "folder_create",
            "folder_move",
            "folder_delete",
        ] {
            assert!(acts("pins", json!({ "action": action })), "pins {action}");
        }

        assert!(!acts("history", json!({})));
        assert!(!acts("history", json!({ "action": "recent" })));
        assert!(!acts("history", json!({ "action": "search" })));
        assert!(acts("history", json!({ "action": "forget" })));

        assert!(!acts("extensions", json!({})));
        assert!(!acts("extensions", json!({ "action": "list" })));
        assert!(!acts("extensions", json!({ "action": "info" })));
        assert!(acts("extensions", json!({ "action": "set_enabled" })));
        assert!(acts("extensions", json!({ "action": "pin" })));

        assert!(!acts("downloads", json!({})));
        assert!(!acts("downloads", json!({ "action": "list" })));
        for action in ["pause", "resume", "cancel", "reveal", "forget"] {
            assert!(
                acts("downloads", json!({ "action": action })),
                "downloads {action}"
            );
        }
    }

    #[test]
    fn open_takes_the_guardrails() {
        let schema = (find("open").unwrap().input)();
        assert_eq!(schema["properties"]["allowed_domains"]["type"], "array");
        assert_eq!(schema["properties"]["allowed_domains"]["minItems"], 1);
        assert_eq!(schema["properties"]["read_only"]["type"], "boolean");
        assert_eq!(schema["properties"]["read_only"]["default"], false);
        assert_eq!(schema["required"], json!(["url"]));
    }

    #[test]
    fn only_questions_to_the_person_wait_forever() {
        for tool in TOOLS {
            assert_eq!(
                tool.timeout().is_none(),
                tool.asks_the_person,
                "{}",
                tool.name
            );
        }
    }

    #[test]
    fn the_instructions_name_only_tools_there_are() {
        // Answers and levels the instructions quote, which are not tools.
        let not_tools = ["stopped", "paused", "stale_ref"];
        for (index, quoted) in INSTRUCTIONS.split('`').enumerate() {
            if index % 2 == 1 && !not_tools.contains(&quoted) {
                assert!(find(quoted).is_some(), "the instructions name `{quoted}`");
            }
        }
    }

    #[test]
    fn take_over_schema_matches_contract() {
        let take_over = find("take_over").expect("take_over tool registered");
        assert!(!take_over.read_only);
        assert!(!take_over.asks_the_person);
        assert!(take_over.timeout().is_some());
        let schema = (take_over.input)();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["reason"]));
        assert_eq!(schema["properties"]["reason"]["type"], "string");
        assert_eq!(schema["properties"]["space"]["type"], "string");
        assert_eq!(schema["properties"]["window_id"]["type"], "string");
        assert_eq!(schema["properties"]["space_id"]["type"], "string");
        assert_eq!(schema["properties"]["tab_id"]["type"], "string");
    }

    #[test]
    fn mcp_gets_names_schemas_and_hints() {
        let listed = find("snapshot").unwrap().to_mcp();
        assert_eq!(listed["name"], "snapshot");
        assert_eq!(listed["inputSchema"]["type"], "object");
        assert_eq!(listed["annotations"]["readOnlyHint"], true);
    }

    #[test]
    fn new_and_updated_schemas_match_contract() {
        let snapshot = (find("snapshot").unwrap().input)();
        assert_eq!(snapshot["properties"]["scope"]["default"], "viewport");
        assert!(snapshot["properties"].get("root").is_some());
        assert_eq!(snapshot["properties"]["diff"]["default"], false);

        let paste = find("paste").unwrap();
        assert!(!paste.read_only);
        assert!(!paste.asks_the_person);
        let paste_schema = (paste.input)();
        assert_eq!(paste_schema["required"], json!(["text"]));
        assert!(paste_schema["properties"].get("tab").is_some());
        assert!(paste_schema["properties"].get("html").is_some());

        let hand_off = find("hand_off").unwrap();
        assert!(!hand_off.read_only);
        assert!(!hand_off.asks_the_person);
        let hand_off_schema = (hand_off.input)();
        assert_eq!(hand_off_schema["required"], json!(["reason"]));

        let wait_for_control = find("wait_for_control").unwrap();
        assert!(wait_for_control.read_only);
        assert!(wait_for_control.asks_the_person);
        let wfc_schema = (wait_for_control.input)();
        assert_eq!(wfc_schema["required"], json!([]));
        assert_eq!(wfc_schema["properties"]["timeout_ms"]["minimum"], 1000);
        assert_eq!(wfc_schema["properties"]["timeout_ms"]["maximum"], 600000);
        assert_eq!(wfc_schema["properties"]["timeout_ms"]["default"], 300000);

        let screenshot = (find("screenshot").unwrap().input)();
        assert_eq!(screenshot["properties"]["format"]["default"], "jpeg");
        assert_eq!(screenshot["properties"]["quality"]["default"], 80);
        assert_eq!(screenshot["properties"]["scale"]["default"], "css");
        assert!(screenshot["properties"].get("path").is_some());

        for name in ["click", "type", "press", "scroll", "select", "batch"] {
            let schema = (find(name).unwrap().input)();
            assert_eq!(
                schema["properties"]["then_snapshot"]["default"], false,
                "{name} missing then_snapshot"
            );
        }
        assert_eq!(
            (find("click").unwrap().input)()["properties"]["force"]["default"],
            false
        );

        let wait_schema = (find("wait").unwrap().input)();
        let wait_for = wait_schema["properties"]["for"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert_eq!(
            wait_for,
            vec![
                "load",
                "text",
                "url",
                "selector",
                "networkidle",
                "function",
                "watch"
            ]
        );

        assert!(find("console").unwrap().read_only);
        for name in ["batch", "eval", "fetch", "network", "dialog", "script"] {
            assert!(
                !find(name).unwrap().read_only,
                "{name} should not be read_only"
            );
        }

        let script = find("script").unwrap();
        assert!(!script.read_only);
        assert!(!script.asks_the_person);
        let script_schema = (script.input)();
        assert_eq!(script_schema["required"], json!(["code"]));
        assert!(script_schema["properties"].get("session").is_some());
        assert_eq!(script_schema["properties"]["reset"]["default"], false);
        assert_eq!(script_schema["properties"]["timeout_ms"]["minimum"], 100);
        assert_eq!(script_schema["properties"]["timeout_ms"]["maximum"], 600000);
        assert_eq!(script_schema["properties"]["timeout_ms"]["default"], 60000);
    }

    #[test]
    fn open_schema_includes_name_and_profile() {
        let open = find("open").unwrap();
        assert!(!open.read_only);
        assert!(!open.asks_the_person);
        let schema = (open.input)();
        assert_eq!(schema["required"], json!(["url"]));
        assert_eq!(schema["properties"]["url"]["type"], "string");
        assert_eq!(schema["properties"]["new_tab"]["type"], "boolean");
        assert_eq!(schema["properties"]["new_tab"]["default"], true);
        assert_eq!(schema["properties"]["name"]["type"], "string");
        assert_eq!(schema["properties"]["profile"]["type"], "string");
    }

    #[test]
    fn release_schema_includes_keep_summary_and_close() {
        let release = find("release").unwrap();
        assert!(!release.read_only);
        assert!(!release.asks_the_person);
        let schema = (release.input)();
        assert_eq!(schema["required"], json!([]));
        assert_eq!(schema["properties"]["summary"]["type"], "string");
        assert_eq!(schema["properties"]["close"]["type"], "boolean");
        assert_eq!(schema["properties"]["close"]["default"], true);
        let keep = &schema["properties"]["keep"];
        assert!(keep.is_object(), "release schema missing keep");
        assert_eq!(
            keep["oneOf"],
            json!([
                { "type": "string", "enum": ["all"] },
                { "type": "array", "items": { "type": "string" } }
            ])
        );
    }

    #[test]
    fn tool_count_is_43() {
        assert_eq!(TOOLS.len(), 43);
    }

    #[test]
    fn tool_metas_match_tools_in_lockstep() {
        assert_eq!(TOOL_METAS.len(), TOOLS.len());
        for (meta, tool) in TOOL_METAS.iter().zip(TOOLS.iter()) {
            assert_eq!(meta.name, tool.name, "name mismatch");
            assert_eq!(
                meta.effect, tool.effect,
                "effect mismatch for {}",
                tool.name
            );
            assert_eq!(
                meta.asks_the_person, tool.asks_the_person,
                "asks_the_person mismatch for {}",
                tool.name
            );
        }
    }

    #[test]
    fn micro_tool_stays_under_300_bytes() {
        let len = serde_json::to_string(&micro_tool()).unwrap().len();
        assert!(len < 300, "micro_tool() is {len} bytes, must stay < 300");
    }

    #[test]
    fn mutating_tools_are_never_marked_read_only() {
        for name in [
            "open",
            "navigate",
            "click",
            "type",
            "select",
            "scroll",
            "hover",
            "press",
            "mouse",
            "drag_and_drop",
            "upload",
            "wait_for_download",
            "close_tab",
            "eval",
            "fetch",
            "pdf",
            "network",
            "dialog",
            "switch_space",
            "take_over",
            "paste",
            "hand_off",
            "cookies",
            "cdp",
            "set_audio_muted",
            "batch",
            "release",
            "script",
        ] {
            let tool = find(name).unwrap_or_else(|| panic!("missing tool {name}"));
            assert!(
                !tool.read_only,
                "mutating tool `{name}` must not be read_only"
            );
        }
        assert!(!find("switch_space").unwrap().asks_the_person);
        assert!(!find("take_over").unwrap().asks_the_person);
    }

    #[test]
    fn phase_7a_new_and_updated_schemas_match_contract() {
        let upload = find("upload").expect("upload tool registered");
        assert!(!upload.read_only);
        assert!(!upload.asks_the_person);
        let upload_schema = (upload.input)();
        assert_eq!(upload_schema["type"], "object");
        assert_eq!(upload_schema["additionalProperties"], false);
        assert_eq!(upload_schema["required"], json!(["files"]));
        assert_eq!(upload_schema["properties"]["tab"]["type"], "string");
        assert_eq!(upload_schema["properties"]["ref"]["type"], "string");
        assert_eq!(upload_schema["properties"]["files"]["type"], "array");
        assert_eq!(
            upload_schema["properties"]["files"]["items"]["type"],
            "string"
        );
        assert_eq!(
            upload_schema["properties"]["then_snapshot"]["default"],
            false
        );

        let downloads = find("downloads").expect("downloads tool registered");
        assert!(!downloads.read_only);
        assert!(!downloads.asks_the_person);
        let downloads_schema = (downloads.input)();
        assert_eq!(downloads_schema["required"], json!([]));
        assert_eq!(downloads_schema["properties"]["action"]["default"], "list");
        assert_eq!(downloads_schema["properties"]["limit"]["minimum"], 1);
        assert_eq!(downloads_schema["properties"]["limit"]["maximum"], 200);
        assert_eq!(downloads_schema["properties"]["limit"]["default"], 20);
        assert_eq!(
            downloads_schema["properties"]["active_only"]["default"],
            false
        );

        let wait_dl = find("wait_for_download").expect("wait_for_download tool registered");
        assert!(!wait_dl.read_only);
        assert!(!wait_dl.asks_the_person);
        let wait_dl_schema = (wait_dl.input)();
        assert_eq!(wait_dl_schema["required"], json!([]));
        assert_eq!(wait_dl_schema["properties"]["tab"]["type"], "string");
        assert_eq!(wait_dl_schema["properties"]["save_as"]["type"], "string");
        assert_eq!(wait_dl_schema["properties"]["timeout_ms"]["minimum"], 100);
        assert_eq!(
            wait_dl_schema["properties"]["timeout_ms"]["maximum"],
            110000
        );
        assert_eq!(wait_dl_schema["properties"]["timeout_ms"]["default"], 30000);
        assert_eq!(wait_dl_schema["properties"]["since_key"]["minimum"], 0);

        let mouse = find("mouse").expect("mouse tool registered");
        assert!(!mouse.read_only);
        assert!(!mouse.asks_the_person);
        let mouse_schema = (mouse.input)();
        assert_eq!(mouse_schema["required"], json!(["action", "x", "y"]));
        assert_eq!(
            mouse_schema["properties"]["action"]["enum"],
            json!(["click", "move", "down", "up", "wheel"])
        );
        assert_eq!(mouse_schema["properties"]["x"]["type"], "number");
        assert_eq!(mouse_schema["properties"]["y"]["type"], "number");
        assert_eq!(
            mouse_schema["properties"]["button"]["enum"],
            json!(["left", "right", "middle"])
        );
        assert_eq!(mouse_schema["properties"]["button"]["default"], "left");
        assert_eq!(mouse_schema["properties"]["double"]["default"], false);
        assert_eq!(mouse_schema["properties"]["delta_x"]["default"], 0);
        assert_eq!(mouse_schema["properties"]["delta_y"]["default"], 0);
        assert_eq!(
            mouse_schema["properties"]["modifiers"]["items"]["enum"],
            json!(["shift", "control", "alt", "meta"])
        );
        assert_eq!(
            mouse_schema["properties"]["then_snapshot"]["default"],
            false
        );

        let dnd = find("drag_and_drop").expect("drag_and_drop tool registered");
        assert!(!dnd.read_only);
        assert!(!dnd.asks_the_person);
        let dnd_schema = (dnd.input)();
        assert_eq!(dnd_schema["required"], json!([]));
        assert_eq!(dnd_schema["properties"]["tab"]["type"], "string");
        assert_eq!(dnd_schema["properties"]["source_ref"]["type"], "string");
        assert_eq!(dnd_schema["properties"]["target_ref"]["type"], "string");
        assert_eq!(dnd_schema["properties"]["source_x"]["type"], "number");
        assert_eq!(dnd_schema["properties"]["source_y"]["type"], "number");
        assert_eq!(dnd_schema["properties"]["target_x"]["type"], "number");
        assert_eq!(dnd_schema["properties"]["target_y"]["type"], "number");
        assert_eq!(dnd_schema["properties"]["steps"]["minimum"], 1);
        assert_eq!(dnd_schema["properties"]["steps"]["maximum"], 50);
        assert_eq!(dnd_schema["properties"]["steps"]["default"], 10);
        assert_eq!(dnd_schema["properties"]["then_snapshot"]["default"], false);

        let press = find("press").expect("press tool registered");
        let press_schema = (press.input)();
        assert_eq!(press_schema["required"], json!(["key"]));
        assert_eq!(
            press_schema["properties"]["action"]["enum"],
            json!(["press", "down", "up"])
        );
        assert_eq!(press_schema["properties"]["action"]["default"], "press");
        assert!(press.description.contains("ControlOrMeta+a"));

        let scroll = find("scroll").expect("scroll tool registered");
        assert!(scroll.description.contains("container"));
    }

    #[test]
    fn phase_7b_7c_new_and_updated_schemas_match_contract() {
        let cdp = find("cdp").expect("cdp tool registered");
        assert!(!cdp.read_only);
        let cdp_schema = (cdp.input)();
        assert_eq!(cdp_schema["required"], json!(["method"]));
        assert_eq!(cdp_schema["properties"]["method"]["type"], "string");
        assert_eq!(cdp_schema["properties"]["params"]["type"], "object");
        assert_eq!(cdp_schema["properties"]["tab"]["type"], "string");

        let cookies = find("cookies").expect("cookies tool registered");
        assert!(!cookies.read_only);
        let cookies_schema = (cookies.input)();
        assert_eq!(cookies_schema["required"], json!(["action"]));
        assert_eq!(
            cookies_schema["properties"]["action"]["enum"],
            json!([
                "get",
                "set",
                "delete",
                "clear",
                "export_state",
                "import_state"
            ])
        );
        for field in [
            "urls", "cookies", "name", "url", "domain", "path", "state", "tab",
        ] {
            assert!(
                cookies_schema["properties"].get(field).is_some(),
                "cookies missing {field}"
            );
        }

        let pdf = find("pdf").expect("pdf tool registered");
        assert!(!pdf.read_only);
        let pdf_schema = (pdf.input)();
        assert_eq!(pdf_schema["required"], json!(["path"]));
        assert_eq!(pdf_schema["properties"]["landscape"]["type"], "boolean");
        assert_eq!(
            pdf_schema["properties"]["print_background"]["type"],
            "boolean"
        );
        assert_eq!(pdf_schema["properties"]["scale"]["type"], "number");
        assert_eq!(pdf_schema["properties"]["tab"]["type"], "string");

        let mute = find("set_audio_muted").expect("set_audio_muted tool registered");
        assert!(!mute.read_only);
        let mute_schema = (mute.input)();
        assert_eq!(mute_schema["required"], json!(["muted"]));
        assert_eq!(mute_schema["properties"]["muted"]["type"], "boolean");
        assert_eq!(mute_schema["properties"]["tab"]["type"], "string");

        let task = find("task").expect("task tool registered");
        assert!(!task.read_only);
        let task_schema = (task.input)();
        assert_eq!(task_schema["required"], json!(["action"]));
        assert_eq!(
            task_schema["properties"]["action"]["enum"],
            json!(["list", "create", "claim", "detach", "close"])
        );
        assert_eq!(task_schema["properties"]["task_id"]["type"], "string");
        assert_eq!(task_schema["properties"]["label"]["type"], "string");
        assert!(task_schema["properties"]["keep"]["oneOf"].is_array());

        let wait_schema = (find("wait").unwrap().input)();
        assert_eq!(
            wait_schema["properties"]["for"]["enum"],
            json!([
                "load",
                "text",
                "url",
                "selector",
                "networkidle",
                "function",
                "watch"
            ])
        );
        assert_eq!(
            wait_schema["properties"]["state"]["enum"],
            json!(["attached", "visible", "hidden", "detached"])
        );
        assert!(wait_schema["properties"].get("arg").is_some());
        assert_eq!(wait_schema["properties"]["conditions"]["type"], "array");

        let fetch_schema = (find("fetch").unwrap().input)();
        assert_eq!(fetch_schema["properties"]["requests"]["type"], "array");
        assert_eq!(fetch_schema["properties"]["concurrency"]["type"], "integer");
        assert_eq!(fetch_schema["properties"]["concurrency"]["default"], 6);
        assert!(fetch_schema["required"].as_array().unwrap().is_empty());

        for name in ["click", "type", "select", "hover"] {
            let schema = (find(name).unwrap().input)();
            assert_eq!(schema["properties"]["locator"]["type"], "string", "{name}");
            assert_eq!(schema["properties"]["nth"]["type"], "integer", "{name}");
            assert_eq!(schema["properties"]["strict"]["type"], "boolean", "{name}");
            assert_eq!(schema["properties"]["strict"]["default"], true, "{name}");
            let required = schema["required"].as_array().unwrap();
            assert!(
                !required.iter().any(|v| v == "ref"),
                "{name} must not strictly require ref when locator is supported"
            );
        }

        let net_schema = (find("network").unwrap().input)();
        assert_eq!(
            net_schema["properties"]["action"]["enum"],
            json!([
                "list",
                "body",
                "har",
                "apis",
                "block",
                "mock",
                "clear_rules"
            ])
        );
        assert_eq!(net_schema["properties"]["filter"]["type"], "string");
        assert_eq!(net_schema["properties"]["request_id"]["type"], "string");
        assert_eq!(net_schema["properties"]["save_as"]["type"], "string");
        assert_eq!(net_schema["properties"]["urls"]["type"], "array");
        assert_eq!(net_schema["properties"]["rules"]["type"], "array");

        let open_schema = (find("open").unwrap().input)();
        assert_eq!(open_schema["properties"]["task_id"]["type"], "string");
        assert_eq!(
            open_schema["properties"]["profile_mode"]["enum"],
            json!(["ephemeral", "persistent", "clone_space"])
        );
        assert_eq!(
            open_schema["properties"]["source_space_id"]["type"],
            "string"
        );

        let hand_off_schema = (find("hand_off").unwrap().input)();
        assert_eq!(
            hand_off_schema["properties"]["non_blocking"]["type"],
            "boolean"
        );
        assert_eq!(
            hand_off_schema["properties"]["non_blocking"]["default"],
            false
        );
    }

    /// Every name called like a function in `text` (`name(` or `name<`…`>(`),
    /// ignoring `//` comments.
    fn called_names(text: &str) -> Vec<String> {
        let mut names = Vec::new();
        for line in text.lines() {
            let code = line.split("//").next().unwrap_or("");
            let bytes = code.as_bytes();
            let mut start = None;
            for (i, &b) in bytes.iter().enumerate() {
                let ident = b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
                match (ident, start) {
                    (true, None) => start = Some(i),
                    (false, Some(s)) => {
                        if b == b'(' && !bytes[s].is_ascii_digit() {
                            names.push(code[s..i].to_string());
                        }
                        start = None;
                    }
                    _ => {}
                }
            }
        }
        names
    }

    /// Whether `sdk.js` defines `name` as a method, a function or a global.
    fn sdk_defines(sdk: &str, name: &str) -> bool {
        sdk.lines().any(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix("async ").unwrap_or(line);
            line.starts_with(&format!("{name}("))
                || line.starts_with(&format!("{name}: ("))
                || line.starts_with(&format!("{name}: function"))
                || line.contains(&format!("globalThis.{name} = "))
        })
    }

    /// The methods `sdk.js` defines at four spaces in, between `from` and `to`:
    /// the members of the `Page` class or of the `orbit` object.
    fn sdk_members(sdk: &str, from: &str, to: &str) -> Vec<String> {
        let start = sdk.find(from).unwrap();
        let end = start + sdk[start..].find(to).unwrap();
        sdk[start..end]
            .lines()
            .filter_map(|line| {
                let member = line.strip_prefix("    ")?;
                if member.starts_with(' ') {
                    return None;
                }
                let member = member.strip_prefix("async ").unwrap_or(member);
                let name = &member[..member.find('(')?];
                (!name.is_empty()
                    && name != "constructor"
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
                .then(|| name.to_string())
            })
            .collect()
    }

    #[test]
    fn the_script_api_declaration_matches_the_sdk() {
        let sdk = include_str!("script/sdk.js");
        let declaration = include_str!("script/sdk.d.ts");
        let declared: HashSet<String> = called_names(declaration).into_iter().collect();
        assert!(declared.len() > 60, "parsed only {declared:?}");
        for name in &declared {
            assert!(
                sdk_defines(sdk, name),
                "sdk.d.ts declares {name}(), which sdk.js does not define"
            );
        }
        let page = sdk_members(sdk, "class Page {", "globalThis.Page = Page;");
        let orbit = sdk_members(sdk, "globalThis.orbit = {", "})();");
        assert!(page.len() > 50 && orbit.len() > 10, "{page:?} {orbit:?}");
        for name in page.iter().chain(&orbit) {
            assert!(
                declared.contains(name),
                "sdk.js defines {name}(), which sdk.d.ts does not declare"
            );
        }
    }

    #[test]
    fn the_script_description_carries_the_api_and_stays_compact() {
        let script = find("script").unwrap();
        assert!(script.description.contains("declare class Page"));
        assert!(script.description.contains("declare const orbit"));
        // Roughly 2k tokens at ~3.5 bytes a token for 43 tools' dense TS declarations.
        assert!(
            script.description.len() < 8_000,
            "the script description grew to {} bytes",
            script.description.len()
        );
    }

    #[test]
    fn slim_tools_list_stays_under_15kb() {
        let slim = slim_tools();
        let envelope = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "tools": slim.iter().map(|t| t.to_mcp()).collect::<Vec<_>>() }
        }))
        .unwrap();
        assert!(
            envelope.len() < 14_800,
            "slim tools/list JSON-RPC envelope is {} bytes, must stay < 14800",
            envelope.len()
        );
    }

    #[test]
    fn slim_tools_exposes_seven_core_tools_and_stays_compact() {
        let slim = slim_tools();
        assert_eq!(slim.len(), SLIM_TOOL_NAMES.len());
        assert_eq!(slim.len(), 7);
        for name in SLIM_TOOL_NAMES {
            assert!(
                slim.iter().any(|tool| tool.name == *name),
                "missing slim tool {name}"
            );
        }
        let payload = serde_json::to_string(
            &json!({ "tools": slim.iter().map(|t| t.to_mcp()).collect::<Vec<_>>() }),
        )
        .unwrap();
        assert!(
            payload.len() < 15_000,
            "slim tools/list payload grew to {} bytes",
            payload.len()
        );
    }

    #[test]
    fn open_schema_includes_optional_space() {
        let open = find("open").expect("open tool");
        let schema = (open.input)();
        assert_eq!(schema["properties"]["space"]["type"], "string");
        let required = schema["required"].as_array().unwrap();
        assert!(
            !required.iter().any(|v| v.as_str() == Some("space")),
            "space should be optional"
        );
    }

    #[test]
    fn click_type_batch_schemas_include_mode_enum() {
        for name in ["click", "type", "batch"] {
            let tool = find(name).unwrap_or_else(|| panic!("missing tool {name}"));
            let schema = (tool.input)();
            let mode = &schema["properties"]["mode"];
            assert_eq!(mode["type"], "string", "{name} mode type");
            assert_eq!(
                mode["enum"],
                json!(["auto", "trusted", "fast"]),
                "{name} mode enum"
            );
            assert_eq!(mode["default"], "auto", "{name} mode default");
            let required = schema["required"].as_array().unwrap();
            assert!(
                !required.iter().any(|v| v.as_str() == Some("mode")),
                "{name} mode must be optional"
            );
        }
    }

    #[cfg(feature = "script")]
    #[test]
    fn sdk_fill_object_and_batch_compile_and_dispatch_expected_payloads() {
        let rt = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&rt).unwrap();
        let calls_json: String = ctx.with(|ctx| {
            ctx.eval::<(), _>(
                r#"
                const __calls = [];
                globalThis.__orbit_start = function(id, method, argsJson) {
                    __calls.push({ method, args: JSON.parse(argsJson) });
                    __orbit_resolve(id, JSON.stringify({ ok: true }));
                };
                globalThis.__orbit_sleep = function() {};
                globalThis.__orbit_log = function() {};
                globalThis.__orbit_fs = function() { return '{"ok":true}'; };
                globalThis.__orbit_skill = function() { return '{"ok":true,"value":{}}'; };
                globalThis.__orbit_env = function() { return undefined; };
                globalThis.__orbit_cwd = function() { return "/"; };
                "#,
            )
            .unwrap();
            ctx.eval::<(), _>(include_str!("script/sdk.js")).unwrap();
            ctx.eval::<(), _>(
                r#"
                const page = orbit.page("t1");
                page.fill(
                    { e1: "alice", "@e2": ["us", "ca"], "css:#bio": "hi" },
                    { submit: "text=Save", mode: "fast", submitMode: "trusted", then_snapshot: true }
                );
                page.fill("e3", "bob");
                page.batch(
                    [
                        { tool: "click", args: { ref: "e4" } },
                        { tool: "read" },
                        { tool: "click", args: { tab: "t9", ref: "e5" } }
                    ],
                    { mode: "trusted" }
                );
                "#,
            )
            .unwrap();
            ctx.eval::<String, _>("JSON.stringify(__calls)").unwrap()
        });

        let calls: Value = serde_json::from_str(&calls_json).unwrap();
        assert_eq!(
            calls,
            json!([
                {
                    "method": "batch",
                    "args": {
                        "steps": [
                            { "tool": "type", "args": { "tab": "t1", "ref": "e1", "text": "alice", "clear": true, "mode": "fast" } },
                            { "tool": "select", "args": { "tab": "t1", "ref": "e2", "values": ["us", "ca"] } },
                            { "tool": "type", "args": { "tab": "t1", "locator": "css:#bio", "text": "hi", "clear": true, "mode": "fast" } },
                            { "tool": "click", "args": { "tab": "t1", "locator": "text=Save", "mode": "trusted" } }
                        ],
                        "then_snapshot": true,
                        "mode": "fast"
                    }
                },
                {
                    "method": "type",
                    "args": { "tab": "t1", "clear": true, "ref": "e3", "text": "bob" }
                },
                {
                    "method": "batch",
                    "args": {
                        "steps": [
                            { "tool": "click", "args": { "tab": "t1", "ref": "e4" } },
                            { "tool": "read", "args": { "tab": "t1" } },
                            { "tool": "click", "args": { "tab": "t9", "ref": "e5" } }
                        ],
                        "mode": "trusted"
                    }
                }
            ])
        );
    }
}
