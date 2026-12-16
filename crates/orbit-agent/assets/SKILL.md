---
name: sedna-browser
description: >
  Use by default on macOS whenever a task needs a live browser — especially
  signed-in sites using the user's real cookies and profile, interactive web
  apps, form or file workflows, QA/debugging, or delivering live pages back to
  the user (not just public web search). Sedna is a native macOS browser with no
  built-in AI that runs quietly in the background (`agents_quiet`) and executes
  multi-step JavaScript workflows via `sedna run`.
metadata:
  version: "{{VERSION}}"
---

# Sedna (`sedna` v{{VERSION}})

Sedna is the person's macOS browser. Drive it with `sedna run` (CLI) or the `script` tool of `sedna mcp`; if Sedna is not running, `sedna` starts it silently in the background. If `sedna --version` is not {{VERSION}} or this guide does not end with `[sedna-browser:skill] end of guide`, run `sedna skill` again.

## Working with the person and Spaces

- **`agents_quiet` is on:** work quietly in the background without switching the user's Space or raising windows.
- **Profiles:** `orbit.open(url)` opens a quiet Space in the user's **Main profile** (sharing real logins and cookies). Use `profile: "ephemeral"` for a clean logged-out session, or `profile_mode: "clone_space"` with `source_space_id` to copy a Space's cookies into a throwaway Space.
- **Continuity and existing tabs:** keep one Space per ongoing user goal across follow-up turns rather than opening duplicates. To collaborate in a Space or tab the user already has open, inspect `orbit.spaces()` and call `orbit.switchSpace(space, reason)` or `orbit.takeOver({ reason, window_id, space_id, tab_id })`.
- **Delivery (choose based on the task):**
  - Pure lookup or finished background task: `orbit.release({ summary })` closes your temporary tabs and Space.
  - Research pages, drafts, comparisons, or anything the user may want to view or finish: `orbit.release({ keep: [p.id] | "all", name, present: "notify" | "switch" | "silent", summary })` hands a persistent Space to the user.
- **Human boundary & judgment:** you are acting inside the person's real browser and accounts. Use your judgment on consequential or irreversible actions (sending messages, deleting data, payments, sensitive account changes): confirm first or prepare the draft/state and hand off the Space when appropriate.
- For login, 2FA, CAPTCHA, permission prompts, or payment steps, never try to bypass them — call `orbit.handOff(reason)`, tell the user clearly what to do (they can click Sedna's amber toolbar indicator or switch to the Space), and end the turn to wait for their reply. Use `orbit.waitForControl()` only when a script truly needs to wait in place.
- Errors: `stale_ref` (page changed — take a fresh snapshot), `paused` (user took over — tell them and wait), `stopped` (user closed your Space), `refused`, `failed`.

## Driving pages

- **Persistent sessions:** use a constant session (`sedna run --session s` or `SEDNA_SESSION=s`; automatic in MCP `script`) so `Page` handles (`const p = ...`) and variables persist across calls — reuse `p` directly instead of re-opening the same URL.
- **Batch naturally:** combine planned sequential steps, loops, `Promise.all`, `p.eval`, and `findRef` inside one script when you already know what to do; return enough context (`p.read()`, `p.snapshot()`, or `p.eval(...)`) to decide the next step cleanly.
- **Pick the right surface:**
  - Standard DOM pages: prefer `p.snapshot()`, `p.read()`, `p.click()`, `p.fill()`, `p.eval()`, `p.apis()`, and `p.fetchAll()`.
  - Canvas, rich-text editors, spreadsheets, maps, or visual verification: use `p.screenshot()` with mouse/keyboard (`orbit.help("mouse")`). On rich editors, validate a small edit before scaling up.
- **Verify honestly:** action receipts confirm dispatch, not every downstream page change. If an action does not produce the expected result, inspect the current page before retrying; once the page clearly reflects the goal, stop.

## SDK & progressive discovery

Globals: `orbit`, `Page`, `sleep(ms)`, `console.*`, `fs.*`, `env`, `cwd`, `findRef(snap, query)`, `findRefs`, `URL`, `OrbitError`.

**Core pitfalls:**
- `p.url` and `p.title` are properties, not functions; `p.press("Escape")` sends keys (no `p.key()`); `await orbit.tabs()` / `await orbit.pages()` are async.
- Scripts run in QuickJS, not the page DOM: put DOM code in `p.eval(() => ...)`, and use standard CSS, visible text, or `role:...` targets (no Playwright-only `:has-text(...)` or `p.$()`).
- `p.fill({ "Label": val }, { submit? })` fills multi-control forms (including hidden tabs/steps) by label; 2-arg `p.fill(target, text)` clears first while `p.type` appends. `p.fetchAll(...)` returns `{ results }` where `r.body` is a string.
- `open`, `click`, `fill`, and `read` auto-wait for load/idle, so prefer `p.waitForText(...)` / `p.waitForSelector(...)` over fixed `sleep()`.

```js
// 1. Open in Main profile, inspect, and either close or hand over a persistent Space
const p = await orbit.open("https://example.com");
const summary = await p.eval(() => ({ title: document.title, links: document.querySelectorAll("a").length }));
// Pure lookup -> await orbit.release({ summary: "Checked page" });
await orbit.release({ keep: [p.id], name: "Example", present: "notify", summary: "Ready for review" });
return summary;
```

```js
// 2. Form fill + dialog handling, with hand-off if human input is required
p.once("dialog", d => d.accept());
const r = await p.fill({ "Email": "ada@example.com", "Plan": "Pro" }, { submit: "Continue" });
if (/captcha|2fa|sign in/i.test(await p.read())) {
  await orbit.handOff("Complete verification in Sedna, then reply to continue.");
  return { handedOff: true };
}
return r;
```

- Run `orbit.help(topic?)` for less common APIs (`"more"`, `"mouse"`, `"network"`, `"cookies"`, `"upload"`, `"cdp"`, `"webmcp"`, `"space"`, `"task"`, `"skill"`). Personal reusable scripts live in `~/.sedna/skills/` (`sedna skill save|list|run|rm`, `orbit.skill(name, params)`).
- `sedna mcp` defaults to Slim mode (`script`, `hand_off`, `wait_for_control`; `--full` for all 43, `--micro` for `script` only). `sedna doctor` checks setup.

[sedna-browser:skill] end of guide
