# gpui-pilot

Standalone UI inspection, guarded input dispatch, premultiplied overlay compositing, and MCP/JSONL review client for GPUI desktop apps.

Licensed under `MIT OR Apache-2.0`.

## Architecture

- `protocol`: Wire operations (`deny_unknown_fields`), guard tokens, snapshot ref exposure, semantic selector matching (`find`, `within`, `contains`, `disabled`), `diff`, and `matches`.
- `compositor`: Premultiplied RGBA layer compositing with offset & clipping support, plus base64 PNG encoding.
- `host` (macOS + `gpui` feature): `OverlaySurface`, `HostSurface`, and the `UiReviewHost` trait.
- `engine` (macOS + `gpui` feature): Scene inspection, 2D fallback hit-testing, guarded pointer/keyboard/text/scroll/drag/resize dispatch, and background PNG encoding.
- `client`: Unix-socket newline-delimited JSON-RPC client and stateful `Session` (`report.md`, `steps.json`, failure screenshots).
- `mcp`: Stdio MCP JSON-RPC 2.0 server framing (`initialize`, `notifications/initialized`, `tools/list`, `tools/call`).
- `gpui-pilot` binary: Interactive JSONL shell (default) or `--mcp` server.

## Usage

```sh
# Standalone tests without GPUI (works cross-platform)
cargo test --no-default-features

# Interactive JSONL shell
gpui-pilot --socket /path/to/app.sock --out target/ui-review

# Stdio MCP server
gpui-pilot --socket /path/to/app.sock --mcp --out target/ui-review
```

## Patching GPUI

To expose `Window::set_ui_review`, `Window::ui_review_frame`, `Window::ui_review_control`, `Window::ui_review_hit`, `Window::ui_review_input`, and macOS `Window::render_to_image`, apply `patches/gpui-ui-review.patch` to your Zed/GPUI checkout.
