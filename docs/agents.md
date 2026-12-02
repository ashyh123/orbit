# Agents: Orbit as an MCP server

How an external agent — such as Claude Code, Codex, or Cursor — drives Orbit
Browser over MCP or the `orbit` CLI, and how the implementation is structured.

The rule it follows: **Orbit has no AI in it.** No model, no chat, no API key,
nothing that calls an AI service. It offers a local interface, and shows plainly
when an agent is connected. It is an experimental feature: its switch is under
Settings › Experimental, off by default, and when it is off `agent.sock` does
not exist.

## What is built

- **The `orbit` CLI & MCP server** (`crates/orbit-agent/`):
  - `orbit mcp`: MCP server over stdio (`initialize`, `tools/list`,
    `tools/call`, `ping`, `notifications/cancelled` with end-to-end
    cancellation propagation into `agent.sock` and QuickJS-NG scripts) exposing
    38 tools plus server instructions;
  - `orbit run [-e <code> | <file>] [--session <id>] [--reset] [--timeout-ms <ms>] [--json]`:
    runs programmable JavaScript workflows in the embedded QuickJS-NG
    (`rquickjs`) runtime;
  - `orbit session <list | close <id>>`: manages persistent script sessions
    (with `0600` stderr logging to `<session-socket>.log`);
  - `orbit call <tool> [json]` and `orbit tools`: single-shot tool calls and
    tool listing;
  - `orbit install-cli [--path <dest>] [--uninstall] [--json]`: symlinks
    `orbit` into `/usr/local/bin` or `~/.local/bin` (also exposed in
    Settings › Agents);
  - `orbit setup-mcp [--client <name>] [--command <path>] [--dry-run] [--uninstall] [--json]`:
    auto-detects and configures Claude Code, Cursor, Antigravity, Codex, Gemini
    CLI, and Windsurf with `.bak` backups;
  - `orbit skill [--json]` and `orbit install-skill [--dir <path>] [--client <claude|agents|codex|all>] [--uninstall] [--json]`:
    outputs or installs the built-in `orbit-browser` `SKILL.md`;
  - `orbit doctor [--json]` and `orbit status [--json]`: checks CLI/PATH,
    `cli.sock` `status` RPC, `agent.sock` `0600` permissions, active script
    sessions, and MCP client configs;
  - `orbit import list` / `orbit import --browser <name> [...]`: multi-browser
    profile and cookie/bookmark/history/extension import over a separate
    `cli.sock`;
  - socket security (`crates/orbit-agent/src/socket.rs`): private folder
    ownership check, `0600` permissions, `flock` single-owner lock, and
    `getpeereid` same-UID verification;
  - bundled by `xtask` into `Contents/MacOS/orbit`, signed with the app, with
    dSYM preserved.
