# gpui-pilot

Standalone UI inspection, guarded input dispatch, premultiplied overlay compositing, and MCP/JSONL review client for GPUI desktop apps.

Licensed under `MIT OR Apache-2.0`.

## Architecture

- `protocol`: Wire operations (`deny_unknown_fields`), guard tokens, snapshot ref exposure, semantic selector matching (`find`, `within`, `contains`, `disabled`), `diff`, and `matches`.
- `compositor`: Premultiplied RGBA layer compositing with offset & clipping support, plus base64 PNG encoding.
- `host` (macOS + `gpui` feature): `OverlaySurface`, `HostSurface`, and the `UiReviewHost` trait (including multi-window `list_windows` and `surface_for_window`).
- `engine` (macOS + `gpui` feature): Scene inspection, 2D fallback hit-testing, guarded pointer/keyboard/text/scroll/drag/resize dispatch, and background PNG encoding.
- `client`: Unix-socket newline-delimited JSON-RPC client, `LazySession` (lazy connect and reconnect on the next request after transport failure), and stateful `Session` (`windows`, `select_window`, `wait_for`, `report.md`, `steps.json`, failure screenshots).
- `mcp`: Stdio MCP JSON-RPC 2.0 server framing (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`) exposing 16 `ui_*` tools including `ui_wait_for`, `ui_windows`, and `ui_select_window`.
- `gpui-pilot` binary: Interactive JSONL shell, fail-fast `--batch` runner, or lazy `--mcp` server.

## Usage

```sh
# Cross-platform tests without compiling GPUI (in this workspace, vendor/zed is local)
cargo test -p gpui-pilot --no-default-features

# Interactive JSONL shell
gpui-pilot --socket /path/to/app.sock --out target/ui-review

# Stdio MCP server (lazy socket connection; responds to initialize, ping, and tools/list before the app starts)
gpui-pilot --socket /path/to/app.sock --mcp --out target/ui-review
```

In an exported standalone repo, `--no-default-features` skips compiling GPUI, though Cargo still resolves the optional Zed git dependency when generating `Cargo.lock`. For offline or local-Zed builds, export with `bash scripts/export_gpui_pilot.sh --gpui-path <path/to/gpui> <target-dir>` (for example `--gpui-path vendor/zed/crates/gpui`), which writes `gpui = { path = "...", optional = true }` directly into `Cargo.toml`.

### One action, then read-only verification

```jsonl
{"op":"snapshot"}
{"op":"click","target":{"id":"save"},"expect":{"target":{"id":"saved"},"count":1,"timeout":3}}
{"op":"screenshot"}
```

All seven inputs accept an optional `expect` object in JSONL and MCP. Choose a condition that distinguishes the initial state from the intended result. The client sends input once and retries observations only. Inspect `outcome` even on errors. Values are `not_sent`, `rejected`, `unknown` (no trustworthy acknowledgment), `dispatched` (acknowledged), and `verified` (the condition held). After an ambiguous failure, inspect state before considering any further input.

Use `gpui-pilot --socket /path/to/app.sock --batch < task.jsonl` for a noninteractive check. The first failed request stops the batch. A successful inline assertion, `expect`, or `wait_for` must follow the last input. Empty and unchecked batches fail.

Use `{"op":"snapshot","since":17,"timeout":2}` with the latest session revision to wait for a semantic change. Each response includes a fresh snapshot, a new revision, `changed`, and `diff`. Renew the request to keep watching. The client samples roughly every 100 ms and ignores repaint counters and private tokens. Transient and pixel-only changes can be missed.

Hosts can implement `UiReviewHost::primary_layer` (default `primary`) and `guard_context` (default full state). Supply a stable view identity to invalidate old actions across document changes without invalidating every guard on telemetry updates.

### Waiting, Multi-Window & MCP Connection Behavior

- `ui_wait_for` / `wait_for`: Accepts a selector `target` (not a snapshot ref), optional `state` (`visible` [default] / `hidden` / `focused` / `enabled` / `disabled` / `hit`), and optional `timeout` (seconds, default `5`, max `60`). Polls read-only snapshots until the condition holds and returns the matched nodes.
- Layout `settle()`: Compares window id, surface, layer, focus, app state, and per-node `(key, token, bounds, focused)` across consecutive frames so token or state transitions are waited out even when bounds stay unchanged.
- Multi-window (`ui_windows` / `ui_select_window`): Hosts implement `UiReviewHost::list_windows` and `surface_for_window` to enumerate and inspect secondary windows (such as Settings). Passing `window: <id>` targets that window for subsequent `observe` and action calls; passing `window: null` resets to the primary window.
- Lazy `--mcp` mode & `disconnected`: `initialize`, `ping`, and `tools/list` succeed before the target app starts. Socket connection happens on the first `tools/call`. Both transports discard the connection on I/O failure, timeout, malformed replies or mismatched request IDs. The next command reconnects. Closing a pinned window via an action reports `window_closed` and clears `selected_window` back to the primary window; if a pinned window disappears externally or across reconnect, `windows` reports `selection_required: true` and requires explicit `select_window` (`<id>` or `null`). Explicitly select a window or pass `null`, then use fresh refs.

## Patching GPUI

To expose `Window::set_ui_review`, `Window::ui_review_frame`, `Window::ui_review_control`, `Window::ui_review_hit`, `Window::ui_review_input`, and macOS `Window::render_to_image`, apply `patches/gpui-ui-review.patch` to your Zed/GPUI checkout.
