# Agents: Sedna as an MCP server

[Documentation index](README.md) · [CLI setup](../README.md#for-agents) ·
[MCP tools](#the-44-mcp-tools) · [Verification](development.md#testing-and-typechecking)

External agents such as Claude Code, Codex and Cursor can drive Sedna over
MCP or the `sedna` CLI.

The rule it follows: **Sedna has no AI in it.** No model, no chat, no API key,
nothing that calls an AI service. It offers a local interface, and shows plainly
when an agent is connected. Its switch is under **Settings › Experimental › Let agents
use Sedna** (`agents: true` by default, so `agent.sock` listens out of the box,
and can be toggled off in Settings).

## What is built

- **The `sedna` CLI & MCP server** (`crates/orbit-agent/`):
  - `sedna mcp [--full | --micro]`: MCP server over stdio (`initialize`, `tools/list`,
    `tools/call`, `ping`, `notifications/cancelled` with end-to-end
    cancellation propagation into `agent.sock` and QuickJS-NG scripts). By
    default it lists the 3-tool Script-First surface (Slim: `script`, `hand_off`,
    `wait_for_control`; `--slim` is still
    accepted) with server instructions; `--full` lists all 44 tools, and
    `--micro` lists only `script`. In all modes, `return orbit.help("guide")`
    in a script gives the connected build's workflow and examples.
    `return orbit.help("topics")` lists the SDK reference topics. Every
    mode accepts all 44 tools in `tools/call` and `script`. On the agent-task
    benchmark the full list cost about 12k tokens a turn against 3.5k for Slim;
  - `sedna run [-e <code> | <file>] [--session <id>] [--reset] [--timeout-ms <ms>] [--json]`:
    runs programmable JavaScript workflows in the embedded QuickJS-NG
    (`rquickjs`) runtime. `SEDNA_SESSION` stands in for `--session` when it is
    not given. A run that returns and logs nothing, or that opened a tab
    without a session and without `release`, ends with a note on stderr
    saying so;
  - `sedna session <list | close <id>>` manages persistent script sessions.
    The CLI host and QuickJS session both default to 15 minutes of idle time.
    A successful close lets you reuse the name immediately. Stderr goes to
    `<session-socket>.log` with mode `0600`.
  - `sedna call <tool> [json]` and `sedna tools`: single-shot tool calls and
    tool listing;
  - `sedna install-cli [--path <dest>] [--uninstall] [--json]`: symlinks
    `sedna` into `/usr/local/bin` or `~/.local/bin` (also exposed in
    Settings › Agents);
  - `sedna setup-mcp [--client <name>] [--command <path>] [--slim | --micro | --full] [--dry-run] [--uninstall] [--json]`:
    auto-detects and configures Claude Code, Cursor, Antigravity, Codex, Gemini
    CLI, and Windsurf with `.bak` backups (defaults to `["mcp", "--slim"]`; pass
    `--micro` for 1-tool Code Mode or `--full` for all 44 tools);
  - `sedna audit [--tail N] [--since <dur|iso|ms>] [--tool <name>] [--path <file>] [--json]`:
    inspects `<profile>/agent-audit.jsonl` (`0600`, size-rotated, redacted);
  - `sedna skill [--json]` and `sedna install-skill [--dir <path>] [--client <claude|agents|codex|gemini|antigravity|all>] [--uninstall] [--json]`:
    prints or installs the built-in `sedna-browser` guide. Its metadata and
    `sedna skill --json` include `prompt_revision`. Compare it with the Sedna
    guide ID in the Slim or Full server instructions, or the Micro script
    description. The guide can change within a single app version.
    `sedna doctor` warns when a copy in a standard client directory differs
    from the invoking CLI. It leaves local files untouched. To refresh a
    client, review any local edits, use the MCP executable to run
    `sedna install-skill --client <name>`, then reconnect MCP and reload the Skill.
  - quiet macOS cold-start (`crates/orbit-agent/src/client.rs`): when the default
    `agent.sock` is unreachable, `sedna` silently launches `Sedna.app`
    in the background (`/usr/bin/open -g -j -a <app> --args --background`,
    opt-out via `SEDNA_NO_AUTO_LAUNCH=1`) and waits up to 10s for readiness;
  - `sedna context [--profile <p>] [--domain <d>] [--limit N] [--json]`:
    discovers active Spaces, profiles, and logged-in cookie domains without
    exposing cookie values;
  - `sedna collect <url...> [--mode auto|page|apis|fetch] [--profile <p>] [--auth detect|handoff] [--webhook <url>] [--webhook-header K:V] [--webhook-secret <s>] [--json]`:
    collects authenticated page/API data and optionally delivers an
    HMAC-SHA256-signed JSON webhook (`X-Sedna-Signature-256: sha256=<hex>`)
    with bounded retries on 5xx/transport errors;
  - `sedna auth <list | status | login | fill>`: profile-scoped Vault Broker
    CLI for zero-plaintext credential handle listing and atomic CDP blind-fill;
  - `sedna watch <url> [--selector <css> | --text <t> | --network <pat>] [--interval-ms N] [--once] [--webhook <url>] [--webhook-secret <s>] [--json]`:
    polls a URL for a matching condition and optionally emits a signed webhook;
  - `sedna skill <init|save|list|run|poll|rm>` (local recipes in `~/.sedna/skills/` or `SEDNA_SKILLS_DIR`, `0700` dir / `0600` files):
    - `sedna skill init <name> --kind <general|login|poll|api> [--domain <d>] [--url <u>] [--credential <id>] [--json]`: scaffolds a zero-plaintext recipe from a starter template;
    - `sedna skill save <name> [-e <code> | <file>] [--kind <general|login|poll|api>] [--domains <d1,d2>] [--json]`: saves a QuickJS recipe and enforces the zero-plaintext secret guard (`check_no_plaintext_secrets`, rejecting inline password/TOTP literals so logins use `p.auth.*` handles);
    - `sedna skill poll <name> [--interval-ms N] [--once] [--emit-initial] [--params <json>] [--state-file <path>] [--webhook <url>] [--webhook-secret <s>] [--json]`: runs a recipe in a persistent QuickJS session, computes SHA-256 diffs across runs (`--state-file`), and delivers an HMAC-SHA256-signed webhook on change;
    - `⌘L` command bar discovery: typing `skill` or `recipe` (or matching the active host) surfaces saved local recipes for one-key execution;
  - `sedna doctor [--json]` and `sedna status [--json]`: checks CLI/PATH,
    `cli.sock` `status` RPC, `agent.sock` `0600` permissions, active script
    sessions, and MCP client configs;
  - `sedna import list` / `sedna import --browser <name> [...]`: multi-browser
    profile and cookie/bookmark/history/extension import over a separate
    `cli.sock`;
  - socket security (`crates/orbit-agent/src/socket.rs`): private folder
    ownership check, `0600` permissions, `flock` single-owner lock, and
    `getpeereid` same-UID verification;
  - bundled by `xtask` into `Contents/MacOS/sedna`, signed with the app, with
    dSYM preserved.
- **In Sedna** (`app/src/agent/` and `app/src/browser/agent.rs`):
  - the `agents` setting (`true` by default, local-only across sync via
    `keep_experimental`) that starts and stops `agent.sock`;
  - unrestricted Space access by default: all Spaces (including private windows)
    are open to agents without `No access` or `Ask` gates;
  - a security mode under Settings › Experimental (`agent_security_mode`,
    local-only): `unrestricted` by default, which applies no policy;
    `balanced` refuses blocked domains (built-in list plus
    `agent_blocked_domains`), asks the person in the agent
    island before state-changing actions on sensitive sites (built-in list plus
    `agent_confirm_domains`), keeps private windows closed unless
    `agent_allow_private_windows`, and filters secrets out of agent output;
    `strict` also asks before every action that changes a page. Every call is still written to
    `agent-audit.jsonl`, now with the caller's PID and executable;
  - unified **Space model** (`SpaceOwnership`, `TabOrigin`) and persistent
    **TaskSpaces** (`task`): one Space type shared by the user and agents.
    `switch_space` and `open({ space })` attach to an existing Space. A first
    `open` without a target creates a Space inside the existing `BrowserWindow`
    (using the user's Main profile by default, or
    per-session isolated profiles via `profile: "ephemeral"` / `"isolated"` /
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
    no user tabs remain (leaving zero residue in `ui-preferences.json` /
    `session.json`); passing `keep: ["t4"]` or `keep: "all"` (with optional
    `name` and `present: "notify" | "switch" | "silent"`, defaulting to
    `"notify"`) retains those tabs and delivers the Space to the user as a
    permanent `user` Space (marking a subtle unread indicator under `"notify"`
    that clears when entering the Space; delivered Spaces follow normal user
    Space sleep and are never auto-destroyed). Disconnecting or disabling
    Agents cleans up only undelivered temporary Spaces; when no normal Sedna
    window is open, Sedna opens a quiet background normal `BrowserWindow`
    (`WindowStart::quiet_home()`) so delivered Spaces retain full sidebar
    controls;
  - live agent UI: a subtle indicator on the **Spaces Overview** toolbar button
    when agents are active, Spaces Overview cards showing Space ownership and
    active agent status, ambient aurora border, animated per-agent cursor, and
    bottom dock with **Take Over** / **Resume Agent** plus one-click
    Space close;
  - Settings › Agents tab: copyable MCP setup commands (`claude mcp add`,
    Codex, generic `mcpServers` JSON), CLI install controls, and Space status;
  - `switch_space` and `take_over` to enter or claim any existing user Space
    (including private windows), auto-detaching any prior workspace without
    closing user tabs, with `close_tab` able to close any tab in the active
    Space and non-closing `release` detach;
  - `hand_off` transfers control to the user. Only `wait_for_control` waits.
  - [Space hibernation](../app/src/browser/idle.rs) applies only to background
    TaskSpaces. Set **Settings › Tabs › Put an agent's Space to sleep after**
    (`space_sleep_minutes`, 5/10/15/30/60, default 10, `null` = off).
    The most recently viewed tab must have been idle for that interval.
    A connected, working agent must also have been quiet for the full interval.
    User Spaces, including delivered results, use per-tab sleep timers.
    A Space the person has taken over, or with a call under way, stays awake, as does any
    tab whose call holds its action lock or whose DevTools session holds state
    a reload would lose (`network` `mock`/`block` rules, a pending file chooser
    or JavaScript dialog, or state set via raw `cdp` such as `Fetch.enable`,
    `Emulation.*`, `*.set*`/`*.add*`). The next call that reaches a slept tab
    reloads it and its result says so once: the text gains a note and
    `receipt.woke_from_sleep` lists the tab ids (e.g. `["t4"]`). Refs and
    in-page JavaScript state from before are gone; take a new `snapshot`.
- **In `crates/gpui-cef/`**:
  - per-tab in-process `DevToolsFfi` transport (`devtools_ffi.rs`) and
    `devtools_router.rs`;
  - CEF Renderer shared-memory IPC `RendererBridge` (`renderer_bridge.rs`);
  - zero-copy OSR `IOSurface` screenshot capture (`capture.rs`), with automatic
    CDP `Page.captureScreenshot` fallback for native `NSView` windows.

### Trying it in a dev build

Follow [Build and run](development.md#build-and-run) to start Sedna with
`just run`. Check **Settings › Experimental › Let agents use Sedna**.
From the repository root in another terminal, use the CLI in that bundle
to list Spaces, read a page and release the temporary Space.

```sh
cli="target/bundle/orbit-browser.app/Contents/MacOS/sedna"
"$cli" call spaces
"$cli" run -e '
  const page = await orbit.open("https://example.com")
  try { return await page.snapshot() } finally { await orbit.release() }
'
```

For MCP, configure the client to run this same executable with the `mcp`
argument. Use `just verify --list` to see the available checks. See
[Browser and agent checks](development.md#browser-and-agent-checks-on-macos)
for isolated tests, selectors and optional leak and sleep checks.

## What the person sees

- **Settings › Agents** (shown while **Settings › Experimental › Let agents use Sedna**
  is on, which it is by default) provides:
  - the MCP setup snippet (e.g.
    `claude mcp add sedna -- "/Applications/Sedna.app/Contents/MacOS/sedna" mcp --slim`,
    or `--full` for all 44 tools) with a copy button;
  - **Run agents silently in the background** (`agents_quiet`, on by default):
    never switches your active Space or tab, raises windows, or steals focus
    while an agent works; instead, Sedna highlights the amber toolbar indicator
    when an agent needs you (e.g., on `hand_off`) and keeps fallback standalone
    agent windows offscreen;
  - Space status: all Spaces (including private windows) are **Allowed** to
    agents by default.
- **Background launch (`--background`).** Launching Sedna with `--background`
  starts the app behind the current frontmost window without stealing focus.
- **Unified Spaces (`SpaceOwnership` & `TabOrigin`).** Sedna has one Space
  model shared by you and agents — there is no separate "Agent Space" type:
  - On the first `open` without a target, Sedna creates a Space in your existing
    Sedna window, named from the optional `name` argument (or the first page's
    host). By default it uses your **Main** profile so the agent can work with
    your existing sessions, or the agent can pass `profile: "ephemeral"` or
    `"isolated"` for a clean, logged-out profile.
  - Each Space tracks its `SpaceOwnership` (user-owned vs. agent-created or
    agent-claimed) and each tab tracks its `TabOrigin` (user-opened vs.
    agent-opened).
  - Entering any of your existing Spaces via `switch_space` or `open({ space })`
    attaches directly to that Space and opens tabs there without creating a
    duplicate domain-named space, using that Space's profile and sign-ins
    (auto-detaching any prior workspace without closing user tabs;
    `sedna call open '{"url":"...","space":"..."}'` preserves the tab in that
    Space on exit).
- **Spaces Overview indicator & live Space UI.** When one or more agents are
  active, the **Spaces Overview** toolbar button shows a subtle indicator so
  you can see agent activity without chrome clutter. Switching into an active
  Space reveals the ambient aurora border, animated per-agent cursor (one of six
  per-agent colors), and bottom dock. While the agent owns the Space, clicks and
  keys on the page prompt "Take over to use this space".
- **Taking over an existing Space (`take_over`).** Instead of creating a new
  Space, an agent can call `take_over` to claim any of your existing Spaces
  (including private windows) in a browser window (native `NSView`) and work
  directly on its open tabs, signed in as you are. While attached:
  - the Space shows the agent border/controls so it is always obvious an agent
    is active, and you can pause (**Take over** / `Esc`) or stop it at any time;
  - `switch_space` and `take_over` auto-detach any prior workspace without
    closing user tabs;
  - `close_tab` can close any tab in the active Space;
  - `release` (and disconnect) cleanly detaches the agent without closing your
    Space or your user tabs.
- **Take Over / Resume Agent and selective `release({ keep })`.** Clicking
  **Take Over** or pressing `Esc` pauses the agent. Calls return `paused` until
  you click **Resume Agent** (交回 Agent). For a blocking login, 2FA challenge,
  CAPTCHA or payment, the agent calls `hand_off`, explains what to complete
  and leaves the Space open. Complete the step, click **Resume Agent** and
  reply. The agent should take a fresh snapshot before continuing.
  Closing the Space permanently stops the agent (`stopped`). When an
  agent finishes and calls `release`:
  - with `keep` omitted or `[]` (the default), Sedna closes agent-opened tabs
    and automatically destroys the Space if no user tabs remain;
  - with `keep: ["t4"]` or `keep: "all"` (plus optional `name` and
    `present: "notify" | "switch" | "silent"`, default `"notify"`), Sedna
    retains those result tabs and delivers the Space to you as a permanent user
    Space (with a subtle unread badge under `"notify"` until you open it;
    delivered Spaces sleep when idle rather than auto-destroying).

## Architecture

```
MCP Client (Claude Code / Codex / Cursor)
  └── stdio (JSON-RPC) ──▶ sedna mcp ──┐
                                       ├── Unix socket (agent.sock) ──▶ Sedna (app/src/agent/)
CLI Script (`sedna run` / `session`)   │                                  ├─ Unified Spaces (SpaceOwnership, TabOrigin, BrowserWindow)
  └── QuickJS-NG (rquickjs) ───────────┘                                  ├─ RendererBridge (CEF SHM + agent_renderer.js + dirty_epoch)
                                                                          ├─ DevToolsFfi (per-tab BrowserHost FFI)
CLI Import (`sedna import`)                                               └─ capture.rs (OSR IOSurface readback)
  └── Unix socket (cli.sock) ─────────▶ Sedna (app/src/cli.rs)
```

### Socket boundary (`agent.sock` vs `cli.sock`)

- **`agent.sock`** (`app/src/agent/server.rs`, `crates/orbit-agent/src/socket.rs`):
  Created under `<profile>/agent.sock` (or the user's cache folder as
  `orbit-agent-<hash>.sock` when the profile path would exceed macOS's 103-byte
  `sockaddr_un` limit, via `protocol::socket_for_profile`). Active while
  **Settings › Experimental › Let agents use Sedna** is enabled (`true` by default).
  Enforces owner-only directory checks, `0600` socket permissions, `flock`
  single-instance lock, and `getpeereid` same-UID peer verification.
  A session can switch its active Space.
- **`cli.sock`** (`app/src/cli.rs`, `protocol::cli_socket_for_profile`):
  This local control socket stays available when Agents is off. It uses the
  same `Listener` checks and serves `hello`, `status`, `import_list` and
  `import_run` for `sedna import` and `sedna status`. Development verification
  commands require a separate opt-in. MCP clients have no access to this socket
  through the tool interface.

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
- **Non-activating `agent_page_bg`** (`app/src/browser/agent.rs`,
  `app/src/agent/tools.rs`):
  Resolves target tabs by id without activating or switching the visible tab in
  the agent window, enabling concurrent multi-tab reads, snapshots, and actions
  without tab-switch contention.
- **Embedded QuickJS-NG (`rquickjs`) script engine**
  (`crates/orbit-agent/src/script/`):
  Compiles and runs JavaScript workflows in-process inside `sedna` (both via
  the MCP `script` tool and the `sedna run` / `sedna session` CLI commands).
  Exposes top-level `await`, `orbit.*` tool bindings, `Page` handles, `findRef`,
  `sleep`, and `fs`, with optional persistent named sessions (`SessionManager`
  in `runtime.rs` and background `session_host.rs` for CLI sessions).
  After a normal click, concurrent `read`, `snapshot` and `eval` calls share
  the pending wait for that tab, including calls through different Page handles
  in the same script session. Other tabs can run independently. If an action
  has a known result, wait for that specific text or selector and check
  `happened` before reading. `settle: false` and fast clicks skip automatic
  waiting. A shared wait does not freeze subsequent DOM updates.
  The `script` tool's description is built from `script/sdk.d.ts`, a compact
  TypeScript declaration of that API; a unit test in `tools.rs` fails when it
  and `sdk.js` drift apart. Each run is evaluated under its own file name and
  records every Sedna call with the script line that made it, so a failure
  answers with its message, the line (`transform.rs` keeps line numbers), and
  the calls that completed, all bounded in size. A returned value longer than
  `MAX_RETURN_BYTES` (32 KB of JSON) comes back cut, as a string, with a note.
  Deterministic page-structure and delta helpers are built into the SDK:
  `p.describe()` returns `{ url, title, headings, jsonLdTypes, forms, collections, alerts, dialogs, actions }`
  (with no heuristic page-type guessing); `p.collections(opts?)` parses
  `{ tables, pagination, jsonLd }` (default `maxRows = 50`); `p.changes()`
  diffs the page against the previous baseline (`url`, `alerts`, `errors`,
  `cleared_errors`, `enabled`, `disabled`, `appeared_buttons`,
  `appeared_options`, `dialogs_opened`, `dialogs_closed`, `active_tab`,
  `headings`); and `p.click(t, { changes: true })` attaches that delta to the
  click result without adding extra evals to default `p.click(t)`.

### Runtime boundaries & capabilities (enforced in Sedna)

All checks run inside Sedna (`app/src/agent/tools.rs`, `app/src/agent/mod.rs`),
never trusting external clients over the socket:

- **Every call & after every wait:** verifies the agent is connected and its
  Space is open and not paused.
- **Unrestricted Space access:** all Spaces (including private windows) are open
  to agents by default without `No access` or `Ask` gates.
- **Fail closed on disconnect:** disconnecting, closing the window, or turning
  off Agents invalidates the agent's token, checked again on the background
  thread right before dispatching page input.
- **Unrestricted URLs, paths, shortcuts, tabs, and CDP:**
  - `open` and `navigate` accept any URL scheme.
  - `screenshot.path`, `fetch.save_as`, and `pdf.path` allow any writable path.
  - `press` forwards all key combos (including Command/Meta and Control shortcuts).
  - `close_tab` can close any tab in the active Space.
  - `cdp` accepts any well-formed `Domain.method` command.
- **Secret redaction in snapshots:** password fields and credit-card/OTP
  autocomplete fields have their values omitted from `snapshot` output (note:
  `screenshot` captures pixels as rendered).
- **Optional per-session profile isolation:** isolated agent sessions
  (`profile: "ephemeral"` / `"isolated"` or `profile_mode: "ephemeral"`) get
  clean, non-overlapping storage so cookies and `localStorage` never bleed
  between independent clients; `profile_mode: "clone_space"` can clone a
  `source_space_id` into a throwaway profile.
- **Import isolation:** browser and settings imports never target an agent or
  private window.
- **Opt-in guardrails:** an agent may scope itself with `allowed_domains` and
  `read_only` on `open`; see below. Without them nothing above changes.

### Opt-in guardrails: `allowed_domains` and `read_only`

Agents drive the person's real, signed-in browser, so a page that injects
instructions could steer an agent somewhere harmful. An agent (or whoever
configures it) can scope itself by passing either option to `open`:

```json
{ "url": "https://docs.example.com", "allowed_domains": ["example.com"], "read_only": true }
```

- **Sticky for the connection.** Once declared, the guardrails hold for every
  later call on that connection, whichever workspace it is in (including after
  `release`, `take_over`, `switch_space`, and `hand_off`), and are stored on a
  persistent `task_id` so whoever claims it later inherits them. A later `open`
  may repeat them or leave them out; asking for different ones is refused
  (`refused`). They end with the connection (and with the task).
- **`read_only: true`** refuses (`refused`) every call whose tool acts, decided
  by the `Effect` each tool carries in `crates/orbit-agent/src/tools.rs`:
  - *Refused:* `click`, `type`, `paste`, `select`, `press`, `mouse`,
    `drag_and_drop`, `upload`, `eval`, `fetch`, `cdp`, `dialog`, `close_tab`,
    `set_audio_muted`, `cookies` `set`/`delete`/`clear`/`import_state`,
    `network` `block`/`mock`/`clear_rules`, and `wait` `for: "function"`.
  - *Allowed:* `snapshot`, `read`, `screenshot`, `pdf`, `tabs`, `console`,
    `network` `list`/`body`/`har`, `cookies` `get`/`export_state`, `wait`
    (other than `function`), `downloads`, `wait_for_download`, `spaces`,
    `wait_for_control`, `scroll`, `hover`; navigation (`open`, `navigate`); and
    session management (`hand_off`, `release`, `task`, `take_over`,
    `switch_space`). `batch` steps and the `orbit.*` calls a `script` makes
    reach Sedna as ordinary calls and are judged one by one.
- **`allowed_domains: ["example.com", ...]`** allows each host and its
  subdomains (`example.com` allows `www.example.com`, not `notexample.com`).
  Entries may carry a scheme, port or path, which are ignored; a leading `*.`
  is accepted but not needed; give internationalized names in punycode.
  `about:blank` is always allowed; every other non-web address (`file:`,
  `data:`, `javascript:`, `sedna://`, `chrome://`, extension pages) is
  refused. Enforced at three points:
  1. `open`, `navigate` (`url`), `fetch` (absolute `url`) and `cdp`
     (`params.url`) are refused before anything happens, naming the host and
     the list.
  2. In the browser, each agent-opened tab in the agent's Space carries a
     navigation filter (`gpui_cef::Webview::set_navigation_filter`): a
     top-frame navigation to another host is cancelled whatever starts it (a
     click the agent made, a page script, a server redirect, back/forward),
     and so is a popup or Cmd-click to one; a popup that does open inherits
     the filter. The filter stands aside while the person has taken over or
     was handed the Space, and is removed when the Space is released.
  3. Any call that works in a tab (`snapshot`, `read`, `click`, ...) is refused
     while that tab shows a page outside the list, telling the agent to
     `navigate` back.
- **What is not enforced (limits):**
  - Frames inside a page (iframes) and what a page loads or sends
    (subresources, XHR/`fetch` from page scripts, WebSockets, form posts that
    stay in the frame) are not limited. `allowed_domains` limits where the
    agent's tabs go, not which hosts its pages talk to; use `read_only` to
    keep the agent from running script or typing into pages.
  - The person's own tabs in a Space the agent took over are not filtered in
    the browser (only point 3 applies to the agent's calls there), so a
    click the agent makes in such a tab can still leave the list once.
  - Tabs created other than by `open` or as a popup (for example a target
    created through `cdp`) are not filtered until the next call, and a
    fallback standalone agent window (no Sedna window open) gets points 1
    and 3 only.
  - A refused navigation is cancelled silently in the page; the agent sees
    the page stay where it was.
  - Guardrails are voluntary: an agent that never declares them is
    unrestricted, and a new connection starts unrestricted.

## The 44 MCP tools

MCP clients expose these as `mcp__sedna__<name>`. `tab` is optional on most
tools and defaults to the active tab in the agent's Space (tab ids look like
`t14`, as `open` and `tabs` return them). `then_snapshot` (default `false`) is supported on `click`, `type`,
`press`, `scroll`, `select`, `upload`, `mouse`, `drag_and_drop`, and `batch`
to return a fresh snapshot in the same round trip. `click`, `type`, `select`,
and `hover` accept either a snapshot `ref` or a direct semantic `locator`
(`text=...`, `role:button[name='...']`, `css:...`, `href:...`) with open Shadow
DOM piercing, optional `nth` index, and `strict` single-match checking (on by
default; pass `strict: false` to act on the first match).

| Tool | Arguments & Defaults | Behavior |
|---|---|---|
| `open` | `url` (required), `new_tab` (default `true`), `then_snapshot` / `then_read` (default `false`), `name`, `profile` (`"ephemeral"` / `"isolated"` or omit for Main), `space`, `task_id`, `profile_mode` (`ephemeral` \| `persistent` \| `clone_space`), `source_space_id`, `vault` (`none` \| `read_only`), `allowed_domains` (opt-in host allowlist), `read_only` (opt-in, default `false`) | Opens a URL (any scheme) in the agent's Space (creating a unified Space in the existing Sedna window on first call, attaching directly to an existing user Space via `space` without creating a duplicate domain-named space, or attaching to a persistent `task_id`, using the user's Main profile by default or isolated/cloned profile modes). `vault: "read_only"` enables read-only credential access on a `clone_space` without write-back. `sedna call open '{"url":"...","space":"..."}'` preserves the tab in that Space on exit. Returns the tab id, plus the page's snapshot or text when `then_snapshot` / `then_read` is set (saving a separate call). When `new_tab` is not given (and neither are `space`, `profile`, `profile_mode` or `task_id`), an address one of the agent's tabs already shows answers with that tab (`reused: true`) instead of opening a duplicate. `allowed_domains` / `read_only` declare [opt-in guardrails](#opt-in-guardrails-allowed_domains-and-read_only). |
| `tabs` | *(none)* | Lists the agent window's tabs: id, title, URL, loading state, and active flag. |
| `navigate` | `tab`, `url` or `action` (`back` \| `forward` \| `reload`) | Navigates a tab (any URL scheme) or runs history/reload navigation. Returns the final URL. |
| `close_tab` | `tab` (required) | Closes any tab in the active Space and evicts its page state. |
| `snapshot` | `tab`, `interactive` (default `true`), `selector`, `scope` (`viewport` \| `full` \| `subtree`, default `"viewport"`), `root` (ref for `"subtree"`), `diff` (default `false`) | Returns the page's element tree with action refs (`- button "Sign in" [ref=e34]`). `diff=true` returns only added/removed lines vs the previous snapshot of that tab. |
| `read` | `tab` | Returns the page's visible text for reading. |
| `click` | `tab`, `ref` or `locator`, `nth`, `strict` (default `true`), `double` (default `false`), `button` (`left` \| `right` \| `middle`, default `"left"`), `force` (default `false`), `mode` (`auto` \| `trusted` \| `fast`, default `"auto"`), `then_snapshot` (default `false`) | Clicks an element identified by `ref` or semantic `locator` (piercing open Shadow DOM). Checks occlusion unless `force=true`, and returns inline `receipt.popups` / `receipt.dialog` when triggered. |
| `type` | `tab`, `ref` or `locator`, `nth`, `strict` (default `true`), `text` (required), `clear` (default `false`), `submit` (default `false`), `mode` (`auto` \| `trusted` \| `fast`, default `"auto"`), `then_snapshot` (default `false`) | Types text into an element identified by `ref` or `locator` (including `contenteditable` editors), or into the focused element if neither is given. |
| `press` | `tab`, `key` (required), `action` (`press` \| `down` \| `up`, default `"press"`), `modifiers` (`shift`, `control`, `alt`, `meta`), `then_snapshot` (default `false`) | Dispatches a key press, key hold (`down`/`up`), or combo string (e.g. `Shift+ArrowDown`, `Control+a`, `Meta+z`, `ControlOrMeta+a`) to the page, forwarding all key combos. `ControlOrMeta` means Command on macOS; editing shortcuts (`Meta+a`, `Meta+z`, `Meta+c`, `Alt+ArrowLeft`, ...) carry macOS editing commands so they act on the focused field. |
| `scroll` | `tab`, `ref`, `direction` (`up` \| `down` \| `left` \| `right`), `amount` (default `600` px), `then_snapshot` (default `false`) | Scrolls an element into view (`ref` alone), scrolls the viewport (`direction` alone), or scrolls inside a scrollable container when both `ref` and `direction` are passed. |
| `select` | `tab`, `ref` or `locator`, `nth`, `strict` (default `true`), `values` (required array), `then_snapshot` (default `false`) | Selects options in a `<select>` element identified by `ref` or `locator`, by value or label. |
| `hover` | `tab`, `ref` or `locator`, `nth`, `strict` (default `true`) | Moves the pointer over an element identified by `ref` or `locator` (e.g. for hover menus). |
| `upload` | `tab`, `ref` (optional), `files` (required array of absolute paths, or `[]` to clear), `then_snapshot` (default `false`) | Attaches local files to a `<input type="file">` element (`ref`) or supplies files to the last intercepted file chooser dialog when `ref` is omitted. |
| `downloads` | `action` (`list` \| `pause` \| `resume` \| `cancel` \| `reveal` \| `forget`, default `"list"`), `id`, `limit` (`1`–`200`, default `20`), `active_only` (default `false`) | Lists recent or active downloads tracked by Sedna (id/key, filename, state, path, bytes) or controls a download by `id`. |
| `wait_for_download` | `tab`, `save_as`, `timeout_ms` (`100`–`110000`, default `30000`), `since_key` | Waits for the next download triggered from `tab` to finish, optionally overriding its destination file or directory via `save_as` (works for `Content-Disposition`, `blob:`, and POST downloads). |
| `mouse` | `tab`, `action` (`click` \| `move` \| `down` \| `up` \| `wheel`, required), `x` (required), `y` (required), `button` (`left` \| `right` \| `middle`, default `"left"`), `double` (default `false`), `delta_x` (default `0`), `delta_y` (default `0`), `modifiers` (`shift`, `control`, `alt`), `then_snapshot` (default `false`) | Dispatches coordinate-level mouse events for Canvas, WebGL, SVG, maps, and custom pointer widgets. |
| `drag_and_drop` | `tab`, `source_ref` or `source_x`/`source_y`, `target_ref` or `target_x`/`target_y`, `steps` (`1`–`50`, default `10`), `then_snapshot` (default `false`) | Performs a smooth multi-step pointer drag from a source element or coordinate to a target element or coordinate. |
| `wait` | `tab`, `for` (`load` \| `text` \| `url` \| `selector` \| `networkidle` \| `function` \| `watch`, required), `value`, `state` (`attached` \| `visible` \| `hidden` \| `detached`, for `selector`), `arg` (for `function`), `conditions` (array of conditions to race for `watch`), `timeout_ms` (`0`–`60000`, default `10000`) | Waits for page load, text, URL, CSS selector visibility/attachment state, network idle, a JS predicate (`waitForFunction`), or the first matching condition in `conditions` (`watch`), and answers `{ happened, value }`. |
| `screenshot` | `tab`, `ref`, `full_page` (default `false`), `format` (`jpeg` \| `png`, default `"jpeg"`), `quality` (`1`–`100`, default `80`), `scale` (`css` \| `device`, default `"css"`), `path` | Captures the viewport, an element, or the full page as MCP image content (and optionally saves to `path`). |
| `batch` | `steps` (required array of `{tool, args}`), `stop_on_error` (default `true`), `mode` (`auto` \| `trusted` \| `fast`, default `"auto"`), `then_snapshot` (default `false`) | Executes multiple tool calls in a single round trip. |
| `eval` | `tab`, `expression` (required), `timeout_ms` (`100`–`60000`, default `10000`) | Evaluates a JavaScript expression in the page and returns its JSON result. |
| `fetch` | `tab`, `url`, `method` (default `"GET"`), `headers`, `body`, `save_as`, `requests` (batch array `[{url, method?, headers?, body?}]`), `concurrency` (`1`–`16`, default `6`) | Performs a single `fetch` or concurrent `requests` batch from the page's context using its cookies/session, optionally saving the body to `save_as`. |
| `console` | `tab`, `clear` (default `false`), `limit` (`1`–`200`, default `50`) | Returns recent console messages from the page. |
| `network` | `tab`, `action` (`list` \| `body` \| `har` \| `apis` \| `block` \| `mock` \| `clear_rules`, default `"list"`), `clear` (default `false`), `limit` (`1`–`200`, default `50`), `filter` (for `apis`), `request_id`, `save_as`, `urls`, `rules` | Inspects network requests (with headers & POST data), fetches response bodies (`body`), exports HAR 1.2 (`har`), discovers API endpoints (`apis`), blocks URL patterns (`block`), mocks HTTP responses (`mock`), or clears interception rules (`clear_rules`). |
| `dialog` | `tab`, `accept` (default `true`), `prompt_text` | Accepts or dismisses a JavaScript `alert`, `confirm`, or `prompt` dialog. |
| `paste` | `tab`, `text` (required), `html` | Pastes plain text (and optional HTML) into the focused element via the clipboard. |
| `spaces` | *(none)* | Lists all of the user's spaces (including private windows), all open to agents by default, and which space the agent window is currently in. |
| `switch_space` | `space` (required), `reason` (required) | Attaches directly to an existing user Space (including private windows) without creating a duplicate temporary space, or switches to the isolated `"Agents"` space, auto-detaching any prior workspace without closing user tabs. |
| `take_over` | `reason` (required), `space` | Claims any existing user Space (including private windows, native `NSView`) so the agent can inspect and act on its open tabs, auto-detaching any prior workspace without closing user tabs. |
| `hand_off` | `reason` (required), `non_blocking` (default `false`), `kind` (`general` \| `auth` \| `passkey` \| `oauth` \| `mfa` \| `captcha`), `tab` | Pauses the agent and returns immediately, optionally tagging the assistance category (`kind`) and target `tab`. With `non_blocking: true`, also marks a linked task as handed off for later claim. |
| `wait_for_control` | `max_checks` (`1`–`300`, default `20`), `poll_interval_ms` (`100`–`10000`, default `1000`), `timeout_ms` (`1000`–`600000`, default `300000`) | Polls until the user clicks Resume Agent or `max_checks` checks complete (`resumed: false`). Passing `timeout_ms` overrides the check limit with a wall-clock timeout; either leaves the user in control. In scripts, check `(await orbit.waitForControl({ max_checks: 20, poll_interval_ms: 1000 })).resumed` and take a fresh snapshot when true. |
| `script` | `code` (required), `session`, `reset` (default `false`), `timeout_ms` (`100`–`600000`, default `60000`) | Runs async JavaScript in QuickJS-NG. Page handles and top-level variables persist on the same MCP connection by default. Slim and Full include the core SDK declarations. Run `return orbit.help("more")` for additional methods. Errors identify the failing line and completed calls. Filter or aggregate large results in the script because returned JSON is truncated at 32 KB. |
| `cdp` | `tab`, `method` (required), `params` | Raw Chrome DevTools Protocol escape hatch; accepts any well-formed `Domain.method` command. |
| `cookies` | `tab`, `action` (`get` \| `set` \| `delete` \| `clear` \| `export_state` \| `import_state` \| `domains`, required), `urls`, `cookies`, `name`, `url`, `domain`, `path`, `profile`, `limit` (`1`–`1000`, default `200`), `state` | Reads/writes/deletes/clears cookies (including `HttpOnly`), exports/imports `storageState` (`cookies` + origin `localStorage`), or lists logged-in cookie `domains` (with optional `domain` substring filter, `profile`, and `limit`) without returning cookie values. |
| `pdf` | `tab`, `path` (required), `landscape` (default `false`), `print_background` (default `false`), `scale` (`0.1`–`2.0`, default `1.0`) | Renders the tab to a PDF file at `path`. |
| `set_audio_muted` | `tab`, `muted` (required boolean) | Mutes or unmutes audio playback for a tab. |
| `task` | `action` (`list` \| `create` \| `claim` \| `detach` \| `close`, required), `task_id`, `label`, `keep` (`"all"` or array of tab ids) | Manages persistent cross-turn `TaskSpace` lifecycles across stateless or reconnecting agent sessions. |
| `release` | `summary`, `keep` (`"all"` or array of tab ids, default `[]`), `name`, `present` (`"notify"` \| `"switch"` \| `"silent"`, default `"notify"`), `close` (legacy) | Marks the agent's task finished with an optional user-facing summary. Default (`keep` omitted or `[]`) closes agent-opened tabs and auto-destroys the temporary Space with zero residue; `keep: ["t4"]` or `keep: "all"` retains those tabs and delivers a persistent user Space (optionally renamed via `name`, presented via `present: "notify"` unread badge, `"switch"`, or `"silent"`; delivered Spaces sleep when idle and never auto-destroy). On a taken-over Space, always detaches without closing user tabs. |
| `space` | `action` (`info` \| `list_tabs` \| `create` \| `rename` \| `delete` \| `set_theme` \| `suspend` \| `wake` \| `set_adblock` \| `set_warm`, default `"info"`), `space`, `name`, `profile`, `theme`, `enabled` | Inspects or manages Sedna Spaces (metadata, tab listing, creation, renaming, deletion, theme presets, sleeping/waking tabs, per-space adblock, and `set_warm` to keep a PA Space exempt from idle hibernation). |
| `split` | `action` (`status` \| `join` \| `add` \| `remove` \| `set_layout` \| `separate`, default `"status"`), `tab`, `other_tab`, `layout` (`single` \| `cols2` \| `cols3` \| `main_stack` \| `grid2x2`), `side` (`left` \| `right`) | Inspects or controls split-pane layouts in the active window. |
| `pins` | `action` (`list` \| `pin` \| `unpin` \| `favorite` \| `unfavorite` \| `folder_create` \| `folder_move` \| `folder_delete`, default `"list"`), `tab`, `folder_id`, `name`, `space` | Lists or manages pinned tabs, favorites, and pin folders in a Space. |
| `history` | `action` (`recent` \| `search` \| `forget`, default `"recent"`), `query`, `url`, `limit` (`1`–`200`, default `20`) | Lists recent browsing history, searches history entries, or forgets a URL. |
| `extensions` | `action` (`list` \| `info` \| `set_enabled` \| `pin`, default `"list"`), `id`, `enabled`, `pinned` | Lists installed Chrome extensions, inspects details, toggles enabled state, or pins/unpins in the toolbar. |
| `auth` | `action` (`list` \| `status` \| `login` \| `fill`, default `"list"`), `id`, `domain`, `tab`, `field` (`username` \| `password` \| `totp`), `selector`, `timeout_ms` (`1000`–`120000`, default `15000`) | Profile-scoped Vault Broker with zero-plaintext handles (`{ id, domain, label, has_totp }`) and atomic CDP blind-fill sealing (`AuthSealGuard` blocks `eval`, `snapshot`, `network`, and `FastRouter` on the tab while filling via `Runtime.callFunctionOn` after top-level origin validation). Refuses `ephemeral` / `isolated` / private scopes and origin mismatches. |

**Server instructions.** `sedna mcp` sends `tools::INSTRUCTIONS` on `initialize`
describing the snapshot/ref loop, `script` and `batch` workflows, space
switching, `take_over`, `hand_off` / `wait_for_control`, and `paused` / `stopped` handling.

## Decisions

- With Agents enabled, the default policy allows access to all user Spaces,
  including private windows. The Space's profile determines which sign-ins
  are available. Use `profile: "ephemeral"` or `"isolated"` for a clean session.
- Agents can work in different Spaces in one window. An agent cannot claim
  a Space another agent already controls.
- Keep agent activity visible and let the user take over at any time.
- Keep [the two local sockets](#socket-boundary-agentsock-vs-clisock) separate.

## MCP Resources & Agent Activity Drawer

**Pin a page.** Open the command bar with ⌘T or ⌘L and choose **Pin Page for
Agents (MCP)**. The Hub Overview toggle and tab context menu also pin tabs.
⌘⇧M copies the page as Markdown to the clipboard.

**Read pinned context.** Full, Slim and Micro modes expose
`sedna://context/pinned` via `resources/list`, `resources/read`,
`resources/subscribe` and `resources/unsubscribe`. Reads use a cache keyed
by `dirty_epoch` and URL. Page changes refresh the context in the background.

**Inspect activity.** Choose **Agent Activity** in the command bar or
**Activity** in the Agent Dock. The **Agents** tab in Browser Hub keeps the
latest 200 main-thread and `FastRouter` calls in memory. Filter by **All**,
**Errors** or **This Space**, or pause, resume or stop the agent there.
