---
name: sedna-browser
description: >
  Use by default whenever a task on macOS needs a live browser: opening or
  operating websites, filling forms, uploading or downloading files, taking
  screenshots, extracting page data, running logged-in workflows, web app
  QA/debugging, or collaborating with the user on an open tab. Sedna is a
  native macOS browser with no built-in AI that works quietly in the
  background (`agents_quiet`) and runs multi-step JavaScript workflows in one
  call (`sedna run`).
metadata:
  version: "{{VERSION}}"
---

# Sedna (`sedna` v{{VERSION}})

Sedna is the person's macOS browser. Drive it with `sedna run` scripts (CLI) or the `script` tool of `sedna mcp`. If Sedna is not running, `sedna` starts it silently in the background. If `sedna --version` is not {{VERSION}} or this guide does not end with `[sedna-browser:skill] end of guide`, run `sedna skill` again.

## How to work

- **One script per step of the task, not one call per action.** Open, act, wait and read inside one script; branch with `if`/loops on what the page shows. A failure names the script line and the calls that completed, so fix that line and rerun.
- **Use a session from the first run:** `sedna run --session <id>` (or set `SEDNA_SESSION`) keeps variables and `Page` handles for the next run. A run without one loses its pages when it ends.
- **Reuse your page:** `orbit.open(url)` returns the tab already showing that address in your session instead of opening another; pass `new_tab: true` for a second copy. In later runs use the `Page` variable you kept.
- **Say what you want back:** end the script with the value (or `console.log` it). `snapshot()` and `read()` return strings. Results over 32 KB of JSON are cut off, so filter in the script.
- **Finish with `orbit.release()`** in your last script. `sedna session close <id>` ends the session.
- MCP: `sedna mcp` exposes 7 tools (`--full` for all, `--micro` for `script` only). Do the work in `script`; `open` with `then_snapshot: true` or `then_read: true` looks at an unknown page in one call. `sedna tools` lists every tool, `sedna call <tool> '{...}'` runs one.

## Spaces and profiles

- `orbit.open(url)` opens a quiet Space in the user's **Main profile** (signed in as they are) without switching their view. `profile: "ephemeral"` gives a clean logged-out profile; `profile_mode: "clone_space"` with `source_space_id` copies a Space's cookies into a throwaway one.
- `orbit.release({ summary })` closes your tabs and the Space. To hand results to the user: `orbit.release({ keep: [p.id] | "all", name, present: "notify" | "switch" | "silent", summary })`.
- To work in a Space or window the user already has open: `orbit.spaces()`, then `orbit.switchSpace(space, reason)` or `orbit.takeOver({ reason, window_id, space_id, tab_id })`.

## SDK (`sedna run`)

Globals: `orbit`, `Page`, `sleep(ms)`, `console.*`, `fs.*`, `env`, `cwd`, `findRef(snap, query)`, `findRefs`, `URL`, `OrbitError`. `orbit.help(topic?)` prints the full API (`orbit.help("network")`, `"cookies"`, `"space"`, ...).

```js
const p = await orbit.open("https://example.com");
const snap = await p.snapshot({ scope: "full" });      // string: '- button "Sign in" [ref=e4]' lines
await p.click("e4");                                     // a ref, or a locator: "text=Sign in", "role:button[name='Go']", "css:#q"

// A whole form in one call, keyed by label; answers what it filled and what the page said after submit
const r = await p.fill({ "Email": "ada@example.com", "Country": "Portugal", "Newsletter": "Weekly", "I agree": true },
                       { submit: "Create account" });
if (r.not_filled || r.errors) return r.text;            // "Not filled: Phone (not visible: open its tab ...)" / "Page error: ..."
await p.batch([{ tool: "click", args: { ref: "e4" } }], { mode: "auto" }); // mode: "auto" | "trusted" | "fast"

await p.waitForText("Saved");                            // waits instead of sleep()
await p.watch([{ kind: "network", value: "/api/save" }, { kind: "selector", value: ".done", state: "visible" }]);
const text = await p.read();                             // string

// Many pages: fetch the data instead of clicking through them
const apis = await p.apis();                             // endpoints the page called
const pages = await p.fetchAll([{ url: "/api/items?page=1" }, { url: "/api/items?page=2" }], { concurrency: 6 });

await orbit.release({ summary: "Done" });
```

- `page.apis()` / `network(action="apis")` list the endpoints a page called; `page.fetchAll(requests, { concurrency })` fetches many pages in the page's own signed-in session.
- `page.watch(...)` / `wait(for="watch")` race several conditions without polling.
- Forms: `page.fill` with labels, refs or locators, every field in one call (it opens tabs and steps itself); when the page confirms, stop; `then_snapshot: true` on `fill`, `click`, `type` and `page.batch` returns the page after the action.
- Saved scripts in `~/.sedna/skills/`: `sedna skill save|list|run|rm`, or `orbit.skill(name, params)` and `orbit.skills` in a script.
- WebMCP (`navigator.modelContext`): when the snapshot header shows `[webmcp: ...]`, use `page.webmcp.list()` and `page.webmcp.call(name, args)`.

## The person

- `agents_quiet` is on: Sedna never switches the person's Space or tab or raises windows while you work.
- For a login, 2FA or CAPTCHA, call `orbit.handOff(reason)` then `orbit.waitForControl()`, and tell the person to click Sedna's amber toolbar indicator. Never try to get past a CAPTCHA, an anti-bot check or a payment step yourself.
- Errors: `stale_ref` (the page changed: take a new snapshot), `paused` (the person took over: tell them and wait), `stopped` (they closed your Space), `refused`, `failed`. `sedna doctor` checks the setup.

[sedna-browser:skill] end of guide