- **In Orbit** (`app/src/agent/` and `app/src/browser/agent.rs`):
  - the `agents` setting (off by default, in `settings::EXPERIMENTAL`, never
    overwritten by imported settings files) that starts and stops `agent.sock`;
  - per-space access levels (`No access`, `Ask`, `Allowed`) stored in
    `agent-access.json` and cached via `AccessCache`;
  - unified **Space model** (`SpaceOwnership`, `TabOrigin`) and persistent
    **TaskSpaces** (`task`): one Space type shared by the user and agents. On
    the first `open` or `switch_space`, Orbit creates a normal Space inside the
    existing `BrowserWindow` (using the user's Main profile by default, or
    per-session isolated profiles via `profile: "isolated"` /
    `profile_mode: "ephemeral" | "persistent" | "clone_space"`, with an optional
    human-readable `name` that defaults to the first page's host) using
    off-screen `windowed: false` OSR tabs without stealing focus from the user's
    current Space. OSR popups preserve live `window.opener` (for OAuth/SSO
    `postMessage` callbacks), and interactive actions (`click`, `type`, `press`)
    return inline execution receipts (`receipt.popups`, `receipt.dialog`).
    Persistent tasks (`task` tool) decouple a TaskSpace from a single socket
    connection so stateless or multi-turn agents can `create`, `list`, `claim`,
    `detach`, and `close` workspaces across reconnects. Calling `release` with
    default `keep: []` closes agent-opened tabs and auto-destroys the Space when
    no user tabs remain; passing `keep: ["t4"]` or `keep: "all"` retains those
    tabs and smoothly hands the Space to the user as a permanent Space
    (disconnecting or disabling Agents also cleans up ephemeral agent-owned
    Spaces; Orbit falls back to a standalone window only when no normal Orbit
    window is open);
  - live agent UI: a subtle indicator on the **Spaces Overview** toolbar button
    when agents are active, Spaces Overview cards showing Space ownership and
    active agent status, ambient aurora border, animated per-agent cursor, and
    bottom dock with **Take over** / **Hand back** (or `Esc`) plus one-click
    Space close;
  - Settings › Agents tab: copyable MCP setup commands (`claude mcp add`,
    Codex, generic `mcpServers` JSON) and per-space access controls;
  - `switch_space` with non-activating Ask prompt card (`Allow once`,
    `Always allow`, `Don't allow`) and click-delay guard (`meeting::allow_is_ready`);
  - `take_over` to claim an existing user Space in a `BrowserWindow` (native
    `NSView`) according to Settings › Agents access levels, with user tabs
    automatically protected via `TabOrigin` (`close_tab` refuses pre-existing
    user tabs), `switch_space` locked out on taken-over Spaces, and non-closing
    `release` detach;
  - `hand_off` (blocking or `non_blocking: true`) and `wait_for_control` for
    login, 2FA, and CAPTCHA flows.
- **In `crates/gpui-cef/`**:
  - per-tab in-process `DevToolsFfi` transport (`devtools_ffi.rs`) and
    `devtools_router.rs`;
  - CEF Renderer shared-memory IPC `RendererBridge` (`renderer_bridge.rs`);
  - zero-copy OSR `IOSurface` screenshot capture (`capture.rs`), with automatic
    CDP `Page.captureScreenshot` fallback for native `NSView` windows.

Not yet built: the sidebar badge on the user's own windows showing which spaces
an agent is active in.

### Trying it in a dev build

1. Turn on **Settings › Experimental › Let agents use Orbit** (or set
   `"agents": true` in
   `~/Library/Application Support/Orbit Browser/settings.json`).
2. Start Orbit (`just run`).
3. Run `target/bundle/orbit-browser.app/Contents/MacOS/orbit call spaces` — it
   lists the `Agents` space.
4. Run `orbit call open '{"url": "https://example.com"}'` or run a workflow via
   `orbit run -e 'const p = await orbit.open("https://example.com"); return await p.snapshot();'`.
   For multi-step MCP sessions, connect a client to `orbit mcp`.
5. Run the automated suite with the lightweight Space/Agent verifier `just verify`
   (alias `just test-agent`, or `just verify --live` against a running Orbit;
   see [docs/benchmarks/README.md](benchmarks/README.md)).

## What the person sees

- **Settings › Experimental** lists experimental switches, all off by default.
  Turning on **Let agents use Orbit** reveals **Settings › Agents**.
- **Settings › Agents** provides:
  - the MCP setup snippet (e.g.
    `claude mcp add orbit -- "/Applications/Orbit Browser.app/Contents/MacOS/orbit" mcp`)
    with a copy button;
  - **Run agents silently in the background** (`agents_quiet`, on by default):
    never switches your active Space or tab, raises windows, or steals focus
    while an agent works; instead, Orbit highlights the toolbar indicator when
    an agent needs you (e.g., on `hand_off` or an `Ask` prompt) and keeps
    fallback standalone agent windows offscreen.
  - per-space access levels: **No access** (default for all spaces), **Ask**, or
    **Allowed**.
- **Background launch (`--background`).** Launching Orbit with `--background`
  starts the app behind the current frontmost window without stealing focus.
- **Unified Spaces (`SpaceOwnership` & `TabOrigin`).** Orbit has one Space
  model shared by you and agents — there is no separate "Agent Space" type:
  - When an agent calls `open`, Orbit creates a normal Space in your existing
    Orbit window, named from the optional `name` argument (or the first page's
    host). By default it uses your **Main** profile so the agent can work with
    your existing sessions, or the agent can pass `profile: "isolated"` for a
    clean, logged-out profile (`agents-profile`).
  - Each Space tracks its `SpaceOwnership` (user-owned vs. agent-created or
    agent-claimed) and each tab tracks its `TabOrigin` (user-opened vs.
    agent-opened).
  - Entering your other existing Spaces still follows their configured Settings
    › Agents access level:
    - **No access:** hidden from `spaces` and refused by `switch_space` and
      `take_over`.
    - **Ask:** shows a card over the Space (`Allow once`, `Always allow`,
      `Don't allow`) and blocks until answered. `Always allow` updates the Space
      to **Allowed**.
    - **Allowed:** enters immediately using that Space's profile and sign-ins.
- **Spaces Overview indicator & live Space UI.** When one or more agents are
  active, the **Spaces Overview** toolbar button shows a subtle indicator so
  you can see agent activity without chrome clutter. Switching into an active
  Space reveals the ambient aurora border, animated per-agent cursor (one of six
  per-agent colors), and bottom dock. While the agent owns the Space, clicks and
  keys on the page prompt "Take over to use this space".
- **Taking over an existing Space (`take_over`).** Instead of creating a new
  Space, an agent can call `take_over` to claim one of your existing Spaces in a
  browser window (native `NSView`) and work directly on its open tabs, signed in
  as you are. Private windows and Spaces set to **No access** are always
  refused; Spaces set to **Ask** prompt you first. While attached:
  - the Space shows the agent border/controls so it is always obvious an agent
    is active, and you can pause (**Take over** / `Esc`) or stop it at any time;
  - `switch_space` is refused (the taken-over Space stays in its current Space);
  - `close_tab` only closes tabs with an agent `TabOrigin` — pre-existing user
    tabs are automatically protected and refused;
  - `release` (and disconnect) cleanly detaches the agent without closing your
    Space or your user tabs.
- **Take over / Hand back & selective `release({ keep })`.** Clicking
  **Take over** or pressing `Esc` pauses the agent: calls return `paused` until
  you click **Hand back**. Agents can also request control transfer explicitly
  via `hand_off` + `wait_for_control` (for example during login, 2FA, or
  CAPTCHA). Closing the Space permanently stops the agent (`stopped`). When an
  agent finishes and calls `release`:
  - with `keep` omitted or `[]` (the default), Orbit closes agent-opened tabs
    and automatically destroys the Space if no user tabs remain;
  - with `keep: ["t4"]` or `keep: "all"`, Orbit retains those result tabs and
    smoothly hands the Space to you as a permanent user Space (so you can keep
    browsing right where the agent left off).

## Architecture

```
MCP Client (Claude Code / Codex / Cursor)
  └── stdio (JSON-RPC) ──▶ orbit mcp ──┐
                                       ├── Unix socket (agent.sock) ──▶ Orbit (app/src/agent/)
CLI Script (`orbit run` / `session`)   │                                  ├─ AccessCache (agent-access.json)
  └── QuickJS-NG (rquickjs) ───────────┘                                  ├─ Unified Spaces (SpaceOwnership, TabOrigin, BrowserWindow)
                                                                          ├─ RendererBridge (CEF SHM + agent_renderer.js + dirty_epoch)
CLI Import (`orbit import`)                                               ├─ DevToolsFfi (per-tab BrowserHost FFI)
  └── Unix socket (cli.sock) ─────────▶ Orbit (app/src/cli.rs)            └─ capture.rs (OSR IOSurface readback)
```

### Socket boundary (`agent.sock` vs `cli.sock`)

- **`agent.sock`** (`app/src/agent/server.rs`, `crates/orbit-agent/src/socket.rs`):
  Created under `<profile>/agent.sock` (or the user's cache folder as
  `orbit-agent-<hash>.sock` when the profile path would exceed macOS's 103-byte
  `sockaddr_un` limit, via `protocol::socket_for_profile`). Active only while
  **Settings › Experimental › Let agents use Orbit** is enabled. Enforces owner-only
  directory checks, `0600` socket permissions, `flock` single-instance lock, and
  `getpeereid` same-UID peer verification. One connection corresponds to one
  agent session and one Space (`SpaceOwnership`).
- **`cli.sock`** (`app/src/cli.rs`, `protocol::cli_socket_for_profile`):
  A separate local control socket that runs unconditionally whenever Orbit is
  open — it does **not** require enabling Experimental Agents. It uses the same
  same-UID `Listener` checks and serves only `hello`, `import_list`, and
  `import_run` for `orbit import`, never exposed to MCP clients.

### Fast-path page access & transport

- **Per-tab `DevToolsFfi`** (`crates/gpui-cef/src/platform/cef/devtools_ffi.rs`):
  Instead of multiplexing every tab through the process-wide DevTools pipe,
  each tab attaches a persistent `DevToolsMessageObserver` directly to its
  `BrowserHost`. `on_dev_tools_message` copies raw bytes onto an `mpsc` channel
  and returns `1` in O(1) — zero JSON parsing on the GPUI/CEF main thread and
  zero head-of-line blocking across tabs — while a per-tab background thread
  parses CDP responses and events (including flattened child OOPIF sessions).
- **CEF Renderer SHM `RendererBridge` + `agent_renderer.js` + `dirty_epoch` cache**
  (`crates/gpui-cef/src/platform/cef/renderer_bridge.rs`, `app/src/bin/helper.rs`,
  `app/src/agent/page.rs`, `app/src/agent/tools.rs`):
  Browser-to-renderer fast path over CEF `ProcessMessage` (`orbit.agent.req`,
  `orbit.agent.res`, `orbit.agent.dirty`) with `SharedMemoryRegion` binary
  framing (`[req_id: u64 LE][payload_len: u32 LE][utf8 json]`). The main thread
  reads only the 12-byte header without parsing JSON. `agent_renderer.js` runs
  in the CEF renderer helper process to extract viewport/full/subtree DOM
  snapshots and signal mutations via `dirty_epoch`. Unchanged `snapshot` calls
  with matching `(interactive, scope, selector, root)` hit the in-memory cache
  in sub-millisecond time (zero CDP, zero IPC); complex or unsupported cases
  fall back seamlessly to CDP.
- **Zero-copy OSR `IOSurface` capture & native `NSView` fallback** (`crates/gpui-cef/src/platform/cef/capture.rs`):
  Dedicated agent windows render off-screen (`windowed: false`).
  `Webview::capture_osr_frame` retains the current frame's kernel-backed
  `IOSurface` in O(1) on the main thread and returns a `Send + 'static`
  `OsrFrameHandle`; CPU readback, BGRA-to-RGB conversion, optional CSS-pixel
  downscaling, and JPEG/PNG encoding all run on a background thread. When an
  agent attaches to a user's native `NSView` window via `take_over`,
  `RendererBridge` (CEF SHM) continues to serve fast snapshots and `screenshot`
  falls back automatically to CDP `Page.captureScreenshot`.
- **`AccessCache`** (`app/src/agent/access.rs`):
  Caches `agent-access.json` in memory keyed by file `mtime`, so hot-path checks
  like `check_space()` avoid re-reading and parsing JSON on every tool call
  while still picking up changes on disk immediately.
- **Non-activating `agent_page_bg`** (`app/src/browser/agent.rs`,
  `app/src/agent/tools.rs`):
  Resolves target tabs by id without activating or switching the visible tab in
  the agent window, enabling concurrent multi-tab reads, snapshots, and actions
  without tab-switch contention.
- **Embedded QuickJS-NG (`rquickjs`) script engine**
  (`crates/orbit-agent/src/script/`):
  Compiles and runs JavaScript workflows in-process inside `orbit` (both via
  the MCP `script` tool and the `orbit run` / `orbit session` CLI commands).
  Exposes top-level `await`, `orbit.*` tool bindings, `Page` handles, `findRef`,
  `sleep`, and `fs`, with optional persistent named sessions (`SessionManager`
  in `runtime.rs` and background `session_host.rs` for CLI sessions).

### Security gates (enforced in Orbit)

All checks run inside Orbit (`app/src/agent/tools.rs`, `app/src/agent/mod.rs`),
never trusting the client:

- **Every call & after every wait:** verifies the agent is connected, its window
  is open and not paused, and the current space still permits access at its
  current level.
- **Immediate revocation:** lowering a space to `No access` or `Ask` in Settings
  immediately returns any agent window in that space to `Agents`, closes its
  tabs there, and dismisses pending Ask prompts.
- **Fail closed:** disconnecting, closing the window, or turning off Agents
  invalidates the agent's token, checked again on the background thread right
  before dispatching page input.
- **Web URLs only:** tools operate only on `http(s)` and `about:blank` tabs;
  Orbit internal pages, extensions, DevTools, `view-source:`, `file:`, and
  `data:` are refused.
- **No browser shortcuts:** `press` blocks Command (`meta`) and Control+Tab /
  Control+digit shortcuts.
- **Secret redaction in snapshots:** password fields and credit-card/OTP
  autocomplete fields have their values omitted from `snapshot` output (note:
  `screenshot` captures pixels as rendered).
- **Per-session profile isolation & controlled CDP allowlist:** isolated agent
  sessions (`profile: "isolated"` / `profile_mode: "ephemeral"`) get clean,
  non-overlapping storage so cookies and `localStorage` never bleed between
  independent clients; `profile_mode: "clone_space"` can clone a permitted
  `source_space_id` into a throwaway profile. The raw `cdp` tool enforces a
  strict domain/method allowlist that blocks destructive browser-wide commands
  such as `Browser.close` and `Target.createBrowserContext`.
- **Import isolation:** browser and settings imports never target an agent or
  private window.

## The 38 MCP tools

MCP clients expose these as `mcp__orbit__<name>`. `tab` is optional on most
tools and defaults to the active tab in the agent window (tab ids look like
`w2-t14`). `then_snapshot` (default `false`) is supported on `click`, `type`,
`press`, `scroll`, `select`, `upload`, `mouse`, `drag_and_drop`, and `batch`
to return a fresh snapshot in the same round trip. `click`, `type`, `select`,
and `hover` accept either a snapshot `ref` or a direct semantic `locator`
(`text=...`, `role:button[name='...']`, `css:...`, `href:...`) with open Shadow
DOM piercing, optional `nth` index, and `strict` single-match checking.

| Tool | Arguments & Defaults | Behavior |
|---|---|---|
| `open` | `url` (required), `new_tab` (default `true`), `name`, `profile` (`"isolated"` or omit for Main), `task_id`, `profile_mode` (`ephemeral` \| `persistent` \| `clone_space`), `source_space_id` | Opens a URL in the agent's Space (creating a unified Space in the existing Orbit window on first call, or attaching to a persistent `task_id`, using the user's Main profile by default or isolated/cloned profile modes). Returns the tab id. |
| `tabs` | *(none)* | Lists the agent window's tabs: id, title, URL, loading state, and active flag. |
| `navigate` | `tab`, `url` or `action` (`back` \| `forward` \| `reload`) | Navigates a tab or runs history/reload navigation. Returns the final URL. |
| `close_tab` | `tab` (required) | Closes a tab in the agent window and evicts its page state. |
| `snapshot` | `tab`, `interactive` (default `true`), `selector`, `scope` (`viewport` \| `full` \| `subtree`, default `"viewport"`), `root` (ref for `"subtree"`), `diff` (default `false`) | Returns the page's element tree with action refs (`- button "Sign in" [ref=e34]`). `diff=true` returns only added/removed lines vs the previous snapshot of that tab. |
| `read` | `tab` | Returns the page's visible text for reading. |
| `click` | `tab`, `ref` or `locator`, `nth`, `strict` (default `false`), `double` (default `false`), `button` (`left` \| `right` \| `middle`, default `"left"`), `force` (default `false`), `then_snapshot` (default `false`) | Clicks an element identified by `ref` or semantic `locator` (piercing open Shadow DOM). Checks occlusion unless `force=true`, and returns inline `receipt.popups` / `receipt.dialog` when triggered. |
| `type` | `tab`, `ref` or `locator`, `nth`, `strict` (default `false`), `text` (required), `clear` (default `false`), `submit` (default `false`), `then_snapshot` (default `false`) | Types text into an element identified by `ref` or `locator` (including `contenteditable` editors), or into the focused element if neither is given. |
| `press` | `tab`, `key` (required), `action` (`press` \| `down` \| `up`, default `"press"`), `modifiers` (`shift`, `control`, `alt`), `then_snapshot` (default `false`) | Dispatches a key press, key hold (`down`/`up`), or combo string (e.g. `Shift+ArrowDown`, `Control+a`, `ControlOrMeta+a`) to the page (Command/Meta browser shortcuts remain blocked). |
| `scroll` | `tab`, `ref`, `direction` (`up` \| `down` \| `left` \| `right`), `amount` (default `600` px), `then_snapshot` (default `false`) | Scrolls an element into view (`ref` alone), scrolls the viewport (`direction` alone), or scrolls inside a scrollable container when both `ref` and `direction` are passed. |
| `select` | `tab`, `ref` or `locator`, `nth`, `strict` (default `false`), `values` (required array), `then_snapshot` (default `false`) | Selects options in a `<select>` element identified by `ref` or `locator`, by value or label. |
| `hover` | `tab`, `ref` or `locator`, `nth`, `strict` (default `false`) | Moves the pointer over an element identified by `ref` or `locator` (e.g. for hover menus). |
| `upload` | `tab`, `ref` (optional), `files` (required array of absolute paths, or `[]` to clear), `then_snapshot` (default `false`) | Attaches local files to a `<input type="file">` element (`ref`) or supplies files to the last intercepted file chooser dialog when `ref` is omitted. |
| `downloads` | `limit` (`1`–`200`, default `20`), `active_only` (default `false`) | Lists recent or active downloads tracked by Orbit (key, filename, state, path, bytes). |
| `wait_for_download` | `tab`, `save_as`, `timeout_ms` (`100`–`110000`, default `30000`), `since_key` | Waits for the next download triggered from `tab` to finish, optionally overriding its destination file or directory via `save_as` (works for `Content-Disposition`, `blob:`, and POST downloads). |
| `mouse` | `tab`, `action` (`click` \| `move` \| `down` \| `up` \| `wheel`, required), `x` (required), `y` (required), `button` (`left` \| `right` \| `middle`, default `"left"`), `double` (default `false`), `delta_x` (default `0`), `delta_y` (default `0`), `modifiers` (`shift`, `control`, `alt`), `then_snapshot` (default `false`) | Dispatches coordinate-level mouse events for Canvas, WebGL, SVG, maps, and custom pointer widgets. |
| `drag_and_drop` | `tab`, `source_ref` or `source_x`/`source_y`, `target_ref` or `target_x`/`target_y`, `steps` (`1`–`50`, default `10`), `then_snapshot` (default `false`) | Performs a smooth multi-step pointer drag from a source element or coordinate to a target element or coordinate. |
| `wait` | `tab`, `for` (`load` \| `text` \| `url` \| `selector` \| `networkidle` \| `function`, required), `value`, `state` (`attached` \| `visible` \| `hidden` \| `detached`, for `selector`), `arg` (for `function`), `timeout_ms` (`0`–`60000`, default `10000`) | Waits for page load, text, URL, CSS selector visibility/attachment state, network idle, or a JS predicate (`waitForFunction`) returning truthy, and answers `{ happened, value }`. |
| `screenshot` | `tab`, `ref`, `full_page` (default `false`), `format` (`jpeg` \| `png`, default `"jpeg"`), `quality` (`1`–`100`, default `80`), `scale` (`css` \| `device`, default `"css"`), `path` | Captures the viewport, an element, or the full page as MCP image content (and optionally saves to `path`). |
| `batch` | `steps` (required array of `{tool, args}`), `stop_on_error` (default `true`), `then_snapshot` (default `false`) | Executes multiple tool calls in a single round trip. |
| `eval` | `tab`, `expression` (required), `timeout_ms` (`100`–`60000`, default `10000`) | Evaluates a JavaScript expression in the page and returns its JSON result. |
| `fetch` | `tab`, `url` (required), `method` (default `"GET"`), `headers`, `body`, `save_as` | Performs a `fetch` from the page's context using its cookies/session, optionally saving the body to `save_as`. |
| `console` | `tab`, `clear` (default `false`), `limit` (`1`–`200`, default `50`) | Returns recent console messages from the page. |
| `network` | `tab`, `action` (`list` \| `body` \| `har` \| `block` \| `mock` \| `clear_rules`, default `"list"`), `clear` (default `false`), `limit` (`1`–`200`, default `50`), `request_id`, `save_as`, `urls`, `rules` | Inspects network requests (with headers & POST data), fetches response bodies (`body`), exports HAR 1.2 (`har`), blocks URL patterns (`block`), mocks HTTP responses (`mock`), or clears interception rules (`clear_rules`). |
| `dialog` | `tab`, `accept` (default `true`), `prompt_text` | Accepts or dismisses a JavaScript `alert`, `confirm`, or `prompt` dialog. |
| `paste` | `tab`, `text` (required), `html` | Pastes plain text (and optional HTML) into the focused element via the clipboard. |
| `spaces` | *(none)* | Lists the user's spaces accessible to agents (`allowed` or `ask`) and the space the agent window is currently in. |
| `switch_space` | `space` (required), `reason` (required) | Moves the agent window into a space. For `ask` spaces, waits without timeout for the user's prompt response. Refused on borrowed (`take_over`) windows. |
| `take_over` | `reason` (required), `space` | Claims an existing non-private user Space (native `NSView`) respecting Settings › Agents access levels so the agent can inspect and act on its open tabs, with user tabs protected via `TabOrigin`. For `ask` spaces, waits without timeout for the user's prompt response. |
| `hand_off` | `reason` (required), `non_blocking` (default `false`) | Prompts the user to take over the Space (e.g. for login, 2FA, or CAPTCHA). Set `non_blocking: true` to return immediately without blocking for control. |
| `wait_for_control` | `timeout_ms` (`1000`–`600000`, default `300000`) | Waits without MCP client timeout until the user hands control back to the agent. |
| `script` | `code` (required), `session`, `reset` (default `false`), `timeout_ms` (`100`–`600000`, default `60000`) | Runs programmable JavaScript (`await`, loops, `Promise.all`, `orbit.*`, `Page`, `findRef`, `sleep`, `fs`) in the embedded QuickJS-NG runtime, optionally persisting state across calls in a named `session`. |
| `cdp` | `tab`, `method` (required), `params` | Controlled raw Chrome DevTools Protocol escape hatch for page-scoped domains (blocks destructive browser/target commands such as `Browser.close`). |
| `cookies` | `tab`, `action` (`get` \| `set` \| `delete` \| `clear` \| `export_state` \| `import_state`, required), `urls`, `cookies`, `name`, `url`, `domain`, `path`, `state` | Reads/writes/deletes/clears cookies (including `HttpOnly`) and exports/imports `storageState` (`cookies` + origin `localStorage`). |
| `pdf` | `tab`, `path` (required), `landscape` (default `false`), `print_background` (default `false`), `scale` (`0.1`–`2.0`, default `1.0`) | Renders the tab to a PDF file at `path`. |
| `set_audio_muted` | `tab`, `muted` (required boolean) | Mutes or unmutes audio playback for a tab. |
| `task` | `action` (`list` \| `create` \| `claim` \| `detach` \| `close`, required), `task_id`, `label`, `keep` (`"all"` or array of tab ids) | Manages persistent cross-turn `TaskSpace` lifecycles across stateless or reconnecting agent sessions. |
| `release` | `summary`, `keep` (`"all"` or array of tab ids, default `[]`), `close` (default `true`, legacy) | Marks the agent's task finished with an optional user-facing summary. Default (`keep` omitted or `[]`) closes agent-opened tabs and auto-destroys the Space when no user tabs remain; `keep: ["t4"]` or `keep: "all"` retains those tabs and smoothly hands the Space to the user as a permanent Space. On a taken-over Space, always detaches without closing user tabs. |

**Server instructions.** `orbit mcp` sends `tools::INSTRUCTIONS` on `initialize`
describing the snapshot/ref loop, `script` and `batch` workflows, space
switching, `take_over`, `hand_off` / `wait_for_control`, and `paused` / `stopped` handling.

## Decisions

Settled:

- Agents can move between spaces at the level configured in Settings › Agents;
  whose sign-ins an agent uses follows from the active space.
- At most one agent per window; each agent gets its own window and cursor color.
- It must always be obvious when an agent is working.
- `cli.sock` (`orbit import`) stays strictly separated from `agent.sock` (MCP).
