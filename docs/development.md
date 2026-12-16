# Developing Sedna

[Documentation index](README.md) · [Project overview](../README.md) ·
[Agent internals](agents.md) · [Releases](release.md)

## Build and run

Start in the repository root on macOS with Command Line Tools and rustup.
[rust-toolchain.toml](../rust-toolchain.toml) pins Rust, rustfmt and Clippy.

```sh
brew install cmake ninja just
just doctor       # checks the prerequisites
bash scripts/vendor-gpui.sh  # once per fresh checkout, if vendor/zed is absent
bash scripts/vendor-gpui.sh --sync-patches  # apply missing patches to an existing vendor/zed
just run          # builds, assembles target/bundle/orbit-browser.app, opens it
```

| | Why | How |
|---|---|---|
| cmake, ninja | building `libcef_dll_wrapper` | `brew install cmake ninja` |
| GPUI | a pinned copy of Zed in `vendor/zed` | [vendoring script](../scripts/vendor-gpui.sh) and [patches](../patches/) (including `gpui-apple-shader-path.patch`, which keeps `gpui` out of `gpui_apple`'s build-dependencies) |
| CEF binaries (~500MB) | downloaded into `$CEF_PATH` by `cef-dll-sys` on the first build | automatic |

**Xcode.app is not required to build.** gpui's `runtime_shaders` feature hands
shader source to Metal at runtime, so `xcrun metal` is not needed. Signing is
another matter, see [docs/release.md](release.md).

On macOS you **must go through the bundle**. CEF locates
`Contents/Frameworks/Chromium Embedded Framework.framework` and
`Contents/Frameworks/<name> Helper.app` through the bundle layout, so a bare
executable from `cargo run` cannot start.

`just run` shares the regular Sedna profile. For an optimized build with a
separate profile and sockets, use the [local preview](#local-preview).
Read [The Keychain](release.md#the-keychain) before switching an existing
profile between a development build and a Developer ID build.

If building `libcef_dll_wrapper` fails with `fatal error: 'atomic' file not found`,
a stale libc++ in `/Library/Developer/CommandLineTools/usr/include/c++/v1` is
shadowing the complete one in the SDK. The `justfile` works around it through
`CXXFLAGS`, but the real fix is reinstalling the Command Line Tools.

## How the page fits in

`crates/gpui-cef` is the engine layer. `Webview` is a gpui entity, so it goes in a
layout like anything else, while CEF keeps a native `NSView` on the laid-out rect
and `platform/cef/native.rs` rounds its corners.

The cost of a native view is that **gpui cannot draw over the page**. Anything
shown above it has to be a strip that pushes the page down, a panel window like
the command bar's, or the sidebar.

`ORBIT_OSR=1` still renders off-screen and draws the page as a gpui element, through
shared IOSurfaces with `ORBIT_CPU_FRAMES=1` as the slower fallback. It is the old
default, kept as an option, and `platform/cef/ime.rs` and `copy.rs` serve only it.

### Settings for development

| Variable | Effect |
|---|---|
| `ORBIT_DEBUG_PORT=9229` | Opens Chrome DevTools on that port. Off by default, as any local process could then drive the browser. |
| `ORBIT_DEV_BACKGROUND=1` | Opens the window behind whatever is in front. |
| `ORBIT_DOWNLOAD_DIR` | Where downloads go, instead of `~/Downloads`. |
| `GPUI_CEF_LOG` | A file for CEF's log. Chromium's CHECK failures land here. |
| `HOME` | Pointing it at a scratch folder gives a throwaway profile. |
| `RUST_LOG` | The app's own logging, on stderr. |

These, `ORBIT_DEV_*`, `ORBIT_OSR`, `ORBIT_CPU_FRAMES` and the `GPUI_CEF_*`
switches (`GPUI_CEF_NO_SANDBOX`, `GPUI_CEF_FAKE_MEDIA`, `GPUI_CEF_INPUT_TRACE`)
work in dev and ad-hoc builds only. A signed release (`xtask release --signed`)
ignores all of them except `RUST_LOG` and `HOME`, `GPUI_CEF_LOG` included (it
would let whoever launches the app choose where CEF writes), and ignores
Chromium switches on its own command line too, such as `--remote-debugging-port`
or `--load-extension`: anyone able to start the app could otherwise read every
session in the profile. `app/src/dev.rs` decides.

The profile lives in `~/Library/Application Support/Sedna/`.
Before Sedna the browser was called Bark Browser, then Orbit Browser. Sedna
keeps its own `Sedna` profile folder so it does not collide with an existing
Orbit Browser installation (`app/src/brand.rs`).

## Extensions

Chrome extensions (Manifest V3) run in Sedna's ordinary tabs. CEF's docs suggest
this cannot work: windowed pages on macOS are forced to Alloy style, and the old
CEF extension API is gone. But CEF always boots Chrome's layer now, so
Chromium's extension system is there, and most of its APIs work on Alloy pages.
What it cannot do is anything that goes through a tab strip or toolbar, which
Alloy pages have none of: `chrome.tabs.query` returns nothing, there is no
current window, and `action.onClicked` never fires.

- `app/src/extensions.rs` installs. Chromium loads extensions only from folders
  and forgets them at exit, so each lives in `Extensions/` in the profile,
  and all are passed as `--load-extension` at launch. The folder is a copy of
  the original with the bridge added.
- `app/src/extensions/shim.js` is the bridge: it runs first in the extension's
  pages and service worker and fills in `tabs`, `windows`, `action` and so on
  from the browser's state. `host.js` is a hidden page per extension, the
  browser's way in. Events travel as runtime messages because those wake a
  sleeping worker.
- `app/src/browser/extensions.rs` is the running side: the puzzle button and its
  list, popups, install prompts, and tab events (found by comparing tabs after
  each change).
- `app/src/extensions/manage.*` is the Manage Extensions page. `chrome://extensions`
  is blocked in Alloy, so this is a page of Sedna's own `orbit-core` extension in
  an ordinary tab, shown as `sedna://extensions`. It talks to the hub through
  `core.js`.
- Each space on a profile of its own has its own extensions, with their own
  data, as in Arc. `Extensions/spaces.json` says which profiles have
  which extension and whether it is on in each. Chromium loads every
  extension into every profile, so there is a hub per profile, with Sedna's
  own extension's page in that profile turning off what it does not have,
  and the bridge, popups and tab ids in that profile too.
- Turning an extension off goes through `chrome.management.setEnabled`, which
  keeps its data. Chromium forgets that at exit, so one off everywhere is left
  out of `--load-extension`, and loaded over the pipe if turned back on.
- The pipe only reaches the main profile. An extension added to a space on
  another profile starts there with the next launch, and Sedna offers to
  restart. The Web Store's own install button is greyed out in every profile
  (`page_scripts/web_store.js`), so installs come through Sedna: the same
  script puts a button of Sedna's over it, in the colors of the tab's space,
  which fetches the extension the page's address names and asks, as Chrome
  does, in a prompt of Sedna's over the page that the page cannot reach
  (`browser/extensions/store_page.rs`, `install_prompt.rs`). It is
  the only way in from the store: if the store's markup changes so the button
  cannot be found, the store's own stays greyed until the script is fixed.
- Chromium tells an extension loaded at launch that it was just installed, every
  launch. The shim keeps the version it last saw in the extension's cache
  storage and passes that on as an update, or not at all.
- `platform/cef/devtools_pipe.rs` installs and removes without a relaunch, over
  `--remote-debugging-pipe` held inside the process: no port is open. The pipe
  alone sets `navigator.webdriver`, which breaks Google sign-in, so
  `--disable-blink-features=AutomationControlled` must stay with it.
- `CefBrowser::GetIdentifier` is **not** the `tabId` for Alloy pages, despite its
  docs. The real one comes from `chrome.debugger.getTargets()`, called by a
  built-in extension (`orbit-core`, the only one with that and `management`),
  matched through each page's DevTools target id.

`app/src/extensions/SECURITY.md` says what the bridge trusts and what it does not. Calls
are checked in the browser against what each extension's manifest declared, and
Web Store packages are checked against their RSA signature.

`activeTab` is the browser's own doing where it can be: pressing an extension
shows it that tab's address and lets it capture it. Chromium only grants the
rest from a toolbar Alloy pages lack (`Extensions.triggerAction` needs a Chrome
window as well), so an extension with `activeTab` and `scripting` gets every
site, and the install prompt says so.

Not there yet: Manifest V2 (Chromium refuses it, and adding one from a folder
offers uBlock Origin Lite and Cookie-Editor in place of uBlock Origin and
EditThisCookie), `permissions.request` for anything not granted at install, a
new icon from `action.setIcon`, and moving a window with `windows.update`.

To try one without a mouse: `ORBIT_DEV_EXTENSION=<folder>`,
`ORBIT_DEV_STORE_EXTENSION=<id>`, `ORBIT_DEV_EXTENSION_OFFER=<folder>`,
`ORBIT_DEV_EXTENSION_PRESS=<name>`, `ORBIT_DEV_EXTENSION_REMOVE=<name>`,
`ORBIT_DEV_EXTENSIONS_MENU=1`, `ORBIT_DEV_EXTENSIONS_CLUSTER=1` (or `replay`), `ORBIT_DEV_MANAGE_EXTENSIONS=1`.

## Calls (camera, microphone, screen)

Alloy-style CEF browsers have no permission UI and deny `getUserMedia` by
default, so Sedna answers device requests itself
(`platform/cef/media.rs`, `app/src/browser/meeting.rs`):

- A request shows as a strip above the page. "Allow" is remembered per site in
  `site-permissions.json` next to the profile (camera and microphone only;
  screen sharing asks every time, with Sedna's own source picker, since CEF has
  none). "Block" applies once.
- A tab capturing the camera or microphone shows a red mark in its row.
- Leaving a call's tab, for another tab or space, pops the call out into a
  small floating window above every app (`CallWindow`): the page itself, with
  mic, camera, back-to-tab and hang-up buttons. The windowed page moves
  between gpui windows (`Webview::move_to_window`). The mic and camera buttons
  press the call page's own buttons, found by their labels (Meet's
  `data-is-muted`, Zoom's and Teams' aria-labels).

To try it without real devices or the OS permission dialog:

```sh
GPUI_CEF_FAKE_MEDIA=1 ORBIT_DEV_CALL=https://webrtc.github.io/samples/src/content/getusermedia/gum/ \
  target/bundle/orbit-browser.app/Contents/MacOS/orbit-browser
```

`ORBIT_DEV_CALL` opens the page, allows what it asks for, then opens a second tab
so the call pops out. `ORBIT_DEV_BACKGROUND=1` keeps the window from
taking focus. Pointing `HOME` at a scratch folder gives a throwaway profile.

## Testing and typechecking

Run these from the repository root. The [justfile](../justfile) defines the
commands. When writing a test, fixture, benchmark or workflow, follow the
[testing and harness rules](../.agents/rules/testing-and-harness.md).

### Fast local checks

```sh
just check                           # cargo check --workspace while editing
just v                               # diff-aware, cached fast checks (fmt/clippy/test/python)
just v --app                         # also bundle & run impacted smoke/agent checks
just v --dry-run                     # inspect what `just v` would run for current diff
just fmt-check && just clippy && just test   # explicit full static checks
```

`just v` inspects uncommitted changes and the branch diff against `origin/main`,
skips untouched crates, and caches passing working-tree fingerprints under
`target/verify-cache/` (use `--no-cache` or `--all` to bypass). `just fmt-check`
leaves the vendored Zed workspace alone. Avoid `cargo fmt --all`.
Clippy checks all workspace targets with warnings as errors. `just test` runs
the Rust workspace tests and discovers Python contract tests under `scripts/`.
To narrow a failure, run the relevant command directly.

```sh
cargo test -p orbit-agent --test docs_tools
cargo test -p xtask
python3 -m unittest discover -s scripts -p 'test_*.py'
```

### Browser and agent checks on macOS

Rebuild after changing the app or CLI. Keep the screen unlocked and run the
suites one at a time. Concurrent instances can interfere with fullscreen,
external links and frame capture. By default the harnesses start the dev
bundle with a temporary home and local fixtures. Developer ID releases
ignore the hooks these tests need.

```sh
just bundle && just smoke            # CDP, browser commands and saved state
just verify --out target/verify.json # MCP, CLI, Spaces and OSR pixels
just verify --leak                    # also sample process-tree RSS and orphan hosts
just verify --sleep                   # also test tab and Space sleep, about 10 minutes
```

Use `--list` for the current check IDs. Smoke takes comma-separated IDs.
Verify takes one ID per flag. The same convention applies to `--skip`.
Both suites reject unknown IDs and filters that select no checks before
launching the browser. If every selected check skips at runtime, the
command fails and the report lists the skip reasons. Check the report
for individual skips even when the command succeeds.

```sh
just smoke --list
just smoke --only target-blank,cmd-click
just verify --list
just verify --only osr-screenshot --only agent-trusted-click-pipeline
just verify --only quiet-space-handoff --only tab-freeze-usability
just verify --only cycle-leak-probe
```

`just verify --live` uses a running browser and can change its tabs.
Some checks need an isolated instance and will skip in live mode. Keep the
default isolated run for regression testing. If a socket path exceeds the
macOS limit, use a short temporary root, e.g. `TMPDIR=/private/tmp just verify`.

### Local preview

`just preview` builds an optimized, ad-hoc signed app with separate app
and helper IDs. It uses `~/Library/Application Support/Sedna Preview` for
the profile and sockets. Downloads and user-level skills can still be shared.
Open the app from `target/preview/` for manual testing. Quit it before running
the automated suites against that same bundle.

```sh
just preview
p="target/preview/Sedna Preview.app"
"$p/Contents/MacOS/sedna" doctor --json
just smoke --bundle "$p" --out target/preview/smoke
just verify --bundle "$p" --out target/preview/verify.json
```

For performance work, use `just bench-agent --list` to select scenarios and
`just perf-space` for Space switching. Both accept `--bundle "$p"` and
`--out <file.json>`. Keep the build, workload and machine conditions with
the results. [Benchmarks](benchmarks/README.md) also covers the separate
external-agent task benchmark, which can incur API charges.

### Local verification and release checks

Automatic GitHub Actions build CI (`ci.yml` and `nightly.yml`) has been retired
so solo macOS iteration has zero remote queue wait; only the daily CEF version
watch (`.github/workflows/cef-watch.yml`) remains.

Use `just v` (and `just v --app` for impacted real-browser checks) during daily
development. Before a release or tag, run
[`just preflight`](release.md#preflight) (or `just preflight --full` to run the
full agent suite with `--leak`) locally on the clean commit. Run `just smoke`
and `just verify` separately when doing broad agent, Space, or rendering work.

### The smoke test

`scripts/smoke_test.py` needs only Python's standard library. It launches a bundle
with a throwaway `HOME` and Downloads folder, serves a local test site, and drives
pages over CDP through links, downloads, fullscreen, HTTP auth and a renderer crash
(media codec checks live separately in `scripts/codec_check.py`).

It also checks what Sedna itself does around the pages, by two means. It runs
commands from the command bar's table, the way the welcome page's buttons do,
through the hidden page of Sedna's own extension. And it reads what Sedna saves in
the throwaway profile: `session.json` for windows and tabs, `ui-preferences.json`
for spaces and pins, `settings.json`. That covers pinning, closing and reopening
tabs, new and private windows, Sedna's own pages, reader mode, zoom, Picture in
Picture, a second launch, links from other apps and the space they are routed to.
The last checks kill the app, quit it and start it again, to see tabs come back.

It prints a table and exits non-zero on a regression. Checks listed in
`EXPECTED_FAILURES` show as `xfail`, never as a pass, and one that starts passing
shows as `FIXED` until it is taken off the list. A skipped check does not fail
the run. See `target/smoke/results.json` and the logs beside it, or pass
`--out <directory>` to keep a separate run.

### Native UI checks

After `just bundle`, run `just ui-review` for an isolated JSONL session or
`just ui-review --check --same-title` for native interaction checks. The
underlying engine lives in the decoupled `crates/gpui-pilot/` crate (which
also ships the native `gpui-pilot` CLI and `--mcp` stdio server, and can be
exported standalone via `bash scripts/export_gpui_pilot.sh <target-dir>`). See
the [UI review guide](ui-review.zh-CN.md) and the
[Codex review skill](../.agents/skills/sedna-ux-review/SKILL.md).

GPUI is outside the CDP page tree. Smoke can infer a prompt from the page
getting shorter, but cannot inspect a toast or a panel window.
Each command run is in the app's log as `command: <name>`, and with
`RUST_LOG=debug` each toast as `toast: <text>`.
Chromium can treat a covered window as hidden, so on a Mac in use keep it in view.

For changes to the address bar, sidebar, overview or split panes, exercise
keyboard focus, text composition, Esc and pointer targets in a real window.
Record what you checked separately from CDP and OSR results. See the
[macOS accessibility guide](native-ui-access.zh-CN.md) for the preview,
Accessibility Inspector and host permissions.

## Releasing

See [release preflight](release.md#preflight), [local ad-hoc builds](release.md#the-ad-hoc-path)
and [Developer ID setup](release.md#what-you-have-to-do-once).

## Current limits

- **No H.264, AAC or HEVC** with stock CEF, see [docs/codecs.md](codecs.md).
  Widevine is not there: it takes a licence from Google. Streaming sites (Netflix,
  Disney+ and so on, `app/src/browser/engines.rs`) open in WebKit instead, the
  engine macOS has, where their video plays with FairPlay. Such a tab has its
  own sign-ins and no extensions.
- **Development and ad-hoc builds** use the mock Keychain with a fixed key
  and have no updater. Use test accounts and a throwaway profile.
- **Passkeys** need an entitlement from Apple, see [docs/release.md](release.md#passkeys).
- **Alloy-style pages.** Windowed pages on macOS are forced to CEF's Alloy style, so
  there is no Chrome UI to fall back on, and `chrome://history`, `settings` and
  friends are refused.
- **macOS is the only supported platform.** Sedna targets macOS only; Windows
  and Linux ports are not maintained.

## Implementation notes (the mines that were stepped on)

gpui and CEF both assume they own the foundations of the application. The five
rules that keep them coexisting (NSApp init order, `CefAppProtocol`, the 60Hz
`CFRunLoopTimer` pump, the helper's `cef_sandbox_initialize`, and the `Rc`
`Runtime` handle) are listed, with what breaks without each, under
"Non-Negotiable Architecture Invariants" in [AGENTS.md](../AGENTS.md). Two symptoms
worth knowing: a missing sandbox call shows only as a "GPU process exited
unexpectedly" line, and pumping CEF from gpui's foreground executor deadlocks,
because that executor ticks only every one to five seconds while idle.

## Layout

```
app/                    the browser
  src/main.rs           startup: CEF around gpui, the Engine global
  src/browser.rs        the window
  src/browser/          the window's features, as further impl blocks (splits, spaces overview, agent window, …)
  src/agent/            agent socket server, snapshot/page engine, MCP tool handlers
  src/browser_import/   multi-browser & cookie importers (Chrome, Arc, Dia, Edge, Brave, Firefox, Zen, Safari)
  src/cli.rs            cli.sock for `sedna import` and gated development checks
  src/extensions/       the orbit-core extension and the extension bridge
  src/updates.rs        Sparkle
  src/bin/helper.rs     CEF's child process (including agent_renderer.js SHM bridge)
crates/orbit-agent/     the `sedna` CLI, MCP server, socket protocol, and QuickJS-NG (`rquickjs`) script runtime
crates/gpui-cef/        the engine layer
  src/page.rs           public types
  src/platform/cef/     the CEF backend, with macOS integration below
    capture.rs          zero-copy OSR IOSurface screenshot capture
    devtools_ffi.rs     per-tab in-process DevTools FFI transport
    renderer_bridge.rs  browser-to-renderer SHM IPC bridge
    handlers.rs         CEF-side callbacks
    page.rs             dialogs, auth, context menu, downloads, find
    media.rs            permission prompts
    native.rs           the page's NSView
    nsapp.rs            retrofit CefAppProtocol onto NSApp
    pump.rs             drive CEF from a CFRunLoopTimer
xtask/                  bundling, release, signing, notarizing, installing
  entitlements/         one file per kind of process
  updates.json          the update feed and public key
scripts/                smoke test, agent E2E & benchmark harness, codec build, gpui vendoring
docs/                   agents, benchmarks, release, and codec routines
```

