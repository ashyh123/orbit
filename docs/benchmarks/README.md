# Benchmarks

The numbers under "How it performs" on the website, and how they were made.
`scripts/bench.py` runs them. Each file here is what one run wrote, every
reading and not only the medians.

## What is on the website

| Median | Sedna | Chrome | Brave | Safari | Zen | Dia | Arc |
|---|---|---|---|---|---|---|---|
| Launch, to a window on the screen | 0.21 s | 0.43 s | 0.43 s | 0.84 s | 0.98 s | 1.26 s | 2.55 s |
| Memory at rest | 464 MB | 480 MB | 222 MB | 285 MB | 858 MB | 478 MB | 933 MB |
| What ten sites add | 1,494 MB | 1,663 MB | 1,730 MB | 1,104 MB | 1,998 MB | 2,082 MB | 2,188 MB |

Sedna is the quickest to a window by some way. It is not the lightest: Brave
takes half as much at rest, and Safari less both at rest and with the ten
sites.

Measured on 24 and 25 November 2026 on a MacBook Pro (M3 Pro, 18 GB, macOS
26.6.2): Sedna 0.1.1, Chrome 158, Brave 158, Safari 26.6.2, Zen 1.23.4b, Arc
1.174.3 and Dia 1.58.2.

## How

- **Launch** is from when the process began, as the kernel recorded it, to
  when a window of its own was first on the screen. The median of seven
  starts, after one that is not kept. The starts are a few seconds apart, so
  these are warm starts: 45 seconds apart, Sedna took about twice as long, and
  the others were not measured that way.
- **Memory** is the browser's process and every process it started, added up
  with `footprint`, which is what Activity Monitor shows as Memory. The median
  of three.
- **Memory at rest** is with one small page open (example.com), twenty
  seconds after the window appeared (`2026-11-25-at-rest-same-page.json`). The
  first runs gave the others a blank tab, and Sedna, which opens its home page
  when it is given nothing, a loaded one. It made little difference (Sedna
  452 MB then and 464 now, Chrome 469 and 480), but it was not the same thing
  in each.
- **Ten sites** are the ten addresses in `SITES` in the script, opened one at
  a time two seconds apart and left for 45 seconds. What they add is the
  memory then, less the memory before them.
- The script will not run with the screen locked: a browser does not draw a
  window nobody can see.

## What is not like for like

- **Brave** ran on new, empty profiles like Chrome (`2026-11-25-brave.json`):
  1,952 MB with the ten sites open, so they add 1,730 MB to its 222. At rest
  it takes half of what Sedna does, in every process: its own 116 MB to
  Sedna's 154, the GPU's 65 to 132, the page's 21 to 74. With ten sites open
  the two are level (1,952 and 1,958 MB).
- **Safari** ran on a profile in daily use and in an ordinary window, as it
  has no other (`2026-11-25-safari.json`). Its tabs were opened by script
  behind the one showing and never brought to the front, so they may not have
  been drawn, where Sedna's each were: its ten sites may weigh less here than
  they would in use.
- **Sedna, Chrome and Zen** ran on new, empty profiles, made for each start
  and deleted after it.
- **Arc and Dia** will not start without an account, so they ran on a profile
  in daily use. Their launch includes bringing back its session, and their
  memory at rest whatever it had open. For Dia that ranged from 281 to 747 MB
  between runs. On new accounts both would do better by an amount these runs
  cannot tell.
- **The ten sites** were opened in a private window in Arc and in an ordinary
  one in Dia, which has no private window a script can ask for. For Sedna,
  Chrome and Zen what they add is the ten-tab median less the one-tab median,
  from separate starts.
- **Sedna's launch** is from the build after 0.1.1, the median of fifteen
  starts that ranged from 0.19 to 0.23 s (`2026-11-25-orbit-window-first.json`).
  Two things changed since 0.1.1, which took 0.53 s (`2026-11-24.json`). It no
  longer lets Chromium copy the app at every start, which alone brought it to
  0.40 s (`…-orbit-clone-off.json`, `…-off-2.json`). And it opens its window
  before it starts the engine: the window is on the screen in its space's
  color at 0.21 s, and the browser is drawn in it at about 0.32 s, where
  before both came together at about 0.40 s. So this number is of the window,
  as it is for the others, and for Sedna the window is empty for the first
  tenth of a second of it. Memory was measured again on this build and is as
  it was: 453 MB at rest, 1,958 MB with the ten sites.

## Measured and not on the website

- **Helium 0.22.4.1**, on new, empty profiles like Chrome
  (`2026-11-25-helium.json`): launch 0.47 s, at rest 388 MB, 2,240 MB with the
  ten sites open, so they add 1,852 MB. It comes with uBlock Origin in it.
- **Ardia 0.2.48**, on a profile in daily use with thirteen tabs in it:
  launch 0.48 s, at rest 783 MB, ten sites in a private window add 1,621 MB
  (`2026-11-25-ardia.json`).

## Not measured

