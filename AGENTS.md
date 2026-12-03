# Orbit Browser — Agent & Contributor Map

Orbit is a **macOS-only** desktop browser built on **Rust + GPUI (vendored Zed) + CEF 158**.
Core product rule: **Orbit has no AI in it.** No model, no chat UI, no API key, and no external AI service calls. It exposes a local BYO-Agent interface (`orbit mcp` / `orbit run` / `agent.sock`), enabled by default (`agents: true`) under Settings › Experimental › Let agents use Orbit.

## Repository Map

- `app/` (`orbit-browser`) — Main macOS app: startup (`src/main.rs`), window & spaces (`src/browser.rs`, `src/browser/`), agent server & 38 tool handlers (`src/agent/`), multi-browser importer (`src/browser_import/`), extensions (`src/extensions/`), `cli.sock` handler (`src/cli.rs`), dev env gates (`src/dev.rs`).
- `crates/gpui-cef/` — GPUI + CEF 158 bridge: `DevToolsFfi`, `RendererBridge` (SHM), OSR `IOSurface` capture (`capture.rs`), macOS `NSApp`/pump integration (`src/platform/cef/`). Treat `src/platform/wry/` as unmaintained history; do not extend it.
- `crates/orbit-agent/` — `orbit` CLI binary & MCP stdio server (38 tools in `src/tools.rs`, QuickJS-NG script runtime in `src/script/`, Unix socket security in `src/socket.rs`).
- `crates/ztracing-stub/` — No-op replacement for Zed's `ztracing` crate.
- `xtask/` — macOS `.app` bundling, code signing, notarization, DMG, Sparkle release pipeline.
- `scripts/` — E2E smoke harness (`smoke_test.py`), media codec verifier (`codec_check.py`), Agent E2E/verify harness (`agent_harness.py`, `agent_harness_pkg/`, `agent_fixtures.py`), local BYO-Agent eval pack (`agent_eval.py`), launch/memory bench (`bench.py`), CEF watcher (`cef_watch.py`), GPUI vendoring (`vendor-gpui.sh`).
- `vendor/zed/` — Excluded from Cargo workspace, recreated by `bash scripts/vendor-gpui.sh` from a pinned Zed commit + `patches/gpui-*.patch`. Never edit `vendor/zed/` directly without updating `patches/`.
- `website/` — Astro + TypeScript website (`npm run check`, `npm run build`).
- Deeper docs: [README.md](README.md), [docs/agents.md](docs/agents.md), [docs/agent-roadmap.md](docs/agent-roadmap.md), [docs/release.md](docs/release.md), [docs/codecs.md](docs/codecs.md), [docs/benchmarks/README.md](docs/benchmarks/README.md).

## Non-Negotiable Architecture Invariants

### GPUI + CEF Coexistence (macOS)
1. **NSApplication init order**: GPUI must create `NSApp` before CEF initializes (`init`, then `Runtime::start`). Initializing CEF first creates a plain `NSApplication` and crashes GPUI.
2. **CefAppProtocol**: Keep dynamic `objc_allocateProtocol("CefAppProtocol")` registration + `sendEvent:` swizzle intact (`crates/gpui-cef/src/platform/cef/nsapp.rs`), or Chromium aborts with `SIGTRAP`.
3. **60Hz CFRunLoopTimer pump**: Pump CEF exclusively from the main `CFRunLoopTimer` (`crates/gpui-cef/src/platform/cef/pump.rs`). Never call `do_message_loop_work()` while GPUI `App` is borrowed, and never move the pump onto GPUI's idle foreground executor.
4. **Child process sandbox**: Helper binary (`app/src/bin/helper.rs`) must call `cef_sandbox_initialize`, or GPU/network child processes die immediately with exit code 5.
5. **Runtime lifetime**: Keep CEF `Runtime` in an `Rc` handle across `Application::run` so returning from the startup closure does not invoke `cef_shutdown()`.

### Security & Agent Boundaries
- **Socket separation**: `agent.sock` serves MCP/script sessions (only exists when `agents` setting is on); `cli.sock` serves `orbit import` and gated dev verification. Both enforce private dir ownership, `0600` perms, `flock`, and `getpeereid` same-UID verification (`crates/orbit-agent/src/socket.rs`).
- **Signed release lockdown**: Dev overrides (`ORBIT_DEV_*`, `ORBIT_DEBUG_PORT`, etc. in `app/src/dev.rs`) must remain disabled in signed releases.
- **Unrestricted Agent & Space model**: All Spaces (including private windows) are open to agents by default without `No access` or `Ask` gates. `open` uses the user's Main profile by default (or `profile: "ephemeral"` / `"isolated"` for a clean session), `take_over` and `switch_space` auto-detach any prior workspace without closing user tabs, `close_tab` can close any tab in the active Space, and `open`/`navigate` URL schemes, write paths, `press` key combos, and `cdp` `Domain.method` calls are unrestricted.
- **Single source of truth for MCP tools**: `crates/orbit-agent/src/tools.rs` is authoritative (currently 38 tools). Whenever tools change, update `docs/agents.md`, `README.md`, and harness expectations together.

## Standard Commands & Verification Gates

Run `just doctor` once on a fresh macOS setup.

### Local fast gates (default before pushing)
- **Rust format & lint**: `just fmt-check` and `just clippy` (do not run `cargo fmt --all`, which would touch `vendor/zed`).
- **Fast unit tests (Rust + Python)**: `just test` (`cargo test --workspace` + Python `unittest` discovery under `scripts/`).
- **Website changes**: `cd website && npm run check && npm run build`.

### Local macOS Bundle & E2E gates (run locally when verifying GUI/CEF/Agent changes; CI runs check, unit tests, doc, and bundle build only)
- **Build macOS bundle**: `just bundle` (required before any live browser/agent harness).
- **Browser CDP smoke E2E**: `just smoke`
- **Agent E2E & Space verify**: `just verify` (`--profile quick`, `--profile full`, or `--live` for local debugging; `just test-agent` is an alias for `just verify --profile quick`).

- **Testing & harness authoring rules**: Follow `.agents/rules/testing-and-harness.md` whenever adding or modifying tests, harnesses, fixtures, benchmarks, or CI workflows.
