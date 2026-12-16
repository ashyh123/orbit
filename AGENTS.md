# Sedna — Agent & Contributor Map

Sedna is a **macOS-only** desktop browser built on **Rust + GPUI (vendored Zed) + CEF 158**.
Core product rule: **Sedna has no AI in it.** No model, no chat UI, no API key, and no external AI service calls. It acts as a local Personal Agent (PA) scaffolding / BYO-Agent interface (`sedna mcp` / `sedna run` / `agent.sock`), enabled by default (`agents: true`) under Settings › Experimental › Let agents use Sedna.

## Where to start

- [Current plan](docs/current-plan.md) tracks open work, acceptance criteria, and the scope of preview results. The [roadmap](docs/agent-roadmap.md) covers longer-term choices.
- [Development and verification](docs/development.md#testing-and-typechecking) explains how to select checks. [Release preflight](docs/release.md#preflight) covers the release gate.
- [Documentation index](docs/README.md) links to the [agent reference](docs/agents.md), [benchmarks](docs/benchmarks/README.md), and [bug register](docs/bugs.md).

## Repository Map

- `app/` (`orbit-browser`) — Main macOS app: startup (`src/main.rs`), window & spaces (`src/browser.rs`, `src/browser/`), agent server & 43 tool handlers (`src/agent/`), multi-browser importer (`src/browser_import/`), extensions (`src/extensions/`), `cli.sock` handler (`src/cli.rs`), dev env gates (`src/dev.rs`).
- `crates/gpui-cef/` — GPUI + CEF 158 bridge: `DevToolsFfi`, `RendererBridge` (SHM), OSR `IOSurface` capture (`capture.rs`), macOS `NSApp`/pump integration (`src/platform/cef/`).
- `crates/gpui-pilot/` — Decoupled, MIT/Apache-2.0 GPUI UI-review engine & native `gpui-pilot` CLI / `--mcp` stdio server (protocol, alpha-composited overlay capture, `UiReviewHost` trait, Unix socket client). Exportable standalone via `scripts/export_gpui_pilot.sh`.
- `crates/orbit-agent/` — `sedna` CLI binary & MCP stdio server (tool list in `src/tools.rs`, QuickJS-NG script runtime in `src/script/`, Unix socket security in `src/socket.rs`).
- `crates/ztracing-stub/` — No-op replacement for Zed's `ztracing` crate.
- `xtask/` — macOS `.app` bundling, code signing, notarization, DMG, Sparkle release pipeline.
- `scripts/` — Browser smoke (`smoke_test.py`), codecs (`codec_check.py`), agent verification (`agent_harness.py`, `agent_harness_pkg/`), startup and memory (`bench.py`), Space switching (`perf_space.py`), agent latency and concurrency (`agent_bench.py`), optional external-model experiments (`agent_task_bench.py`), CEF watcher (`cef_watch.py`), GPUI vendoring (`vendor-gpui.sh`).
- `vendor/zed/` — Excluded from Cargo workspace, recreated by `bash scripts/vendor-gpui.sh` from a pinned Zed commit + `patches/gpui-*.patch`. Never edit `vendor/zed/` directly without updating `patches/`.

## Non-Negotiable Architecture Invariants

### GPUI + CEF Coexistence (macOS)
1. **NSApplication init order**: GPUI must create `NSApp` before CEF initializes (`init`, then `Runtime::start`). Initializing CEF first creates a plain `NSApplication` and crashes GPUI.
2. **CefAppProtocol**: Keep dynamic `objc_allocateProtocol("CefAppProtocol")` registration + `sendEvent:` swizzle intact (`crates/gpui-cef/src/platform/cef/nsapp.rs`), or Chromium aborts with `SIGTRAP`.
3. **60Hz CFRunLoopTimer pump**: Pump CEF exclusively from the main `CFRunLoopTimer` (`crates/gpui-cef/src/platform/cef/pump.rs`). Never call `do_message_loop_work()` while GPUI `App` is borrowed, and never move the pump onto GPUI's idle foreground executor.
4. **Child process sandbox**: Helper binary (`app/src/bin/helper.rs`) must call `cef_sandbox_initialize`, or GPU/network child processes die immediately with exit code 5.
5. **Runtime lifetime**: Keep CEF `Runtime` in an `Rc` handle across `Application::run` so returning from the startup closure does not invoke `cef_shutdown()`.

### Security & Agent Boundaries
- **Socket separation**: `agent.sock` serves MCP/script sessions (only exists when `agents` setting is on); `cli.sock` serves `sedna import` and gated dev verification. Both enforce private dir ownership, `0600` perms, `flock`, and `getpeereid` same-UID verification (`crates/orbit-agent/src/socket.rs`).
- **Signed release lockdown**: Dev overrides (`ORBIT_DEV_*`, `ORBIT_DEBUG_PORT`, etc. in `app/src/dev.rs`) must remain disabled in signed releases.
- **Unrestricted Agent & Quiet Space model**: All Spaces (including private windows) are open to agents by default without `No access` or `Ask` gates (`agent_security_mode` defaults to `unrestricted`; `balanced` and `strict` are opt-in in Settings), and `agents_quiet: true` runs background work without stealing focus or switching the user's Space. On macOS, `sedna` silently cold-starts Sedna in the background (`--background`; opt-out `SEDNA_NO_AUTO_LAUNCH=1`) if `agent.sock` is unreachable, and zero-window launches fall back to a background normal `BrowserWindow` (`WindowStart::quiet_home()`). `open` uses the user's Main profile by default (or `profile: "ephemeral"` / `"isolated"` for a clean session); `release` disposes temporary TaskSpaces with zero residue when `keep` is omitted/`[]`, or delivers a persistent `user` Space via `keep: [tabIds] | "all"`, optional `name`, and `present: "notify" | "switch" | "silent"` (default `"notify"` sets a sidebar unread indicator without stealing focus, and delivered Spaces sleep when idle rather than auto-destroying). `take_over` and `switch_space` auto-detach any prior workspace without closing user tabs, `close_tab` can close any tab in the active Space, and `open`/`navigate` URL schemes, write paths, `press` key combos, and `cdp` `Domain.method` calls are unrestricted.
- **Single source of truth for MCP tools**: `crates/orbit-agent/src/tools.rs` is authoritative. Whenever tools change, update `docs/agents.md`, `README.md`, and harness expectations together; `crates/orbit-agent/tests/docs_tools.rs` fails if a doc's tool count or tool list drifts.

## Branches & Worktrees

Never edit or commit on `main` in the primary checkout. Start each task
with `just wt-new <branch>` (a worktree from a fresh `origin/main`), keep
it under two days, merge it through a PR, then `just wt-prune --yes`. Give
hot files such as `app/src/browser.rs` to one branch at a time. Check
`just wt-status` before starting and before a release. Run `just hooks`
once per clone to block commits on `main`. Details:
[branch and worktree rules](.agents/rules/git-worktrees.md).

## Standard Commands & Verification Gates

Run `just doctor` once on a fresh macOS setup. If `vendor/zed` is absent,
run `bash scripts/vendor-gpui.sh` before Cargo reads the workspace.

### 3-Tier Verification Workflow

1. **Daily diff-aware check (`just v`)**: Runs only the static checks impacted by your branch/working-tree diff and caches passing tree fingerprints in `target/verify-cache/` (`just v --app` also runs impacted `smoke` / `verify` checks; `just v --all` forces full static checks; `just v --dry-run` previews). For explicit full static checks, run `just fmt-check && just clippy && just test` (do not run `cargo fmt --all`, which would touch `vendor/zed`).
2. Run `just bundle && just smoke` for the full browser CDP suite on macOS. Use `just smoke --list` for the current checks.
3. Run `just verify` against the bundle for agents, Spaces, and OSR. Use `just verify --list` for check IDs and optional groups. `--leak` adds `cycle-leak-probe`. `--sleep` adds the longer tab and Space sleep checks.

Run the browser suites one at a time on an unlocked Mac. Automatic push/PR CI has been retired in favor of local verification; for selectors, `--live`, and isolated builds, see the
[verification guide](docs/development.md#testing-and-typechecking).

### Release preflight

Before a release or tag, run [`just preflight`](docs/release.md#preflight)
(or `just preflight --full` to include the full agent suite with `--leak`)
on a clean checkout. It runs the full static checks, rustdoc, smoke, and the
[selected agent checks](xtask/src/preflight.rs) and marks HEAD in
`target/preflight/`. The mark applies to that commit. Use `just preview`
to try local changes in a separate optimized app.

For usability reviews of Sedna's own controls, use the repository
[`$sedna-ux-review` skill](.agents/skills/sedna-ux-review/SKILL.md) and
[`just ui-review`](docs/ui-review.zh-CN.md) (or the native `gpui-pilot` CLI /
`gpui-pilot --mcp` binary from `crates/gpui-pilot/`) with the isolated
development or preview bundle. Record every reproducible Sedna defect in the
[bug register](docs/bugs.md) and its index using the
[triage workflow](.agents/rules/bug-triage-workflow.md). Reuse existing IDs
and include them in the local report. Keep suggestions and unverified
findings in the report. Leave product code unchanged unless asked to fix it.

Follow the [testing and harness rules](.agents/rules/testing-and-harness.md)
whenever adding or modifying tests, harnesses, fixtures, or benchmarks.
