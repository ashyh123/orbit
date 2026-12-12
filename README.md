<p align="center">
  <img src="xtask/dmg/assets/mark.svg" width="140" alt="Sedna">
</p>

<h1 align="center">Sedna</h1>

<p align="center">
  <b>A native macOS browser your AI agents can drive, with no AI inside.</b><br>
  A Rust + GPUI shell over Chromium. A 43-tool MCP server. Page snapshots in a fraction of a millisecond.
</p>

<p align="center">
  <img alt="Version 0.3.3" src="https://img.shields.io/badge/version-0.3.3-1f2328">
  <img alt="macOS" src="https://img.shields.io/badge/platform-macOS-1f2328?logo=apple">
  <img alt="Chromium 158 via CEF" src="https://img.shields.io/badge/engine-Chromium%20158%20(CEF)-1f2328">
  <img alt="Rust" src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-1f2328?logo=rust">
  <img alt="License GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-1f2328">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#for-agents">For agents</a> ·
  <a href="#by-the-numbers">Benchmarks</a> ·
  <a href="docs/agents.md">Agent docs</a> ·
  <a href="docs/development.md">Develop</a>
</p>

---

## Why Sedna

**Fast and native.** Sedna's window is on screen in **0.21 s**, about half of
Chrome's 0.43 s in our launch benchmark. The sidebar, Spaces and command bar are
drawn by [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui),
Zed's GPU-accelerated UI framework. Every page is Chromium's own native view,
so scrolling, input and rendering behave as they do in Chrome.

**Made for agents, with no AI built in.** No model, no chat panel, no API key, no
subscription. You bring Claude Code, Codex, Cursor, Gemini CLI or a local model.
Sedna gives it a local MCP server, a scripting runtime and your real signed-in
sessions, over a socket that only your user account can open.

**Agents work in the background.** They work in background Spaces, never steal
focus and never switch your tab. When they finish, they hand the result back as a
Space with an unread badge. Press <kbd>Esc</kbd> at any moment to take over.

## Features

### A browser built for daily use

- **Spaces and Splits.** Separate Spaces, each with its own color, pins and
  (optionally) its own profile and extensions. Panes split side by side, and a
  Spaces Overview grid shows them all.
- **New tabs and command bar.** <kbd>⌘T</kbd> opens a new tab page, and
  <kbd>⌘L</kbd> / <kbd>⌘K</kbd> opens the command bar for tabs, commands, sums
  and your local skills. <kbd>⌘⇧M</kbd> copies the page as clean Markdown.
- **Keyboard hints.** <kbd>⌘⇧F</kbd> labels every link and button on the page,
  so you can click by typing.
- **Native ad blocking.** Brave's `adblock-rust` runs inside Chromium's network
  layer, with cosmetic filtering, a per-site allowlist and custom rules.
- **Chrome extensions.** Manifest V3 extensions install from the Chrome Web
  Store, with pinning, popups and a resizable side panel.
- **Calls and video.** Meet, Zoom and Teams calls pop out into a floating window
  when you leave the tab, and videos float in Picture in Picture.
- **Peek and link routing.** Shift-click opens a link in a little window over
  the page. Links from other apps can go to a chosen Space by site.
- **Small touches.** Background tabs freeze, and tabs left unused (or any, when
  memory runs short) sleep to free memory. Pinned web apps show their
  unread counts. Copied links lose their tracking parameters.
- **One-step import.** Cookies, bookmarks, history and extensions come over from
  Chrome, Arc, Dia, Edge, Brave, Firefox, Zen or Safari.

### A browser for your agents

- **MCP in three sizes.** The full set of 43 tools, a 3-tool script-first set
  (`--slim`, the default), or a 1-tool code mode (`--micro`) that shrinks the
  tool schemas the agent must read by more than 100×.
- **Scripts instead of round trips.** An embedded QuickJS-NG runtime runs a
  whole workflow in one call (`sedna run`), with sessions that persist between
  calls.
- **Very fast page reads.** The renderer process writes accessibility snapshots
  straight to shared memory (p50 about 0.13 ms), caches them, and can return
  only what changed since the last snapshot.
- **Real sessions.** Agents use your Main profile and its sign-ins by default.
  They can also ask for a fresh `ephemeral` or `isolated` profile.
- **Agents you can watch.** A ghost cursor and status bar show what the agent is
  doing. A floating PiP window follows background work. Every call lands in a
  `0600` JSONL audit log (`sedna audit`).
- **Record once, replay for free.** `sedna record` turns a workflow you show it
  once into a local QuickJS skill in `~/.sedna/skills/`. Replays take about 5 ms
  and spend no LLM tokens.
- **Built for real websites.** Covers uploads, downloads, popups, OAuth,
  drag-and-drop, canvas, network mocking, HAR export, PDF export and raw CDP. It
  also exposes sites' own WebMCP (`navigator.modelContext`) tools, and Sedna
  passes 9 of the 9 checks in our stealth probe.
- **Optional guardrails.** An agent can limit its own Space to
  `allowed_domains` or to `read_only` access.

## By the numbers

**Launch time** (median time to a window on screen, warm start, M3 Pro):

| Sedna | Chrome | Brave | Safari | Zen | Dia | Arc |
|---|---|---|---|---|---|---|
| **0.21 s** | 0.43 s | 0.43 s | 0.84 s | 0.98 s | 1.26 s | 2.55 s |

**Agent operations** (p50), compared with EgoLite, a Chromium-based agent browser. Each step was timed in that browser's own script runtime:

| Step | Sedna | EgoLite |
|---|---|---|
| Navigate (`goto`) | **36 ms** | 70 ms |
| Full-text snapshot, 90 cards | **1.4 ms** | 3.9 ms |
| Form task in one script | **63 ms** | 166 ms |
| 4 snapshots in parallel | **0.43 ms** | 39 ms |
| CLI cold start (`-e 1+1`) | **4.2 ms** | 106 ms |

Sedna does not win everywhere. Brave and Safari use less memory at rest, and in
the EgoLite comparison Sedna lost on screenshot freshness and on one SPA wait. The
[benchmark notes](docs/benchmarks/README.md) list every reading, how it was
taken, and where the comparison is not like for like.

## Quick start

There is no signed download yet. Build Sedna from source on a Mac (Xcode.app is
not required):

```sh
brew install cmake ninja just
just doctor        # check prerequisites
just run           # build the dev bundle and open it
```

For an optimized build in `/Applications`:

```sh
just release && just install
```

The first build downloads the CEF binaries (about 500 MB). See
[docs/development.md](docs/development.md) for details and troubleshooting.

## For agents

Four commands connect an agent:

```sh
sedna install-cli      # put `sedna` on your PATH
sedna setup-mcp        # configure Claude Code, Cursor, Codex, Gemini CLI, Antigravity, Windsurf…
sedna install-skill    # teach your agent how to use Sedna (SKILL.md)
sedna doctor           # check that everything is connected
```

If Sedna isn't running, the first agent call starts it in the background. A
whole workflow fits in one script:

```js
// sedna run workflow.js
const p = await orbit.open("https://example.com/login");
await p.fill({ "css:#email": "ada@example.com" }, { submit: "css:#submit" });
await p.waitForSelector(".dashboard", { state: "visible" });
const pages = await p.fetchAll([{ url: "/api/items?page=1" }, { url: "/api/items?page=2" }]);
await orbit.release({ summary: "Exported items", keep: [p.id], present: "notify" });
```

<details>
<summary><b>The full <code>sedna</code> CLI</b></summary>

```sh
sedna mcp [--full | --micro]               # MCP server on stdio (Slim, 3-tool; --full: all 43 tools; --micro: 1-tool code mode)
sedna run [-e <code> | <file>] [options]   # run a JavaScript workflow (--session, --reset, --timeout-ms, --json)
sedna session <list | close <id>>          # manage persistent script sessions
sedna call <tool> [json]                   # single tool call
sedna tools                                # list the MCP tools
sedna install-cli [--path <dest>] [--uninstall] [--json]
sedna setup-mcp [--client <name>] [--slim | --micro | --full] [--dry-run] [--json]
sedna skill [--json]                       # print the built-in SKILL.md
sedna install-skill [--dir <path>] [--client <claude|agents|codex|gemini|antigravity|all>]
sedna record <name>                        # record a GUI workflow into a local skill
sedna doctor [--json]                      # check CLI, sockets, sessions and MCP setup
sedna status [--json]                      # live Sedna and agent status
sedna audit [--tail N] [--since <dur|iso|ms>] [--tool <name>] [--json]
sedna import list [--data-path <dir>]      # detected browsers and profiles
sedna import --browser <name> [...]        # import cookies, bookmarks, history, extensions
```

</details>

Tools, socket security and the Space model are covered in
[docs/agents.md](docs/agents.md).

## Status

Sedna is young and moving fast: version 0.3.3, macOS only for now, with a
Windows/Linux port in progress. The current limits:

- **Unsigned builds**: no auto-update yet, and cookies use a fixed-key keychain.
- **Video codecs**: stock CEF has no H.264, AAC or HEVC
  ([build your own](docs/codecs.md)). Netflix-style streaming sites open in
  WebKit with FairPlay.
- **Passkeys**: waiting on an Apple entitlement
  ([details](docs/release.md#passkeys)).
- **Extensions**: no Manifest V2 support.

## Documentation

| | |
|---|---|
| [docs/agents.md](docs/agents.md) | MCP server, all 43 tools, QuickJS runtime, security model |
| [docs/benchmarks/README.md](docs/benchmarks/README.md) | Browser and agent benchmarks, with methodology |
| [docs/development.md](docs/development.md) | Building, architecture, extensions, calls, testing, project layout |
| [docs/release.md](docs/release.md) | Release builds, signing, notarization, updates, passkeys |
| [docs/codecs.md](docs/codecs.md) | Building CEF with H.264, AAC and HEVC |

## Credits and license

Sedna is free software under the [GNU General Public License v3](LICENSE).
You may use it, change it and pass it on. Anything you pass on that is built
from it must come with its source, under the same license.

Sedna is an independent project. Its code was originally derived from
[emilnator/orbit](https://github.com/emilnator/orbit) (GPL-3.0), whose copyright
notice GPL-3.0 requires us to keep. Its engine layer, `crates/gpui-cef`, started
from [bokuweb/gpui-cef](https://github.com/bokuweb/gpui-cef) (MIT OR Apache-2.0;
see `licenses/gpui-cef/`). The vendored GPUI from [Zed](https://zed.dev) is
Apache-2.0, CEF and Chromium are BSD-style, and the icons are
[Tabler Icons](https://tabler.io/icons) (MIT). `scripts/vendor-gpui.sh` swaps
Zed's `ztracing` crates for `crates/ztracing-stub`, a no-op with the same API.
