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

## How to work (minimize turns — target 1-3 scripts per task)

Every extra script call costs a full model turn (~1.3s), far more than browser work.

1. **Always use a constant session from Call 1:** pass `session: "s"` (CLI: `sedna run --session s` or `SEDNA_SESSION=s`). Top-level variables like `const p = ...` persist across calls — reuse `p` directly (there is NO `Page.get()`). Without a saved variable, use `const [p] = await orbit.tabs()`. `orbit.open(url)` also returns an existing tab on that URL unless `new_tab: true`.
2. **Call 1 — open, inspect, and solve if possible:** If the page already has the data you need (tables, text, links, pagination), extract/fetch/compute the answer and call `await orbit.release()` in Call 1. Otherwise, never end a non-final script blind: return BOTH what you need to decide AND actionable controls/refs for the next step (e.g. `return { text: (await p.read()).slice(0, 4000), snap: await p.snapshot({ scope: "full" }) };` or DOM state from `p.eval(...)`).
3. **Batch all planned actions into ONE script:** Use JS `if`, loops, `Promise.all`, `p.apis()`, `p.eval`, and `findRef` inside one script — pagination loops, "Load more" loops, visiting multiple URLs in parallel, computing final counts/max/winners in JS (never return raw arrays to count manually), toggling controls, or chaining cascading/dynamic widgets inside the same script (`await p.click(trigger); const s = await p.snapshot({ scope: "full" }); await p.click(findRef(s, /.../));`) instead of ending the turn after every click. For multi-page HTML lists, check `p.apis()` first or fetch+parse inside `p.eval(async (urls) => { const dp = new DOMParser(); ... }, urls)` instead of fetching raw HTML into QuickJS and iterating regexes across turns. Filter/aggregate in JS (JSON over 32 KB is cut off).
4. **Conditional release inside your final script:** Never spend a separate turn just to call `release`. End your action/extraction script with a check that releases immediately when done:
   `if (doneOrConfirmed) await orbit.release(); return result;`
   (`sedna session close <id>` ends a CLI session.)
5. **Stop on the first clean result — never re-verify:** Once the page confirms an action or your script aggregated the complete dataset, release and answer immediately. Do NOT reload to check persistence, do NOT probe guessed URLs/endpoints, and do NOT dump HTML or run a second cross-check computation on data you already aggregated cleanly.
6. **MCP:** `sedna mcp` defaults to Slim mode (3 tools: `script`, `hand_off`, `wait_for_control`; `--full` for all 43, `--micro` for `script` only). `script` persists variables across calls on the same connection automatically. `sedna tools` lists every tool, `sedna call <tool> '{...}'` runs one.

## Spaces and profiles

- `orbit.open(url)` opens a quiet Space in the user's **Main profile** (signed in as they are) without switching their view. `profile: "ephemeral"` gives a clean logged-out profile; `profile_mode: "clone_space"` with `source_space_id` copies a Space's cookies into a throwaway one.
- `orbit.release({ summary })` closes your tabs and the Space. To hand results to the user: `orbit.release({ keep: [p.id] | "all", name, present: "notify" | "switch" | "silent", summary })`.
- To work in a Space or window the user already has open: `orbit.spaces()`, then `orbit.switchSpace(space, reason)` or `orbit.takeOver({ reason, window_id, space_id, tab_id })`.

## SDK (`sedna run`)

Globals: `orbit`, `Page`, `sleep(ms)`, `console.*`, `fs.*`, `env`, `cwd`, `findRef(snap, query)`, `findRefs`, `URL`, `OrbitError`. `orbit.help(topic?)` prints the full API (`orbit.help("more")`, `"network"`, `"cookies"`, `"space"`, ...).

