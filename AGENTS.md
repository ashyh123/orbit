# Sedna — Agent & Contributor Map

Sedna is a **macOS-first** desktop browser (Windows/Linux port in progress; macOS is the only shipped platform) built on **Rust + GPUI (vendored Zed) + CEF 158**.
Core product rule: **Sedna has no AI in it.** No model, no chat UI, no API key, and no external AI service calls. It exposes a local BYO-Agent interface (`sedna mcp` / `sedna run` / `agent.sock`), enabled by default (`agents: true`) under Settings › Experimental › Let agents use Sedna.

## Repository Map

- `app/` (`orbit-browser`) — Main macOS app: startup (`src/main.rs`), window & spaces (`src/browser.rs`, `src/browser/`), agent server & 43 tool handlers (`src/agent/`), multi-browser importer (`src/browser_import/`), extensions (`src/extensions/`), `cli.sock` handler (`src/cli.rs`), dev env gates (`src/dev.rs`).
- `crates/gpui-cef/` — GPUI + CEF 158 bridge: `DevToolsFfi`, `RendererBridge` (SHM), OSR `IOSurface` capture (`capture.rs`), macOS `NSApp`/pump integration (`src/platform/cef/`).
- `crates/orbit-agent/` — `sedna` CLI binary & MCP stdio server (tool list in `src/tools.rs`, QuickJS-NG script runtime in `src/script/`, Unix socket security in `src/socket.rs`).
- `crates/ztracing-stub/` — No-op replacement for Zed's `ztracing` crate.
- `xtask/` — macOS `.app` bundling, code signing, notarization, DMG, Sparkle release pipeline.
- `scripts/` — E2E smoke harness (`smoke_test.py`), media codec verifier (`codec_check.py`), Agent E2E/verify harness (`agent_harness.py`), launch/memory bench (`bench.py`), agent latency/concurrency bench (`agent_bench.py`), CEF watcher (`cef_watch.py`), GPUI vendoring (`vendor-gpui.sh`).
- `vendor/zed/` — Excluded from Cargo workspace, recreated by `bash scripts/vendor-gpui.sh` from a pinned Zed commit + `patches/gpui-*.patch`. Never edit `vendor/zed/` directly without updating `patches/`.
- Deeper docs: [README.md](README.md), [docs/agents.md](docs/agents.md), [docs/agent-roadmap.md](docs/agent-roadmap.md), [docs/release.md](docs/release.md), [docs/codecs.md](docs/codecs.md), [docs/benchmarks/README.md](docs/benchmarks/README.md).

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

## Standard Commands & Verification Gates

Run `just doctor` once on a fresh macOS setup.

### 3-Tier Verification Workflow

1. **Fast local gates (default before pushing)**:
   - `just fmt-check && just clippy && just test` — Rust formatting (`cargo fmt --check`, excluding `vendor/zed`), Clippy, Rust workspace tests, and focused Python contract tests under `scripts/`. (Do not run `cargo fmt --all`, which would touch `vendor/zed`.)
2. **Browser smoke E2E (local macOS; CI runs check, unit tests, doc, and bundle build only)**:
   - `just bundle && just smoke` — builds `orbit-browser.app` and runs the 23-check CDP smoke suite.
3. **Agent/Space/OSR E2E (local macOS; requires bundle)**:
   - `just verify` — runs the 12 default Agent/Space/OSR E2E checks; the 13th, `cycle-leak-probe`, is opt-in (`just verify --leak`, or `--only cycle-leak-probe`), and so are the minutes-long `tab-sleep-policy` and `space-sleep-policy` (`just verify --sleep`, ~10 min; each runs its own Sedna). Also `--only`, `--skip`, `--list`, `--live`.

4. **Release preflight (local macOS; before any release or tag)**:
   - `just preflight` — runs tiers 1–2 plus the `tools-and-core`, `quiet-space-handoff`, `isolation-guardrails` and `cycle-leak-probe` agent checks on a clean tree, then marks HEAD in `target/preflight/`. `xtask release`/`tag`/`publish` refuse an unmarked HEAD (`--skip-preflight` overrides with a warning). See `docs/release.md#preflight`.

- **Testing & harness authoring rules**: Follow `.agents/rules/testing-and-harness.md` whenever adding or modifying tests, harnesses, fixtures, benchmarks, or CI workflows.