How long until the window can be typed in, how long the command bar takes to
open, energy at rest, and page speed.

## Agent Benchmarks (`docs/benchmarks/agent/`)

`scripts/agent_harness.py` exercises Sedna's MCP server and `sedna` CLI against
a real bundled app using a local test server and a throwaway `HOME`.

```sh
just verify                                                        # 11 default Agent/Space/OSR E2E checks (--only, --skip, --list)
just verify --leak                                                 # add the 12th, cycle-leak-probe
just verify --live                                                 # non-destructive verification against a running Sedna
just verify --compare docs/benchmarks/agent/baseline-570a0ca.json  # diff against a baseline (default --regression-pct 20)
```

Useful flags forwarded by `just verify`: `--bundle <path>`, `--leak`, `--live`,
`--list`, `--only <name>`, `--skip <name>`, `--max-rss-growth-mb <mb>` (default `150.0`),
`--out <report.json>`, `--compare <baseline.json>`, and `--regression-pct <pct>`.

### Agent performance bench (`just bench-agent`)

`scripts/agent_bench.py` times what an agent waits for, as an MCP client sees
it (`sedna mcp` -> `agent.sock` -> Sedna), against the same local fixtures and
throwaway `HOME` as `just verify`. `just verify` checks that tools work;
this measures how long they take.

```sh
just bench-agent --list                                   # scenarios and tiers
just bench-agent --out docs/benchmarks/agent/<name>.json  # full run, every sample kept
just bench-agent --compare docs/benchmarks/agent/<baseline>.json
just bench-agent --only flow --no-load                    # one tier
```

- **op**: one tool call each. `tabs_floor` (no page) and `eval_floor` (one
  renderer round trip) are the floors to read the rest against.
  `screenshot_viewport` is the cached-frame path, `screenshot_after_change`
  the one after a repaint.
- **session**: a new agent: spawn `sedna mcp`, initialize, `open`, `release`.
- **flow**: one form task three ways: a call per step, `batch`, `script`.
  Reports round trips and response bytes (`~Tokens` = bytes / 4). Each flow
  reads the page back afterwards, so a step that returned without acting fails.
- **load**: N agents at once (`--load-levels 1,2,4,8`), each its own
  connection and Space, looping snapshot -> type -> click for
  `--load-seconds`. Throughput, scaling efficiency (throughput at N / (N x at 1)),
  latency per loop and errors at each N.

