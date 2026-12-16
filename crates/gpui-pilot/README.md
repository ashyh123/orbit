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
- `gpui-pilot` binary: Interactive JSONL shell (default, eager connect) or `--mcp` server (lazy connect).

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

### Waiting, Multi-Window & MCP Connection Behavior

- `ui_wait_for` / `wait_for`: Accepts a selector `target` (not a snapshot ref), optional `state` (`visible` [default] / `hidden` / `focused` / `enabled` / `disabled` / `hit`), and optional `timeout` (seconds, default `5`, max `60`). Polls read-only snapshots until the condition holds and returns the matched nodes.
- Layout `settle()`: Compares window id, surface, layer, focus, app state, and per-node `(key, token, bounds, focused)` across consecutive frames so token or state transitions are waited out even when bounds stay unchanged.
- Multi-window (`ui_windows` / `ui_select_window`): Hosts implement `UiReviewHost::list_windows` and `surface_for_window` to enumerate and inspect secondary windows (such as Settings). Passing `window: <id>` targets that window for subsequent `observe` and action calls; passing `window: null` resets to the primary window.
- Lazy `--mcp` mode & `disconnected`: `initialize`, `ping`, and `tools/list` succeed before the target app starts. Socket connection happens on the first `tools/call`. Transport failures (`BrokenPipeError` / `ConnectionResetError` / `EOFError` in Python or dropped socket in Rust) return structured `code: "disconnected"` without retrying the failed request, and reconnect on the next request.

## Patching GPUI

To expose `Window::set_ui_review`, `Window::ui_review_frame`, `Window::ui_review_control`, `Window::ui_review_hit`, `Window::ui_review_input`, and macOS `Window::render_to_image`, apply `patches/gpui-ui-review.patch` to your Zed/GPUI checkout.