**Common pitfalls (avoid error turns):**
- `p.url` and `p.title` are **string properties**, NOT functions (never `p.url()`).
- `p.press("Escape")` sends keys (there is NO `p.key()`).
- `await orbit.tabs()` / `await orbit.pages()` are **async** (must `await`).
- `p.fetchAll(reqs, opts)` accepts URL strings or `{ url, method?, body? }` objects and returns `{ results: [{ status, ok, url, body, text(), json() }] }` — iterate `res.results`, and read the plain string `r.body`. Inspect 1 sample `r.body` or current page DOM before writing HTML regexes.
- **Whole-form `p.fill` & password inputs:** `p.fill({ "Label": val, ... }, { submit: "Button" })` takes human labels AND opens ALL hidden tabs/steps automatically — put **EVERY** field from the user's goal (even fields on tabs you haven't opened yet!) into that ONE call. Note: `: [hidden]` on password inputs in snapshots only masks the secret value — they are normal fillable fields (never dump HTML or click tabs manually to find them). 2-arg `p.fill(targetOrLabel, text)` also resolves labels and clears first; `p.type(target, text)` appends without clearing.
- **No Playwright-only selectors/methods:** Never use `:has-text(...)` CSS pseudo-selectors or `p.$()` — use standard CSS, plain visible text in `p.click("Next")`, or `p.eval(() => ...)`. The script is NOT a page DOM: put DOM code in `p.eval(() => ...)` (alias `p.evaluate`).
- **No `sleep()` or `setTimeout()` after `open`, `click`, or `fill`**: `open` waits for load, `read`/`snapshot`/`eval` after `click` auto-wait for network idle, and `read` auto-waits for `Loading…`/`Searching…`. Use `p.waitForText(...)` or `p.waitForSelector(...)` only for explicitly delayed UI.

```js
// 1. Open + recon (always return both text and full snapshot if another turn is needed)
const p = await orbit.open("https://example.com");
const [text, snap] = [await p.read(), await p.snapshot({ scope: "full" })];

// 2. Click by ref, visible text, snapshot line, or CSS selector
await p.click("e4");                                     // or "Sign in", "role:button[name='Go']", "#save"
await p.press("Escape");

// 3. Whole form in one call (opens hidden tabs/steps/details automatically)
const r = await p.fill(
  { "Email": "ada@example.com", "Plan": "Pro", "Agree": true },
  { submit: "Submit" }
);
if (r.submitted && !r.errors && !r.not_filled) { await orbit.release(); return r; }

// 4. Dynamic/cascading widgets: chain open/fill + pick (or in-script snapshot) in ONE script
await p.click(dropdownRef); await p.click("Dark mode");
await p.fill(comboRef, "Tokyo"); await p.click("Tokyo");
await p.click("Next");
const s2 = await p.snapshot({ scope: "full" });
await p.click(findRef(s2, /confirm/i) || "Confirm");

// 5. Dialogs (alert/confirm/prompt): arm before click, pass { dialog: "accept" } to fill's submit, or answer an open one with p.dialog(true)
p.once("dialog", d => d.accept());
await p.click("Confirm");

// 6. Bulk pages / multi-URL / large tables: parse with DOMParser in p.eval (no regex trial-and-error) + release
const total = await p.eval(async (urls) => {
  const dp = new DOMParser(); let n = 0;
  for (const u of urls) { const d = dp.parseFromString(await (await fetch(u)).text(), "text/html"); n += d.querySelectorAll("tr").length; }
  return n;
}, urls);
await orbit.release({ summary: "Done" });
return total;
```

- `page.apis()` / `network(action="apis")` list endpoints a page called; `page.fetchAll(requests, { concurrency })` fetches many pages in the page's session (returns `{ results }`); `page.watch(...)` / `wait(for="watch")` race several conditions without polling.
- Forms & batch: `page.fill` with labels/refs/locators fills every field in one call (opens tabs/steps itself); `page.batch(steps, { mode })` (`"auto" | "trusted" | "fast"`) runs low-level steps in one round trip; `then_snapshot: true` on `fill`, `click`, `type`, and `page.batch` returns the snapshot after acting.
- Saved scripts in `~/.sedna/skills/`: `sedna skill save|list|run|rm`, or `orbit.skill(name, params)` and `orbit.skills` in a script.
- WebMCP (`navigator.modelContext`): when the snapshot header shows `[webmcp: ...]`, use `page.webmcp.list()` and `page.webmcp.call(name, args)`.

## The person

- `agents_quiet` is on: Sedna never switches the person's Space or tab or raises windows while you work.
- For a login, 2FA or CAPTCHA, call `orbit.handOff(reason)` then `orbit.waitForControl()`, and tell the person to click Sedna's amber toolbar indicator. Never try to get past a CAPTCHA, an anti-bot check or a payment step yourself.
- Errors: `stale_ref` (the page changed: take a new snapshot), `paused` (the person took over: tell them and wait), `stopped` (they closed your Space), `refused`, `failed`. `sedna doctor` checks the setup.

[sedna-browser:skill] end of guide