Method: each scenario runs in `--rounds` blocks (default 3 x `--runs` 10 after
`--warmup` 2), in a fresh tab, in a shuffled order each round (`--seed`).
Medians come with a bootstrap 95% CI, and p99 only from 100 samples up.
`--compare` marks a metric regressed only when its median grew more than
`--regression-pct` (10) **and** a Mann-Whitney U test gives p < `--alpha`
(0.01). Older reports in this folder, which kept their samples, compare too.
Replies that came back only because the 15 s load wait ran out ("It is still
loading") are counted in a `Timeouts` column and warned about. The run records
git SHA, bundle profile, CLI version, chip, power source and Low Power Mode, and
warns when any of them make the numbers unfit to keep (dev bundle, battery, a
busy machine). Use a release bundle (`--bundle target/release-bundle/...`)
for numbers you publish.

### Sedna vs EgoLite (`just bench-agent --vs-egolite`)

EgoLite has no MCP server, only `ego-browser nodejs`, so the two are compared
where both have a script runtime: one JavaScript body
(`scripts/agent_harness_pkg/vs_egolite.py`) runs through a thin adapter in
`sedna run` (QuickJS-NG) and in `ego-browser nodejs` (Node), each step timed
with that runtime's own `performance.now()`. `cold_*` rows are timed from
outside: spawn the CLI, run, exit. The tools alternate (O, E, E, O, ...) each
round. Form results, async elements, snapshot freshness (a visible label
changed before each snapshot) and screenshot pixels are checked, and misses are
counted in `Bad O/E`. Run it on a release bundle:

```sh
just bench-agent --vs-egolite --bundle target/release-bundle/Sedna.app --rounds 4 --runs 25 --out <file>
```

`2026-12-09-vs-egolite.json`: Sedna 0.3.3 release (ad-hoc signed, uncommitted
tree at ffe3467) vs ego-browser 0.6.4.31 (Chromium 158.0.8127.89),
Apple M5, macOS 27.0.1, 1-min load 4.4, 100 samples a side, every difference p < 0.001 (Mann-Whitney U).

| Step (P50) | Sedna | EgoLite | Note |
|---|---|---|---|
| `eval` 1+1 | 0.14 ms | 0.22 ms | |
| `goto` | 36 ms | 70 ms | |
| default snapshot | 0.23 ms, 320 B | 2.9 ms, 882 B | Sedna's default leaves out text |
| full text snapshot, 90 cards | 1.4 ms, 18.8 KB | 3.9 ms, 19.7 KB | same content: the like-for-like row |
| fill / select / click | 0.55 / 0.41 / 20 ms | 1.7 / 0.85 / 63 ms | |
| form task in one script | 63 ms, 0 bad | 166 ms, 0 bad | |
| SPA click + wait + snapshot | 268 ms, **6 bad** | 347 ms, 0 bad | 180 ms of it is the page's own timer |
| 4 snapshots in parallel | 0.43 ms | 39 ms | |
| cold `-e 1+1` | 4.2 ms | 106 ms | |
| cold form task (one agent turn) | 134 ms | 328 ms | |

Not wins, though the table would show them as such:

- **Screenshots**: Sedna 0.27 ms against 66 ms, but 50 of Sedna's 100 showed
  the page before the change; EgoLite's 100 were all current.
- **500-card full snapshot**: Sedna stops at 400 refs (`max_refs`), 100 of 500
  cards, and says nothing about the rest; EgoLite returns all 500 (109 KB).
- **SPA flow**: in 6 of Sedna's runs the snapshot after `waitForSelector`
  still lacked the new button.

Differences the run cannot remove: Sedna runs in a fresh, hidden, isolated
profile; EgoLite in the user's own running browser and profile. The runtimes
differ (QuickJS against Node), and each times itself.

## Space-Switch & Frame-Pacing Benchmarks

`scripts/perf_space.py` (`just perf-space`) launches a bundled Sedna visibly
with an isolated temporary `HOME`, opens heavy fixture tabs across multiple
Spaces, drives `Next Space` / `Previous Space` switches, and aggregates
`ORBIT_DEV_PERF_LOG` JSONL telemetry (`space_switch`, `pump_stall`,
`native_apply`).

```sh
just perf-space                                                    # 4 Spaces × 5 heavy tabs, 24 switches
just perf-space --compare baseline.json --max-p95-frame-gap-ms 33  # regression & frame-gap gate
just perf-space --xctrace                                          # record Time Profiler trace via xcrun xctrace
```

Useful flags forwarded by `just perf-space`: `--bundle <path>`, `--spaces <n>`,
`--tabs-per-space <n>`, `--switches <n>`, `--out <report.json>`,
`--compare <baseline.json>`, `--regression-pct <pct>`,
`--max-p95-frame-gap-ms <ms>`, `--xctrace`, `--keep-scratch`, and
`--startup-timeout <sec>`.

### Recorded milestones

| File | Milestone | Highlights (p50) |
|---|---|---|
| `baseline-570a0ca.json` | Initial baseline | `open_basic` 186.77 ms, `snapshot_large` 113.77 ms (15,045 B), `click_only` 716.42 ms, `screenshot_viewport` 59.59 ms, `e2e_form_flow` 2,234.45 ms |
| `phase1.json` | Phase 1 (viewport scope, fast click, `batch`) | `open_basic` 70.13 ms, `snapshot_large` payload cut to 332 B, `click_only` 88.21 ms, `e2e_form_flow` 282.91 ms, `e2e_form_flow_batch` 175.83 ms |
| `phase2.json` | Phase 2 (per-tab `DevToolsFfi`, OSR `IOSurface` capture, `snapshot` diff) | `snapshot_basic` 1.93 ms, `screenshot_viewport` 10.91 ms, `e2e_form_flow` 202.79 ms, `concurrent_4_tabs` 11.15 ms |
| `phase4-vs-egolite.json` | Phase 4 (Renderer SHM `RendererBridge`, `dirty_epoch` cache, QuickJS-NG `script`) vs EgoLite | `snapshot_basic` 0.16 ms (vs 2.96 ms), `snapshot_large` 0.18 ms cached / 1.77 ms uncached (vs 12.18 / 12.52 ms), `click_only` 56.66 ms (vs 945.01 ms), `screenshot_viewport` 10.94 ms (vs 83.30 ms), `e2e_form_flow` 113.96 ms (vs 187.97 ms), `script_parallel_4_tabs` 4.26 ms (vs 41.79 ms), `cli_script_cold_start` 4.44 ms (vs 88.90 ms) |
| `phase6-vs-egolite.json` | Phase 5–6 (Stealth & OSR integrity, human native `NSView` `take_over`, apples-to-apples SPA + stealth probe) vs EgoLite (`warmup=2, runs=7`) | Wins 12/12 metrics vs `ego-browser 0.6.3.17`: `snapshot_large_uncached` 1.9 ms (vs 17.0 ms, `-70.3%` bytes), `snapshot_large` cached 0.1 ms (vs 12.9 ms), `screenshot_viewport` 11.9 ms (vs 34.4 ms), `e2e_form_flow_script` 116.1 ms (vs 177.3 ms, `-44.9%` bytes), `spa_async_flow_script` 272.4 ms (vs 354.2 ms), `script_parallel_4_tabs` 2.7 ms (vs 40.3 ms), `cli_script_cold_start` 5.1 ms (vs 116.7 ms), `take_over_human_flow` 109.8 ms; `/stealth` 9/9 parity |
