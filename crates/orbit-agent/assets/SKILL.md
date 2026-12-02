---
name: orbit-browser
description: Control Orbit Browser via its local BYO-Agent MCP server (`orbit mcp`) and QuickJS script runner (`orbit run`).
---

# Orbit Browser (`orbit` v{{VERSION}})

Orbit is a local-first macOS desktop browser with **zero built-in AI**. External agents connect to it over local Unix sockets (`agent.sock` for MCP/scripts, `cli.sock` for `orbit import` and `orbit status`).

## Prerequisites & Diagnostics

1. Enable **Settings › Experimental › Let agents use Orbit** before using `orbit mcp`, `orbit run`, or `orbit call`.
2. Run `orbit doctor` (or `orbit status`) to verify:
   - `orbit` binary is in `PATH` (`orbit install-cli` if missing)
   - Orbit Browser is running and `cli.sock` responds
   - `agent.sock` exists with `0600` permissions
   - MCP client configs are wired (`orbit setup-mcp`)
   - Active `orbit run --session <id>` daemons and their `0600` `.log` files

## MCP Tools (`orbit mcp` — 38 Tools)

- **Navigation & Tabs**: `open`, `tabs`, `navigate`, `close_tab`
- **Observation**: `snapshot`, `read`, `screenshot`, `console`, `network`, `pdf`
- **Interaction**: `click`, `type`, `paste`, `press`, `select`, `hover`, `scroll`, `mouse`, `drag_and_drop`, `upload`, `dialog`, `wait`, `batch`
- **Page & Browser State**: `eval`, `fetch`, `cookies`, `downloads`, `wait_for_download`, `set_audio_muted`, `cdp`
- **Spaces, Handoff & Tasks**: `spaces`, `switch_space`, `take_over`, `hand_off`, `wait_for_control`, `task`, `release`
- **Scripting**: `script`

Standard interaction loop:
1. Call `open` (uses Main profile by default, or `profile: "isolated"` for a clean logged-out profile).
2. Call `snapshot` to get element refs (`e12`, etc.).
3. Act with `click`, `type`, `paste`, `select`, `hover`, `scroll`, or `batch`, then take a fresh `snapshot` (`stale_ref` means the page changed).

## QuickJS Script Runner (`orbit run`)

Run multi-step workflows in a single call using Orbit's embedded QuickJS-NG runtime:

```sh
orbit run -e 'const p = await orbit.open("https://example.com"); return await p.snapshot();'
orbit run --session work -e 'const p = await orbit.open("https://github.com");'
orbit run --session work -e 'await p.click({ ref: "e4" });'
orbit session list
orbit session close work
```

Use `--session <id>` to persist top-level bindings and `Page` handles across invocations. Session host stderr is logged to `<session-socket>.log` (`0600`).

## Spaces, `take_over` vs `switch_space`, and Quiet Mode

- **`switch_space`**: moves your agent workspace to a Space the user has granted access to (`Allowed` or `Ask first`). Spaces default to `No access`.
- **`take_over`**: claims an existing user Space directly while protecting pre-existing user tabs (`TabOrigin` guard).
- **`hand_off` / `wait_for_control`**: pauses for the user to complete login, 2FA, or CAPTCHA, then resumes.
- **`release`**: finishes a task, optionally keeping the Space open with a summary.
- **Quiet background mode** (`agents_quiet`, on by default in Settings › Agents): agents work silently without switching the user's active space/tab or raising windows.

## Browser Import (`orbit import`)

`orbit import` works whenever Orbit Browser is running (Experimental Agents does **not** need to be enabled):

```sh
orbit import list
orbit import --browser chrome --profile Default --only cookies,bookmarks
```
