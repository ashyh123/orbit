---
name: sedna-browser
description: >
  Use by default whenever a task on macOS needs a live browser: opening or
  operating websites, filling forms, uploading or downloading files, taking
  screenshots, extracting page data, running logged-in workflows, web app
  QA/debugging, or collaborating with the user on an open tab. Sedna
  is a native macOS browser with zero built-in AI, 0.13ms SHM accessibility
  snapshots, silent background execution (`agents_quiet` never switches the
  user's space/tab or raises windows), and QuickJS-NG multi-step batching
  (`sedna run`).
metadata:
  version: "{{VERSION}}"
---

# Sedna (`sedna` v{{VERSION}})

Sedna is a local-first macOS desktop browser with **zero built-in AI**. Agents connect over local `0600` Unix sockets (`agent.sock` for MCP/scripts, enabled by default via `agents: true` in **Settings › Experimental › Let agents use Sedna**; `cli.sock` for `sedna import`, `sedna status`, and `sedna doctor`). If Sedna isn't running yet on macOS, `sedna` automatically launches it silently in the background (`--background`, opt out with `SEDNA_NO_AUTO_LAUNCH=1`) without stealing focus.

> **Version Freshness & Truncation Guard**: `sedna skill` prints the version-matched guide ending with `[sedna-browser:skill] end of guide`. If `sedna --version` differs from `{{VERSION}}` or that sentinel line is missing, run `sedna skill` (or `sedna skill > "$TMPDIR/sedna-browser-skill.md"` and read in slices) before continuing.

## Fast Decision Trees

### 1. Execution Surface
- **Default for any multi-step work: one `script` call (MCP) or `sedna run --session <id>` (CLI)**: Execute open, act, wait, and snapshot in **one call** without LLM round-trips; branch with `if`/loops on what the page shows instead of returning to you between steps. The `script` tool description lists the full SDK as TypeScript declarations. Persistent sessions keep top-level bindings and `Page` handles across invocations; clean up with `sedna session close <id>`. A failure names the script line and the Sedna calls that completed first, so fix that line and rerun. Return only what you need: results over 32 KB of JSON are cut off.
- **Single `sedna mcp` tools (43 full / 7 `--slim` / 1-tool `--micro`)**: `sedna setup-mcp` defaults to `--slim` (`script`, `open`, `snapshot`, `read`, `hand_off`, `wait_for_control`, `release` — cutting `tools/list` schema overhead by >70% while `script` retains full SDK access); `--micro` exposes only `script` (>100x handshake compression, call `orbit.help(topic?)` for API). For exploring an unknown page, take a `snapshot` (pass `{ compact: true }` on list-heavy pages to fold rows/cards whose names repeat apart from numbers); once you know the page, switch back to `script`.
- **`sedna audit [--tail N] [--since 1h] [--tool <name>] [--json]`**: Inspect the local `0600` redacted JSONL agent audit log (`<profile>/agent-audit.jsonl`).
- **`sedna call <tool> '{...}'`**: One-off CLI invocation for a single tool without MCP or a script file.

### 2. Profile & Space Model
- **Default `open`** → **Main profile** (signed-in user profile in a new quiet TaskSpace; never steals focus or switches the user's Space). Pass `profile: "ephemeral"` or `profile: "isolated"` (or `profile_mode: "ephemeral"`) for a clean, logged-out ephemeral session with zero cookie leakage.
- **Dispose vs. Deliver on `release`**:
  - **Dispose (no user handoff needed)**: call `release({ summary })` (default `keep: []`) to close agent tabs and destroy the temporary Space with zero residue in `ui-preferences.json` / `session.json`.
  - **Deliver (hand results to the user)**: call `release({ keep: ["t2"] | "all", name: "Order Review", present: "notify" | "switch" | "silent", summary })` to drop noise tabs, promote kept tabs to a persistent user Space (default `present: "notify"` adds a sidebar badge without stealing focus), and preserve it across disconnects (it sleeps when idle instead of auto-destroying).
- **Safe logged-in copy (`profile_mode: "clone_space"`, `source_space_id`)**: Clones cookies from a user Space into an isolated ephemeral Space without touching the user's live session.
- **Any user Space (`spaces` → `switch_space(space, reason)` or `open({ url, space })`)**: All Spaces and windows (including private windows) are open to agents by default without `No access` or `Ask` gates. `switch_space` and `open({ space })` attach directly and open tabs in the target Space (no duplicate domain-named space; `sedna call open '{"url":"...","space":"..."}'` preserves the tab in that Space on exit), auto-detaching any prior workspace without closing user tabs.
- **Live human window (`spaces` → `take_over({ reason, window_id?, space_id?, tab_id? })`)**: Attaches directly to any open user window/Space (including private windows) with Sedna's native CoreAnimation HUD, auto-detaching any prior workspace without closing user tabs.

## QuickJS-NG SDK (`sedna run`)

Run inline (`-e`), from a file (`sedna run workflow.js`), or via stdin (`sedna run --session work`). Global helpers: `OrbitError`, `sleep(ms)`, `console.*`, `fs.{readText, writeText, readJson, writeJson, exists, mkdir, list}`, `env`, `cwd`, `btoa`/`atob`, `URL`/`URLSearchParams`, `findRef(snap, query)`, `findRefs(snap, query)`.

```js
// Open ephemeral page, snapshot viewport, act with string ref or semantic locator
const p = await orbit.open("https://example.com");
const snap = await p.snapshot({ scope: "viewport" });
await p.click("e4"); // string ref ("e4" / "@e4") or locator ("text=Sign in")
await p.locator("role:button[name='Submit']", { strict: true }).click();

// Forms, atomic multi-field fills, batching, and zero-poll reactive waits
await p.fill("css:input[name='email']", "ada@example.com");
await p.fill({ "css:#email": "ada@example.com", "css:#role": ["admin"] }, { submit: "css:#submit", then_snapshot: true });
await p.batch([{ tool: "click", args: { ref: "e4" } }], { mode: "auto" }); // mode: "auto" | "trusted" | "fast"
await p.type("css:input[name='code']", "4242", { submit: true });
await p.select("e7", ["pro"]);
await p.hover("text=Details");
await p.waitForSelector(".dashboard", { state: "visible", timeout_ms: 10000 });
await p.waitForFunction(() => document.readyState === "complete", null, { timeout_ms: 5000 });
await p.watch([{ kind: "network", value: "/api/save" }, { kind: "selector", value: ".done", state: "visible" }], { timeoutMs: 5000 });
const delta = await p.diff();

// Passive API discovery, turbo fetch, WebMCP, files, storage, network, PDF, and raw CDP
const apis = await p.apis(); // discovered endpoints (headers redacted)
const pages = await p.fetchAll([{ url: "/api/items?page=1" }, { url: "/api/items?page=2" }], { concurrency: 5 });
const mcpTools = await p.webmcp.list();
await p.webmcp.call("search", { q: "orbit" }); // when snapshot header shows [webmcp: ...]
await p.upload("e9", ["/path/to/report.pdf"]);
const dl = await p.waitForDownload({ save_as: "report.pdf" });
const cookies = await p.cookies();
const state = await p.exportStorageState();
await p.importStorageState(state);
await p.blockUrls(["*://*.doubleclick.net/*"]);
await p.mockRoute([{ url_pattern: "**/api/flags", status: 200, body: '{"beta":true}' }]);
const reqs = await p.network({ limit: 20 });
await p.exportHar({ save_as: "trace.har" });
await p.pdf({ path: "page.pdf", print_background: true });
await p.cdp("Emulation.setTimezoneOverride", { timezoneId: "UTC" });

// Local compiled skills, tasks, handoff, and release (keep specific tab IDs or "all" with optional name & present)
const out = await orbit.skill("checkout", { id: 42 }); // or orbit.skills.{list,save,remove}
await orbit.task({ action: "create", label: "checkout" });
await orbit.release({ summary: "Completed checkout", keep: [p.id], name: "Order Review", present: "notify" });
```

## Turbo Capabilities & Local Skills (v0.3.2)

- **Multi-field atomic form fills & batching**: `page.fill({ "css:#email": "...", "css:#role": ["admin"] }, { submit: "css:#submit", then_snapshot: true })` and `page.batch(steps, opts)` run atomically with `mode: "auto" | "trusted" | "fast"` (`click`/`type`/`fill`/`batch`).
- **Passive API discovery + parallel turbo fetch**: `page.apis()` / `network(action="apis")` surfaces observed endpoints (headers redacted); pass URLs to `page.fetchAll(requests, { concurrency })` to bypass UI pagination while staying in the real authenticated session.
- **Multi-condition zero-poll reactive waits**: `page.watch([{ kind: "network", value: "..." }, { kind: "selector", value: "...", state: "visible" }], { timeoutMs })` / `wait(for="watch")` races conditions without polling.
- **Zero-LLM local compiled skills (`~/.sedna/skills/`)**: manage saved JS skills with `sedna skill save|list|run|rm`, and invoke or manage them in-process via `await orbit.skill(name, params)` and `orbit.skills`.
- **WebMCP (`navigator.modelContext`)**: watch for `[webmcp: ...]` in the `snapshot` header and call `page.webmcp.list()` / `page.webmcp.call(name, args)`.

## Complete 43-Tool Reference (`sedna mcp` / `sedna call`)

| Group | Tools & Key Parameters |
| :--- | :--- |
| **Navigation & Tabs** | `open(url, new_tab?, name?, profile?, space?, profile_mode?, source_space_id?, task_id?)` · `tabs()` · `navigate(tab?, url?, action?: "back"\|"forward"\|"reload")` · `close_tab(tab)` |
| **Observation** | `snapshot(tab?, interactive?, selector?, scope?: "viewport"\|"full"\|"subtree", root?, diff?, compact?, fold_lists?, max_bytes?)` · `read(tab?)` · `screenshot(tab?, ref?, full_page?, format?, quality?, scale?, path?)` · `console(tab?, clear?, limit?)` · `network(tab?, action?: "list"\|"apis"\|"body"\|"har"\|"block"\|"mock"\|"clear_rules", clear?, limit?, request_id?, save_as?, urls?, rules?)` · `pdf(path, landscape?, print_background?, scale?, tab?)` |
| **Interaction** | `click(tab?, ref?, locator?, nth?, strict?, double?, button?, force?, then_snapshot?)` · `type(text, tab?, ref?, locator?, nth?, strict?, clear?, submit?, then_snapshot?)` · `paste(text, html?, tab?)` · `press(key, tab?, modifiers?, action?, then_snapshot?)` · `select(values, tab?, ref?, locator?, nth?, strict?, then_snapshot?)` · `hover(tab?, ref?, locator?, nth?, strict?)` · `scroll(tab?, ref?, direction?, amount?, then_snapshot?)` · `mouse(action, x, y, tab?, button?, double?, delta_x?, delta_y?, modifiers?, then_snapshot?)` · `drag_and_drop(tab?, source_ref?, target_ref?, source_x?, source_y?, target_x?, target_y?, steps?, then_snapshot?)` · `upload(files, tab?, ref?, then_snapshot?)` · `dialog(tab?, accept?, prompt_text?)` · `wait(for: "load"\|"text"\|"url"\|"selector"\|"networkidle"\|"function"\|"watch", tab?, value?, state?, arg?, conditions?: [{ kind, value, state?, attribute?, expected? }], timeout_ms?)` · `batch(steps, stop_on_error?, then_snapshot?)` |
| **Page & State** | `eval(expression, tab?, timeout_ms?)` · `fetch(url, tab?, method?, headers?, body?, save_as?)` · `cookies(action: "get"\|"set"\|"delete"\|"clear"\|"export_state"\|"import_state", urls?, cookies?, name?, url?, domain?, path?, state?, tab?)` · `downloads(action?: "list"\|"pause"\|"resume"\|"cancel"\|"reveal"\|"forget", id?, limit?, active_only?)` · `wait_for_download(tab?, save_as?, timeout_ms?, since_key?)` · `set_audio_muted(muted, tab?)` · `cdp(method, params?, tab?)` · `history(action?: "recent"\|"search"\|"forget", query?, url?, limit?)` · `extensions(action?: "list"\|"info"\|"set_enabled"\|"pin", id?, enabled?, pinned?)` |
| **Spaces, Splits & Pins** | `spaces()` · `space(action?: "info"\|"list_tabs"\|"create"\|"rename"\|"delete"\|"set_theme"\|"suspend"\|"wake"\|"set_adblock", space?, name?, profile?, theme?, enabled?)` · `split(action?: "status"\|"join"\|"add"\|"remove"\|"set_layout"\|"separate", tab?, other_tab?, layout?, side?)` · `pins(action?: "list"\|"pin"\|"unpin"\|"favorite"\|"unfavorite"\|"folder_create"\|"folder_move"\|"folder_delete", tab?, folder_id?, name?, space?)` · `switch_space(space, reason)` · `take_over(reason, space?, window_id?, space_id?, tab_id?)` · `hand_off(reason, non_blocking?)` · `wait_for_control(timeout_ms?)` · `task(action: "list"\|"create"\|"claim"\|"detach"\|"close", task_id?, label?, keep?)` · `release(summary?, keep?, name?, present?: "notify"\|"switch"\|"silent", close?)` |
| **Scripting** | `script(code, session?, reset?, timeout_ms?)` |

## Quiet Background Mode & Human-in-the-Loop Protocol

- **`agents_quiet` is ON by default** (and `--background` launches silently): Sedna never switches the user's active Space or tab and never raises windows during background work.
- **Amber Toolbar Indicator Rule**: Whenever you call `hand_off` for a CAPTCHA, 2FA challenge, or login wall, **explicitly tell the user in chat/terminal to click Sedna's amber toolbar indicator** to review or take control.
- **Hard Guardrails**: NEVER attempt to bypass CAPTCHAs, anti-bot challenges, or payment/checkout gates; hand off to the user and wait via `wait_for_control` (or resume after confirmation).

## Unrestricted Tool Capabilities & Error Recovery

- **Unrestricted by Default**:
  - `open` and `navigate` accept any URL scheme.
  - `screenshot.path`, `fetch.save_as`, and `pdf.path` allow any writable output path.
  - `press` forwards all key combos (including Command/Meta and Control shortcuts).
  - `close_tab` can close any tab in the active Space.
  - `cdp` accepts any well-formed `Domain.method` command.
- **Protocol Error Codes**:
  - `stale_ref`: DOM/navigation changed since last snapshot — take a fresh `snapshot` or use a semantic `locator` (`role:`, `text:`, `css:`, `href:`).
  - `paused`: User took over via `Esc` or Take Over — inform the user and wait for control to return.
  - `refused`: Operation could not be completed on a missing or closed target.
  - `dialog` blocking clicks: Inspect `receipt.dialog` and resolve with `dialog({ accept: true|false, prompt_text? })`.
  - `stopped`: User closed the Space or disconnected.
  - `not_yet` / `bad_request` / `unknown_method` / `failed`: Check parameters, readiness, or `sedna doctor`.
- **Diagnostics & Setup**:
  - `sedna doctor` / `sedna status` — check `sedna` PATH, `cli.sock`, `agent.sock` (`0600`), MCP configs, and `session-host` `.log` files.
  - `sedna install-cli` / `sedna setup-mcp` / `sedna install-skill` — wire CLI symlink, MCP clients, and skills.
  - `sedna import list` / `sedna import --browser chrome --only cookies,bookmarks` — works whenever Sedna is running.

[sedna-browser:skill] end of guide
