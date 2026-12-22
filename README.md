<p align="center">
  <img src="xtask/dmg/assets/mark.svg" width="140" alt="Sedna">
</p>

<h1 align="center">Sedna</h1>

<p align="center">
  <b>A native macOS browser your AI agents can drive, with no AI inside.</b><br>
  A Rust + GPUI shell over Chromium. A 44-tool MCP server. Page snapshots in a fraction of a millisecond.
</p>

<p align="center">
  <img alt="Version 0.3.7" src="https://img.shields.io/badge/version-0.3.7-1f2328">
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
  <a href="docs/development.md">Develop</a> ·
  <a href="docs/README.md">All docs</a>
</p>

> [!NOTE]
> **Project archived (2026-12-22):** Active development of the Sedna browser has concluded. The repository remains available as a reference for GPUI + CEF integration on macOS and local agent browser tooling. The decoupled UI-automation crate ([`crates/gpui-pilot`](crates/gpui-pilot)) may continue independently as a standalone project.

---

## Why Sedna

**Fast and native.** In our [warm launch benchmark](#by-the-numbers), Sedna's
window appeared in **0.21 s**, compared with 0.43 s for Chrome. The sidebar, Spaces and command bar are
drawn by [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui),
Zed's GPU-accelerated UI framework. Every page is Chromium's own native view,
so scrolling, input and rendering behave as they do in Chrome.

**Made for agents, with no AI built in.** No model, no chat panel, no API key, no
subscription. You bring Claude Code, Codex, Cursor, Gemini CLI or a local model.
Sedna gives it a local MCP server, a scripting runtime and your real signed-in
sessions, over a socket that only your user account can open.

**Agents work in the background.** By default, agents work in a background Space
and leave your active tab in place. They can hand back selected tabs in a Space
with an unread badge. Sedna discards temporary Spaces on release by default.
Press <kbd>Esc</kbd> in an active agent Space to take over.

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

- **MCP in three sizes.** The full set of 44 tools, a 3-tool script-first set
  (`--slim`, the default), or a 1-tool code mode (`--micro`) that shrinks the
  tool schemas the agent must read by more than 100×.
- **Scripts instead of round trips.** An embedded QuickJS-NG runtime runs a
  whole workflow in one call (`sedna run`), with sessions that persist between
  calls.
- **Very fast page reads.** The renderer process writes accessibility snapshots
  straight to shared memory (p50 about 0.13 ms), caches them, and can return
  only what changed since the last snapshot.
- **Real sessions & zero-plaintext auth.** Agents use your Main profile and its sign-ins by default (with Warm PA Spaces via `space` `set_warm` and cookie domain discovery via `sedna context`). A profile-scoped Vault Broker (`auth` tool / `sedna auth`) lets agents list sanitized credential handles and blind-fill logins without exposing passwords or TOTP secrets. Agents can also ask for a fresh `ephemeral` or `isolated` profile (with vault access disabled).
- **Agents you can watch.** A ghost cursor and status bar show what the agent is
  doing. A floating PiP window follows background work. Every call lands in a
  `0600` JSONL audit log (`sedna audit`).
- **Record once, replay for free.** `sedna record` and lightweight local recipes
  (`~/.sedna/skills/`, `sedna skill init`, `sedna skill save --kind <general|login|poll|api>`)
  save parameterized QuickJS workflows with a zero-plaintext secret guard
  (`check_no_plaintext_secrets`, using `p.auth.*` handles for logins). Replays
  take about 5 ms, `sedna skill poll` checks for changes via SHA-256 diffing and
  HMAC-SHA256 webhooks with zero LLM tokens, and <kbd>⌘L</kbd> surfaces them
  via `skill` / `recipe` prefix discovery.
- **Built for real websites.** Covers uploads, downloads, popups, OAuth,
  drag-and-drop, canvas, network mocking, HAR export, PDF export and raw CDP. It
  also exposes sites' own WebMCP (`navigator.modelContext`) tools, and Sedna
  passes 9 of the 9 checks in our stealth probe.
- **Optional guardrails.** An agent can limit its own Space to
  `allowed_domains` or to `read_only` access.

## By the numbers

**Launch time.** The November 2026 [warm-start test](docs/benchmarks/README.md#how)
used an M3 Pro and a build after 0.1.1. It measured the median time until
a window appeared. The page could still be loading.

| Sedna | Chrome | Brave | Safari | Zen | Dia | Arc |
|---|---|---|---|---|---|---|
| **0.21 s** | 0.43 s | 0.43 s | 0.84 s | 0.98 s | 1.26 s | 2.55 s |

**Agent operations.** These medians come from the [December 9 comparison](docs/benchmarks/agent/2026-12-09-vs-egolite.json)
of Sedna 0.3.3 and EgoLite. Each runtime timed its own steps. The CLI test
also included process startup.

| Step | Sedna | EgoLite |
|---|---|---|
| Navigate (`goto`) | **36 ms** | 70 ms |
| Full-text snapshot, 90 cards | **1.4 ms** | 3.9 ms |
| Form task in one script | **63 ms** | 166 ms |
| 4 snapshots in parallel | **0.43 ms** | 39 ms |
| CLI cold start (`-e 1+1`) | **4.2 ms** | 106 ms |

In those tests, Brave and Safari used less memory at rest, and Sedna missed
some page changes in screenshots and after an SPA wait. The
[benchmark notes](docs/benchmarks/README.md) cover the later 0.3.7 comparison,
the workloads and the limits of each measurement.

## Quick start

Build from the repository root on a Mac with Command Line Tools and rustup.
See [Build and run](docs/development.md#build-and-run) for prerequisites.

```sh
brew install cmake ninja just
just doctor
test -d vendor/zed || bash scripts/vendor-gpui.sh
just run           # build and open the dev bundle with the regular profile
```

To try an [optimized local build](docs/development.md#local-preview) alongside Sedna, run `just preview` on macOS
and open `target/preview/Sedna Preview.app`. It has a separate browser profile
and sockets. Use `"target/preview/Sedna Preview.app/Contents/MacOS/sedna"`
for its CLI and MCP server. The preview is ad-hoc signed and has no updater.

To install an optimized build in `/Applications`, quit Sedna and run
[preflight](docs/release.md#preflight) on a clean checkout with the screen unlocked.

```sh
just preflight && just release && just install
```

The first build downloads the CEF binaries (about 500 MB). See
[docs/development.md](docs/development.md) for details and troubleshooting.

## For agents

With the installed app, run the following commands to connect an agent.

```sh
/Applications/Sedna.app/Contents/MacOS/sedna install-cli
sedna setup-mcp        # configure Claude Code, Cursor, Codex, Gemini CLI, Antigravity, Windsurf…
sedna install-skill    # teach your agent how to use Sedna (SKILL.md)
sedna doctor           # check that everything is connected
```

If Sedna isn't running, the first agent call starts it in the background.
Use the same `sedna` executable for MCP and `install-skill`. After an update,
`sedna doctor` flags installed guides that differ from this build. Review local
edits before reinstalling the Skill and reconnecting MCP. In any MCP mode,
run `return orbit.help("guide")` in `script` to read the connected server's guide.

Try a [page lookup](docs/agents.md#trying-it-in-a-dev-build) or adapt this
example to a form where the user wants to save a draft. Keep the session open
while inspecting the site's response.

```js
// sedna run --session draft workflow.js
const p = await orbit.open("https://example.com/drafts/new");
return await p.fill({ Email: "ada@example.com" }, { submit: "Save draft" });
```

Check `errors`, `not_filled` and any `dialog` before acting again. Look for a
fresh saved status or the draft in the site's list. Once confirmed, the same
session can deliver the page with
`await orbit.release({ keep: [p], name: "Draft", present: "notify" })`.

<details>
<summary><b>Command reference</b></summary>

```sh
sedna mcp [--full | --micro]               # MCP server on stdio (Slim, 3-tool; --full: all 44 tools; --micro: 1-tool code mode)
sedna run [-e <code> | <file>] [options]   # run a JavaScript workflow (--session, --reset, --timeout-ms, --json)
sedna session <list | close <id>>          # manage persistent script sessions
sedna call <tool> [json]                   # single tool call
sedna tools                                # list the MCP tools
sedna install-cli [--path <dest>] [--uninstall] [--json]
sedna setup-mcp [--client <name>] [--slim | --micro | --full] [--dry-run] [--json]
sedna skill [--json]                       # print the built-in SKILL.md
sedna skill init <name> --kind <general|login|poll|api> [--domain <d>] [--url <u>] [--credential <id>] [--json]
sedna skill save <name> [-e <code> | <file>] [--kind <general|login|poll|api>] [--domains <d1,d2>] [--json]
sedna skill poll <name> [--interval-ms N] [--once] [--state-file <path>] [--webhook <url>] [--webhook-secret <s>] [--json]
sedna skill <list | run <name> [--args <json>] | rm <name>> [--json]
sedna install-skill [--dir <path>] [--client <claude|agents|codex|gemini|antigravity|all>]
sedna record <name>                        # record a GUI workflow into a local skill
sedna doctor [--json]                      # check CLI, sockets, sessions, MCP and installed guides
sedna status [--json]                      # live Sedna and agent status
sedna context [--profile <p>] [--domain <d>] [--json]  # active spaces, profiles, and cookie domains
sedna collect <url...> [--mode <m>] [--webhook <url>] [--webhook-secret <s>] [--json]  # collect page/API data + optional HMAC-SHA256 webhook
sedna auth <list|status|login|fill> [...]  # profile-scoped vault broker (zero-plaintext blind fill)
sedna watch <url> [--selector|--text|--network] [--webhook <url>] [--json]  # poll condition and optionally emit webhook
sedna audit [--tail N] [--since <dur|iso|ms>] [--tool <name>] [--json]
sedna import list [--data-path <dir>]      # detected browsers and profiles
sedna import --browser <name> [...]        # import cookies, bookmarks, history, extensions
```

</details>

Tools, socket security and the Space model are covered in
[docs/agents.md](docs/agents.md).

## Status

Sedna is a macOS-only desktop browser.
The [workspace manifest](Cargo.toml) defines the version.

- **Development and ad-hoc builds** use a [fixed key](docs/release.md#the-keychain) for cookies and have no updater.
- **Video codecs**: stock CEF has no H.264, AAC or HEVC
  ([build your own](docs/codecs.md)). Netflix-style streaming sites open in
  WebKit with FairPlay.
- **Passkeys**: waiting on an Apple entitlement
  ([details](docs/release.md#passkeys)).
- **Extensions**: no Manifest V2 support.

## Documentation

The [documentation index](docs/README.md) links to the agent reference, build
and release guides, and benchmarks. For work in progress, see the
[current plan](docs/current-plan.md) and [product roadmap](docs/agent-roadmap.md).
Contributors can start with the [repository map](AGENTS.md) and
[verification guide](docs/development.md#testing-and-typechecking).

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
