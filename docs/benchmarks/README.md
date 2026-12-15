# Benchmarks

[Documentation](../README.md) · [Current plan](../current-plan.md) · [Verification](../development.md#testing-and-typechecking)

Run the commands below from the repository root. The dated reports describe
the builds tested at the time.

| Question | Where to look |
| --- | --- |
| How quickly does a window appear and how much memory does it use? | [Launch and memory](#what-is-on-the-website) |
| How much time does a tool call or scripted flow take? | [Agent latency and concurrency](#agent-performance-bench-just-bench-agent) and [EgoLite comparison](#sedna-vs-egolite-just-bench-agent---vs-egolite) |
| Can an external agent finish a task, and at what cost? | [Task benchmark](#open-ended-agent-tasks-just-bench-agent-tasks) and [task sources](agent-task-sources.md) |
| Does switching Spaces stall the UI? | [Frame pacing](#space-switch--frame-pacing-benchmarks) and [preview measurements](../reports/performance-preview-2026-12-12.zh-CN.md#浏览器与原生交互) |

## What is on the website

`scripts/bench.py` measured launch and memory for "How it performs". Each
report includes the individual readings behind the medians.

| Median | Sedna | Chrome | Brave | Safari | Zen | Dia | Arc |
|---|---|---|---|---|---|---|---|
| Launch, to a window on the screen | 0.21 s | 0.43 s | 0.43 s | 0.84 s | 0.98 s | 1.26 s | 2.55 s |
| Memory at rest | 464 MB | 480 MB | 222 MB | 285 MB | 858 MB | 478 MB | 933 MB |
| What ten sites add | 1,494 MB | 1,663 MB | 1,730 MB | 1,104 MB | 1,998 MB | 2,082 MB | 2,188 MB |

Sedna is the quickest to a window by some way. It is not the lightest: Brave
takes half as much at rest, and Safari less both at rest and with the ten
sites.

Measured on 24 and 25 November 2026 on a MacBook Pro (M3 Pro, 18 GB, macOS
26.6.2): Sedna 0.1.1 for memory, the [next build for launch](#what-is-not-like-for-like),
Chrome 158, Brave 158, Safari 26.6.2, Zen 1.23.4b, Arc 1.174.3 and Dia 1.58.2.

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

Use [`just verify`](../development.md#browser-and-agent-checks-on-macos) to
check behavior first. Both this suite and `just bench-agent` run without a
model. To compare the timing metrics from two verification runs, save the
first report and pass it to the second run.

```sh
just verify --out target/verify.json          # default Agent, Space and OSR checks
just verify --compare target/verify.json      # compare a later run (default --regression-pct 20)
```

Both `verify --compare` and `bench-agent --compare` require at least one
shared timing metric with a positive baseline median. They exclude empty
samples and missing, negative or nonfinite medians. Older reports with
only a median still work. Check the table for which metrics overlapped.
When `--out` and `--compare` name the same file, the previous report is
read first and then replaced, even on a regression. Use separate files
to keep both reports.
The leak probe allows up to 150 MB of RSS growth by default
(`--max-rss-growth-mb`).

### Agent performance bench (`just bench-agent`)

`scripts/agent_bench.py` measures latency from the MCP client's perspective
(`sedna mcp` -> `agent.sock` -> Sedna) using the same local fixtures and
throwaway `HOME` as `just verify`.

```sh
just bench-agent --list                                # scenarios and tiers
just bench-agent --out target/agent-baseline.json      # full run, every sample kept
just bench-agent --compare target/agent-baseline.json  # compare a later run
just bench-agent --only flow --no-load                 # one tier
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

The benchmark rejects empty selections and nonpositive sample counts.
A load-only run needs a positive duration and at least one worker. Each
load level must complete a measured unit. Load throughput is separate
from scenario timings, so a load-only run has no medians for `--compare`.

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
busy machine). Use a release bundle (`--bundle target/release-bundle/Sedna.app`)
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
just bench-agent --vs-egolite --bundle target/release-bundle/Sedna.app --rounds 4 --runs 25 --out target/vs-egolite.json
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

`2026-12-11-vs-egolite.json`: Sedna 0.3.7 release (ad-hoc signed, main at
9487609) vs ego-browser 0.6.4.33 (Chromium 158.0.8127.89), Apple M5, macOS
27.0.1, on AC power, 100 samples a side (`--rounds 4 --runs 25`), every
difference p < 0.001. Tokens are payload bytes / 4.

| Step (P50) | Sedna | EgoLite | Ego/Sedna | ~Tokens Sedna / Ego | Bad S / E |
|---|---|---|---|---|---|
| `eval` 1+1 | 0.14 ms | 0.29 ms | 2.1x | | 0 / 0 |
| `goto` | 32 ms | 71 ms | 2.2x | | 0 / 0 |
| default snapshot | 0.23 ms | 3.1 ms | 13.7x | 80 / 220 | 0 / 0 |
| fill / select / click | 0.50 / 0.46 / 19.9 ms | 1.84 / 0.95 / 62.8 ms | 3.7 / 2.1 / 3.2x | | 0 / 0 |
| screenshot after a change | 37 ms | 66 ms | 1.8x | | 0 / 0 |
| form task in one script | 61 ms | 166 ms | 2.7x | 169 / 458 | 0 / 0 |
| SPA click + wait + snapshot | 265 ms | 347 ms | 1.3x | 29 / 81 | **5** / 0 |
| full text snapshot, 90 cards | 1.24 ms | 3.73 ms | 3.0x | 2.7k / 4.9k | 0 / 0 |
| 4 snapshots in parallel | 0.50 ms | 38.7 ms | 78x | 322 / 966 | 0 / 0 |
| cold `-e 1+1` | 4.4 ms | 104 ms | 23x | | 0 / 0 |
| cold form task (one agent turn) | 109 ms | 350 ms | 3.2x | | 0 / 0 |

Since 0.3.3, screenshots are now all current (100 of 100, where 50 were
stale), so that row is a real win. The SPA flow still misses the new button in
5 of 100. The **500-card full snapshot** is still not a win: 1.8 ms and ~4k
tokens against 10.8 ms and ~27k, but Sedna stops at 400 refs and all 100 of
its runs lacked the last cards.

### Open-ended agent tasks (`just bench-agent-tasks`)

This optional experiment uses an external model, even for local pages.
It can incur API charges. For deterministic checks, `just test` runs
[`test_agent_task_bench.py`](../../scripts/test_agent_task_bench.py) against
local fixtures and checks the scoring logic without a browser or model.

[`agent_task_bench.py`](../../scripts/agent_task_bench.py) runs `claude -p --bare`
with the same goal, start URL, model, turn limit and timeout for each browser.
The default comparison is `sedna,egolite`. Use `--browsers` to select any of
the following.

- **Sedna** (`sedna`) exposes `sedna mcp`. Choose the tool set with
  `--sedna-mode slim` (default), `full` or `micro` (`script` only).
- **Sedna CLI** (`sedna-cli`) runs scripts through `sedna run [--session <id>]`.
  Both Sedna variants start a fresh app with a throwaway `HOME` for each run.
- **EgoLite** (`egolite`) runs `ego-browser nodejs` in the user's running browser.
  Both script variants use [one MCP wrapper](../../scripts/agent_task_cli_mcp.py)
  to avoid shell permission prompts and append their CLI's usage guide to
  the system prompt.

Set `ANTHROPIC_API_KEY` in the environment. For a compatible endpoint, set
`ANTHROPIC_BASE_URL` and pass `--model`. The report records the endpoint's host.
Sedna uses `target/release-bundle/Sedna.app` unless you pass `--bundle`.
Choose a fresh `--out` path inside the checkout for each experiment. The
runner replaces the JSON report and appends each run to a sibling
`.runs.jsonl` file.

```sh
just bench-agent-tasks --browsers sedna --out target/tasks-pilot.json
just bench-agent-tasks --trials 5 --tasks core,heldout --out target/tasks-local.json
just bench-agent-tasks --browsers sedna,sedna-cli --tasks shop,thread --keep-scratch
just bench-agent-tasks --browsers sedna --tasks web --out target/tasks-web.json
```

`--tasks` accepts comma-separated names and groups from
[`agent_task_fixtures.py`](../../scripts/agent_task_fixtures.py).
The default group, `core`, uses local pages adapted from these
[benchmark sources](agent-task-sources.md).

| Task | What the agent has to do | What it stresses |
|---|---|---|
| `orders` | find 2022's best-selling product in a 5,000-row table | a large DOM |
| `shop` | find the best-rated ergonomic chair among 800 products on 40 pages | pagination, many steps |
| `signup` | create an account through a 3-tab form whose server rejects a local phone number | hidden fields, validation, recovery |
| `thread` | count comments with more down- than upvotes, two thirds behind a slow "Load more" | async content |
| `news` | reject cookies, get past a delayed modal whose close button does nothing, read a code | popups, consent |
| `compare` | find the lowest price including shipping across six stores | different layouts and delayed prices |
| `returns` | request a return for the most recent matching order | selecting the right order and submitting a form |

`heldout` selects four local tasks introduced after round six. Their logs
guided later fixes, so reruns measure performance on known tasks. They cover
`catalog` (delayed, paginated search), `settings` (custom controls),
`booking` (calendar and confirmation) and `help` (folded tickets in an iframe).

`web` is for exploration only. Its read-only tasks use live GitHub pages
to look up the v0.3.5 zip checksum (`ghrelease`), a merged pull request
number (`ghpr`) and an environment variable in `docs/release.md` (`ghdocs`).
Keep these network-dependent runs out of regression gates.

**Reading the results.** A run counts toward “Done” when the checker
accepts its answer or server state (`success: true`). The `news` task
requires both. A timeout fails the run. A saved action can still pass if
the agent hits its turn limit or submits twice. Check `subtype` and
`is_error` for agent completion. A zero exit status from the benchmark
can include failed tasks.

Each run records input, cache creation, cache read and output tokens, turns,
tool calls, response bytes, wall time and model time. The no-tool baseline
estimates the cost of the prompt and tool definitions. Tokens and seconds
per success include failed runs and exclude the baseline.

`phases_s` estimates `start`, `model`, `tool` and `end` from gaps between
stream-json events. With `--keep-scratch`, the two script variants leave
`cli-times.jsonl` with each CLI run's duration. Sedna's `agent-audit.jsonl`
beside its socket gives each operation's time inside the app.

**Pilot, 2026-12-11** (`agent/2026-12-11-tasks-pilot-deepseek-flash-sedna-*.json`):
`deepseek-flash` through DeepSeek's Anthropic-compatible endpoint, Claude
Code 2.1.336, Sedna 0.3.7 release, ego-browser 0.6.4.33, one run a side per
task, about 2-3 minutes a round. One run each, so read it as direction, not
proof. Tokens are everything the agent was billed for (input, cache and
output), summed over the five tasks.

| Sedna surface | Sedna done | Sedna tokens | Sedna turns | Sedna s | EgoLite in the same round |
|---|---|---|---|---|---|
| `full` (43 tools) | 4/5 | 798k | 59 | 63 | 5/5, 321k, 35 turns, 66 s |
| `slim` (7 tools, default) | 5/5 | 297k | 58 | 68 | 5/5, 346k, 40 turns, 79 s |
| `micro` (1 tool) | 5/5 | 202k | 48 | 81 | (not run) |

- What a run costs is mostly the fixed part of each request (system prompt
  and tool definitions) sent again every turn. The no-tool baseline is 11.8k
  tokens for `full`, 3.4k for `slim`, 0.4k for `micro` and 5.9k for EgoLite
  (its 22 KB guide). `full` cost 2.5x EgoLite with fewer than twice its turns.
- Sedna takes more turns than EgoLite on every task (`slim`: 58 against 40):
  the agent acts one tool call at a time, where EgoLite's agent writes one
  script for several steps. `slim` still costs less because each turn is
  lighter.
- `signup` is the hardest: `full` ran out of its 20 turns just after the
  server's phone error, and `slim` finished on its last turn.
- EgoLite moved a lot between the two rounds (`signup` 83k then 131k tokens),
  so single runs cannot rank the two by less than that. Five runs a side
  (`--trials 5`) would.

A third round put all three side by side
(`agent/2026-12-11-tasks-pilot-deepseek-flash-3way.json`), each 5/5:

| Arm | Baseline | Tokens | Turns | Wall s |
|---|---|---|---|---|
| `sedna` (MCP, `slim`) | 3.4k | 362k | 62 | 89 |
| `sedna-cli` (`sedna run`) | 4.8k | 332k | 49 | 86 |
| `egolite` (`ego-browser nodejs`) | 5.9k | 409k | 43 | 78 |

Run as scripts, Sedna's agent takes fewer turns than through MCP (49 against
62) and the fewest tokens of the three. EgoLite still takes the fewest turns
and the least time; it won `news` and `shop`, Sedna CLI won `orders`,
`signup` and `thread` on tokens. EgoLite's total moved from 321k to 409k
across three rounds, wider than any gap here.

After label-keyed `page.fill`, `open` with `then_snapshot`/`then_read`, the
rewritten Slim instructions and the `sedna run` notes
(`agent/2026-12-11-tasks-pilot-deepseek-flash-after-fill-open-session.json`,
same model, one run each, 5/5 both): `sedna` went from 362k tokens and 62
turns to 273k and 48, lower on every task. `sedna-cli` went from 332k and 49
turns to 514k and 59; a rerun of its two worst tasks with logs kept came back
at 105k (`signup`) and 96k (`shop`) against 171k and 148k, and showed the agent
filling by label as intended, then spending turns on a made-up
`orbit.pages()`, on checking the account some other way, and on reopening the
page in every call. The CLI arm needs several runs a task before it says
anything.

Round two (`agent/2026-12-11-tasks-deepseek-flash-round2-3trials.json`,
three runs a side): `sedna mcp` defaults to Slim (`--full` for all tools),
`SKILL.md` is cut from 15.4 KB to 5.7 KB, the `script` declarations keep the
common API (the rest is `orbit.help("more")`), `fill` answers without each
step's reply, and `open` answers with the tab that already shows an address
instead of a duplicate. Both arms finished 15/15.

| Arm | Baseline | Tokens a round (3 rounds) | Turns a round | Wall s a round |
|---|---|---|---|---|
| `sedna` (MCP Slim) | 3.5k | 284k-330k | 49-58 | 64-71 (209 in round 1) |
| `sedna-cli` | 2.2k (was 5.0k) | 272k-351k | 51-68 | 77-89 (238 in round 1) |

Round 1 was slow on both arms at the same time (one `signup` took 104 s), so
the wall times of rounds 2 and 3 are the ones to compare. Earlier single
rounds had the CLI at 332k-514k and EgoLite at 321k-409k.

**Five runs a side, all three arms** (`agent/2026-12-11-tasks-deepseek-flash-3way-5trials.json`,
same model, the round-two build). A round is the five tasks once; medians
over five rounds, Mann-Whitney U on the five round totals and on the five
runs of each task.

| Arm | Done | Baseline | Tokens a round | Wall s a round | Turns a round |
|---|---|---|---|---|---|
| `sedna` (MCP Slim) | 24/25 | 3.5k | 350k (265k-359k) | 68 (55-85) | 51 |
| `sedna-cli` | 25/25 | 2.2k | 309k (249k-320k) | 78 (72-87) | 55 |
| `egolite` | 25/25 | 5.9k | 319k (277k-349k) | 65 (56-69) | 38 |

- No arm differs from another in tokens a round (p 0.10-0.30). EgoLite is
  faster than `sedna-cli` (p = 0.01), not than `sedna` (p = 0.30).
- By task, `sedna-cli` against EgoLite: fewer tokens on `news` (17k against
  41k) and `thread` (45k against 81k), more on `orders` (56k against 39k), all
  p = 0.01-0.02; `shop` and `signup` do not differ.
- EgoLite still takes the fewest turns (38 against 51-55): its agent puts more
  steps in each script.
- `sedna` failed `signup` once, out of turns (20 calls) after one rejected
  submit; its `signup` runs take 17 turns at the median.

**Round three** (`agent/2026-12-11-tasks-deepseek-flash-round3-5trials.json`):
`page.fill` opens the tab, step or `<details>` that hides a field (and the
submit button), a snapshot line such as `tab "2. Profile"` works as a target,
`page.evaluate` is `eval`, `snapshot()` of a page with nothing to act on
answers with its text, and the instructions say to stop once the page
confirms. Five runs a side again, all three arms in the same hour.

| Arm | Done | Tokens a round | Wall s a round | Turns a round |
|---|---|---|---|---|
| `sedna` (MCP Slim) | 24/25 | 324k (215k-385k) | 69 (53-75) | 53 |
| `sedna-cli` | 25/25 | **233k** (165k-330k) | 74 (70-100) | 47 |
| `egolite` | 25/25 | 389k (317k-402k) | 66 (58-91) | 40 |

- `sedna-cli` now spends fewer tokens a round than EgoLite (233k against
  389k, p = 0.02), and 25% fewer than in round two (309k, p = 0.30: not yet
  separable from noise). Its `signup` median fell from 123k to 91k and
  from 19 to 16 turns.
- Wall time does not differ between any two arms (p 0.30-0.68).
- MCP Slim still takes more turns than EgoLite (53 against 40, p = 0.05) and
  failed `signup` once more out of turns: its agent reaches for the
  separate `open`/`snapshot`/`read` tools before writing a script.

**Round four, eight runs a side** (`agent/2026-12-11-tasks-deepseek-flash-round4-8trials.json`).
Added since round three: Playwright-style names in the script SDK
(`locator`, `getByRole`, `getByLabel`, `getByText`, `check`, `textContent`,
`waitForLoadState`, ...), a bare css selector works as a target, and after
a click the next read of the page waits for the requests the click started
(a `wait` or `watch` in between does its own waiting instead).

| Arm | Done | Tokens a round | Wall s a round | Turns a round |
|---|---|---|---|---|
| `sedna` (MCP Slim) | **40/40** | 294k (253k-336k) | 74 (65-81) | 47 |
| `sedna-cli` | 40/40 | **231k** (175k-292k) | 86 (73-93) | 44 |
| `egolite` | 40/40 | 362k (302k-431k) | 73 (65-78) | 41 |

- Both Sedna arms spend fewer tokens a round than EgoLite: MCP Slim 19%
  fewer (p = 0.004), the CLI 36% fewer (p = 0.001).
- MCP Slim matches EgoLite on wall time (p = 0.64) and finished `signup`
  in all eight runs (18 turns at the median, against 21 and a failure in
  rounds two and three). The CLI is slower than EgoLite (86 s against 73 s,
  p = 0.01): each `sedna run` is a process start and a socket connect.
- EgoLite still takes the fewest turns (41, against 47 for MCP Slim,
  p = 0.001; 44 for the CLI, p = 0.08).
- By task (median tokens / turns): `news` MCP 29k/7, CLI 13k/5, EgoLite 41k/6;
  `orders` 35k/6.5, 30k/6, 44k/5.5; `shop` 52k/7.5, 62k/11, 96k/8;
  `signup` 111k/18, 90k/16.5, 115k/13; `thread` 57k/9.5, 24k/6, 61k/7.5.

**MCP Micro (`script` only) as the default?** Eight runs of `sedna mcp
--micro` on the same build (`agent/2026-12-11-tasks-deepseek-flash-round4-micro-8trials.json`,
which also holds the two tasks below) against Slim, task by task: fewer
tokens on `signup` (99k) and `thread` (39k), more on `shop` (70k against
52k), and over the same five tasks about 5% more turns (51.5 against 49
at the task medians) and 15% more wall time (83 s against 71 s); one
`thread` run answered wrong. Slim stays the default.

**Two more tasks** (`agent/2026-12-11-tasks-deepseek-flash-newtasks-8trials.json`,
eight runs a side; `--tasks` now defaults to all seven). `compare`: one chair
at six stores, each page laid out its own way and two filling the price in
late; the cheapest once shipping is added is not the cheapest by price.
`returns`: find the most recent of three orders of one product among 120,
then file a return for it on another page (checked on the server).
All three arms finished every run.

| Task | Arm | Tokens | Wall s | Turns |
|---|---|---|---|---|
| `compare` | `sedna` | 51k | 16.4 | 10 |
| | `sedna-cli` | 36k | 31.4 | 9.5 |
| | `egolite` | 45k | 22.5 | 6 |
| `returns` | `sedna` | 52k | 12.9 | 8.5 |
| | `sedna-cli` | **31k** | 13.2 | 7 |
| | `egolite` | 74k | 12.0 | 8 |

Medians. On `returns` both Sedna arms spend fewer tokens than EgoLite (p =
0.01 and 0.001) at the same wall time. On `compare` EgoLite takes fewer turns
than either (6 against 9.5-10, p = 0.001); tokens and time do not differ
(p 0.08-0.13).

**Round five, all seven tasks, eight runs a side**
(`agent/2026-12-11-tasks-deepseek-flash-round5-8trials.json`). Added: a
snapshot shows where a link goes (`link "Parcelia" [url=/t/vendor/1, ref=e1]`),
`read()` waits up to 2.5 s for a "Loading…" or lone "…" line to fill in,
`fetch` replies read like a Response (`r.text()`, `r.json()`, the summary in
`r.summary`), and the `script` description shows a one-call `fill` of a form.

| Arm | Done | Tokens a round | Wall s a round | Turns a round |
|---|---|---|---|---|
| `sedna` (MCP Slim) | 56/56 | 388k (313k-491k) | **86** (74-125) | 66.5 |
| `sedna-cli` | 56/56 | **272k** (223k-342k) | 91 (79-134) | 56 |
| `egolite` | 56/56 | 512k (426k-580k) | 107 (90-134) | 55 |

- Tokens: MCP Slim 24% fewer than EgoLite (p = 0.003), the CLI 47% fewer
  (p = 0.001).
- Wall time: MCP Slim faster than EgoLite (86 s against 107 s, p = 0.03); the
  CLI too, short of significance (91 s, p = 0.07), and faster than in round
  four (126 s, p = 0.007).
- Turns: the CLI now matches EgoLite (56 against 55, p = 0.75) and takes
  fewer on `compare` (5 against 6, p = 0.009). MCP Slim still takes more (66.5,
  p = 0.01), most of the gap on `news` (9.5 against 6), `orders` and `shop`.
- By task (median tokens / turns / s), MCP · CLI · EgoLite: `news` 40k/9.5/12.5
  · 14k/5/13.8 · 41k/6/8.2; `orders` 37k/6.5/9.8 · 27k/6/9.6 · 42k/5/8.1;
  `shop` 53k/8/11.2 · 63k/10/13.7 · 55k/6.5/11.2; `signup` 97k/15.5/18.5 ·
  87k/16/23.9 · 149k/15.5/30.4; `thread` 50k/8.5/13.4 · 26k/7/12.3 ·
  63k/7.5/17.2; `compare` 32k/7/10.0 · 16k/5/8.4 · 44k/6/21.1; `returns`
  49k/8/8.0 · 32k/6.5/8.8 · 107k/9/11.5.

**Round six** (`agent/2026-12-11-tasks-deepseek-flash-round6-8trials.json`,
eight runs a side, all seven tasks). `open` with `then_read` cuts a page's
text at 12k characters (the 5,000-row table overflowed the client's limit and
cost the call) and adds what can be clicked or typed in when that list is
short, so a read needs no `snapshot` after it; a fetch reply's `r.text` is
both `r.text()` and, for code that takes it for one, the body string.

| Arm | Done | Tokens a round | Wall s a round | Turns a round |
|---|---|---|---|---|
| `sedna` (MCP Slim) | 56/56 | 335k (310k-427k) | **79** (64-120) | **55** |
| `sedna-cli` | 56/56 | **270k** (186k-384k) | 92 (75-119) | 54.5 |
| `egolite` | 56/56 | 518k (388k-574k) | 102 (80-119) | 58 |

- MCP Slim turns fell from 66.5 to 55 a round (p = 0.06) and no longer
  differ from EgoLite's 58 (p = 0.56); the CLI's 54.5 neither (p = 0.92).
- Tokens: MCP Slim 35% fewer than EgoLite (p = 0.002), the CLI 48% fewer
  (p = 0.001). Wall time: MCP Slim 79 s against 102 s (p = 0.05), the CLI
  92 s (p = 0.43).
- By task, MCP turns against round five: `news` 9.5 to 7, `orders` 6.5 to 5,
  `compare` 7 to 5, `returns` 8 to 7.5; EgoLite takes fewer only on `news`
  (6), `shop` (7 against 8), `signup` (15.5 against 16) and `thread` (7
  against 8).

**Before and after tuning** (2026-12-11, five runs a side, `heldout` and
`web`, seven tasks, checkout at b266ab6). First as released
(`agent/2026-12-11-tasks-deepseek-flash-heldout-5trials.json`), then with the
changes its logs called for
(`agent/2026-12-11-tasks-deepseek-flash-heldout-after-5trials.json`):
`setTimeout` and `clearTimeout` in scripts; `page.wait({ timeout_ms })` with
nothing to wait for sleeps; `read` includes same-origin frames' text under
`[frame: <title>]` and, in a script, waits out a lone "Loading…" or
"Searching…" line for up to 2.5 s; `page.click("T-4821")` clicks by visible
text; `page.on("dialog", d => d.accept())` answers a dialog the click opens;
and a locator found inside a same-origin iframe is clicked where it is (the
iframe's offset was added twice).

| Arm | Done | Tokens a round | Wall s a round | Turns a round |
|---|---|---|---|---|
| `sedna` (MCP Slim), before | 35/35 | 469k | 138 | 75 |
| `sedna` (MCP Slim), after | 35/35 | 405k (363k-446k) | 118 (104-123) | 66 (63-70) |
| `sedna-cli`, after | 35/35 | **290k** (231k-494k) | 118 (84-137) | 57 (51-77) |
| `egolite`, after | 35/35 | 544k (469k-583k) | **105** (90-142) | **56** (48-56) |

- In the rerun, MCP Slim used 26% fewer tokens than EgoLite (p = 0.01)
  and the CLI used 47% fewer (p = 0.04). The wall time differences were
  inconclusive (p = 0.40 and 1.0).
- MCP Slim fell from 75 to 66 turns a round
  (p = 0.01), most of it on `help` (69 to 36 turns over five runs, p = 0.02),
  but takes more than EgoLite's 56 (p = 0.01); the CLI's 57 does not differ
  (p = 0.06). The gap left is `settings` (76 MCP and 67 CLI turns over five
  runs against EgoLite's 51) and `booking` (65 and 62 against 57).
- Core tasks after the change
  (`agent/2026-12-11-tasks-deepseek-flash-core-after-5trials.json`, five runs
  a side): MCP Slim 392k tokens, 104 s and 58 turns a round, the CLI 281k,
  111 s and 54, EgoLite 497k, 114 s and 58. Against round six, turns (p = 0.42)
  and tokens (p = 0.16) do not differ; every arm's model time rose that day
  (EgoLite's wall 102 to 114 s), and `read()` on the core pages answers in
  0-1 ms, so the placeholder wait does not fire there.

**Where the time goes** (2026-12-12, all 14 tasks, two runs a side, three
rounds: `agent/2026-12-11-tasks-deepseek-flash-timing-2trials.json`,
`-timing-after-2trials.json`, `-timing-nosleep-2trials.json`). Model requests
are 70-75% of the wall time, about 1.2-1.7 s a turn whatever the context's
size (85% of it is a cache read): the tokens Sedna saves cost money, not
time, so time follows turns. The rest is tool time; claude's own start and
exit are under 1 s a run on every arm.

| Round | Tool s a call, MCP · CLI · EgoLite | Wall s, MCP · CLI · EgoLite | Sleeps the agent wrote, s |
|---|---|---|---|
| as built | 0.56 · 0.66 · 0.73 | 537 · 527 · 534 | 41 · 68 · 41 |
| waits fixed | 0.37 · 0.42 · 0.64 | 405 · 376 · 417 | 55 · 44 · 36 |
| and the guide says not to sleep | **0.32** · 0.34 · 0.69 | **381** · 429 · 448 | **0** · 21 · 41 |

- As built, 74 s of MCP's 99 s inside Sedna was `wait`. A `fetch` whose body
  the page never reads gets no `loadingFinished`, so network idle never came
  after `news`'s consent POST and each later wait (the one after every click
  included) ran its 3 s; GitHub's long-lived requests did the same. Network
  idle now counts a request answered 500 ms ago as done and does not wait for
  one already pending for 1 s when the wait starts.
- `{ timeout: 8000 }`, as Playwright passes it, was not read as a timeout, so
  those waits ran Sedna's 10 s default; a bare "Loading" line on GitHub's
  releases (folded assets, never filled in) held `read()` for 2.5 s; and
  `waitForText` did not see a same-origin frame's text that `read` shows.
- Agents sleep after `open`, `click` and `fill` out of habit (300-1500 ms),
  though both already wait. A line in the `script` description and the skill
  took MCP's sleeps from 78 to none; the CLI's fell from 47 to 33.
- Model speed moved between rounds (EgoLite 1.66, 1.36 and 1.36 s a turn), so
  compare wall times within a round: with every fix, MCP Slim took 15% less
  time than EgoLite and the CLI 4% less, two runs a side.
- The turns MCP took over EgoLite were mostly on GitHub (`ghrelease` 7.5
  against 4, `ghdocs` 9 against 5.5 a run): `open` answered while the page
  was still being parsed (`readyState` "loading", 29 of 270 KB), so its text
  was one line, "Skip to content", and the agent read, snapshotted and
  scripted again. An iframe's (or the first blank page's)
  `frameStoppedLoading` had ended the page's load. Now only the main frame's
  events count, and `open` waits until the document is parsed. On the three
  GitHub tasks after that
  (`agent/2026-12-12-tasks-deepseek-flash-web-arrival-3trials.json`, three
  runs a side), MCP Slim took 38 turns, 262k tokens and 84 s; the CLI 43,
  222k and 101 s; EgoLite 44, 453k and 96 s.

**Forms in fewer turns** (2026-12-14, five runs a side,
`agent/2026-12-14-tasks-deepseek-flash-forms-before-5trials.json` and
`-forms-after-5trials.json`; before is the main-branch bundle of
2026-12-14 01:18, after adds the changes below). `settings`, `booking` and
`signup` were tuned on before. `checkout` and `alerts` (group `blind`) were
written alongside these changes, with controls built differently, and were
not used to tune them.

- A page's first `snapshot` ends with its form fields as `fill` names them:
  kind, current value, options (a closed dropdown's too) and the fields in
  hidden tabs or `<details>` that `fill` opens, so one `fill` call sets them
  all. `fill` now also sets a button that opens a listbox (`aria-haspopup`),
  which it could not find before.
- A submit that opens a `confirm()` comes back as `dialog` in `fill`'s answer,
  not as an error from the next read. `{ dialog: "accept" }` answers it and
  reports the page's message. The read after `page.dialog(true)` waits for
  what the answer let go on. After a submit, `fill` waits up to 1.5 s for
  this submit's own status or alert message.
- The first session name a MCP connection's calls give shares the default
  session. Agents often open with no name and go on with `"s"`, and lost `p`
  (11 of 28 MCP traces in the 2026-12-12 v6 round).

| Turns over five runs, before → after | MCP Slim | CLI | EgoLite (after run) |
|---|---|---|---|
| settings | 43 → **18** (p = 0.005) | 44 → 21 (p = 0.01) | 42 |
| checkout (blind) | 32 → **20** (p = 0.005) | 27 → 22 (p = 0.04) | 46 |
| booking | 37 → 34 | 39 → 34 | 44 |
| signup | 58 → 52 | 52 → 47 | 69 |
| alerts (blind) | 50 → 52 | 46 → 43 | 51 |
| all five | 220 → **176** | 208 → 167 | 252 |

One-sided permutation tests on runs. Tokens over the five tasks went from
907k to 751k (MCP) and 1,172k to 917k (CLI); EgoLite used 2,376k. Wall time
went from 349 to 315 s (MCP) and 296 to 269 s (CLI); EgoLite took 605 s.
Every run succeeded except one CLI `signup` before.

- `alerts` did not improve. Its channel is a custom `role=radio` group,
  which `fill` does not set, and typing into its `type=time` quiet-hours
  fields put the text into the price field ("60" became "6022000700"): 6 of
  10 MCP and CLI runs before, all 10 after, since the field list leads agents
  to set the time fields in the same `fill`. The bug predates these changes;
  EgoLite's runs did not hit it. Typing into a field fell back to focusing it
  and inserting text at the focus, and a field in a closed `<details>` does
  not take focus. Now a time, date or colour input, or a field that did not
  take focus, gets its value set whole, and a contenteditable that did not
  take focus is an error instead of text typed elsewhere. Rerun with that fix
  (`agent/2026-12-14-tasks-deepseek-flash-alerts-timefix-5trials.json`, five
  runs a side, all succeeded): MCP 36 turns, the CLI 34, EgoLite 44, and no
  run's price field was overwritten.
- `booking`'s calendar is not a form field, so its first snapshot lists none,
  and agents still click day and slot one turn at a time.

### 0.3.6 against 0.3.7 (2026-12-11)

Both built with `just release --skip-preflight`, from v0.3.6 and from main at
9487609 (0.3.7), and run on the same Apple M5 on AC power, the two versions
taking turns. The reports record the working tree's SHA (9487609 for both)
and `build_profile: dev`, because the bundles were run from a folder without
`release` in its path; both are release builds.

- **One agent: no change.** In `agent/2026-12-11-0.3.6-vs-0.3.7/`
  (`agent-0.3.7.json` ran with `--compare agent-0.3.6.json`), all 19 scenarios
  are `same`. The two largest moves, `e2e_form_flow` +32% and
  `e2e_form_flow_batch` -21%, go opposite ways at p = 0.10.
- **Load at 1 and 4 agents: no change** (`load-30s/`, five rounds a side,
  30 s a level): -4% and -2% throughput, p = 0.42 and 0.84.
- **Load at 8 agents: lower in 0.3.7, not proven.** Over every 8-agent
  reading (`load-10s/`, `load-30s/`, the full runs and `pump-revert/`), 0.3.6
  has a median of 592 units/s (9 runs, 437-682) and 0.3.7 492 (15 runs,
  347-654), p = 0.07.
- **Not the pump change.** A 0.3.7 built with only the `pump.rs` hunk reverted
  (`pump-revert/`, six rounds a side) gave 574 against 515 units/s at 8
  agents, p = 0.18. Two of its runs had a 4-6 ms unit at one agent, where
  every other run of either version had about 22 ms; without them it is 553.
  That is not explained.
- **`snapshot_diff`** missed an async change ("no changes since last
  snapshot") in 2 of 4 runs of each version: it was there before 0.3.7.
- **Launch and memory** (`../2026-12-11-0.3.6-vs-0.3.7/`, `scripts/bench.py`):
  launch median 0.299 s against 0.304 s, 21 starts each, the versions taking
  turns. At rest, 0.3.6 weighed 622-676 MB in both of its rounds; 0.3.7
  631-694 MB in one and 325-601 MB in the other, so no more than 0.3.6. The first pass (`first-pass-*.json`)
  showed 0.3.7 at 0.421 s, from the starts that followed its first launch;
  run in turns, the difference went away.

## Space-Switch & Frame-Pacing Benchmarks

`scripts/perf_space.py` (`just perf-space`) launches a bundled Sedna visibly
with an isolated temporary `HOME`, opens heavy fixture tabs across multiple
Spaces, drives `Next Space` / `Previous Space` switches, and aggregates
`ORBIT_DEV_PERF_LOG` JSONL telemetry (`space_switch`, `pump_stall`,
`native_apply`).

```sh
just perf-space --out target/space.json                                # 4 Spaces × 5 heavy tabs, 24 switches
just perf-space --compare target/space.json --max-p95-frame-gap-ms 33  # regression and frame-gap checks
just perf-space --xctrace                                              # record a Time Profiler trace
```

Useful flags forwarded by `just perf-space`: `--bundle <path>`, `--spaces <n>`,
`--tabs-per-space <n>`, `--switches <n>`, `--out <report.json>`,
`--compare <baseline.json>`, `--regression-pct <pct>`,
`--max-p95-frame-gap-ms <ms>`, `--xctrace`, `--keep-scratch`, and
`--startup-timeout <sec>`.

Keep the test window visible. Setup waits for each new Space to finish
switching before measurement. The event total must match `--switches`.
Use `counts.space_switch_hot` for the number of completed switches to an
awake Space. Only these samples enter `space_switch.*` and the P95 gap
check. A run fails if it has no hot samples, a completed switch with
zero frames, or incomplete frame or switch-state data.

`space_wake.*` and `space_interrupted.*` are reported separately. An
interrupted wake counts as an interruption. Neither group contributes
to the switch comparison. Both reports need comparable hot
`space_switch.max_frame_gap_ms` measurements. Record a fresh baseline
if an older one pooled wakes or interruptions with hot switches.

### Recorded milestones

| File | Milestone | Highlights (p50) |
|---|---|---|
| `baseline-570a0ca.json` | Initial baseline | `open_basic` 186.77 ms, `snapshot_large` 113.77 ms (15,045 B), `click_only` 716.42 ms, `screenshot_viewport` 59.59 ms, `e2e_form_flow` 2,234.45 ms |
| `phase1.json` | Phase 1 (viewport scope, fast click, `batch`) | `open_basic` 70.13 ms, `snapshot_large` payload cut to 332 B, `click_only` 88.21 ms, `e2e_form_flow` 282.91 ms, `e2e_form_flow_batch` 175.83 ms |
| `phase2.json` | Phase 2 (per-tab `DevToolsFfi`, OSR `IOSurface` capture, `snapshot` diff) | `snapshot_basic` 1.93 ms, `screenshot_viewport` 10.91 ms, `e2e_form_flow` 202.79 ms, `concurrent_4_tabs` 11.15 ms |
| `phase4-vs-egolite.json` | Phase 4 (Renderer SHM `RendererBridge`, `dirty_epoch` cache, QuickJS-NG `script`) vs EgoLite | `snapshot_basic` 0.16 ms (vs 2.96 ms), `snapshot_large` 0.18 ms cached / 1.77 ms uncached (vs 12.18 / 12.52 ms), `click_only` 56.66 ms (vs 945.01 ms), `screenshot_viewport` 10.94 ms (vs 83.30 ms), `e2e_form_flow` 113.96 ms (vs 187.97 ms), `script_parallel_4_tabs` 4.26 ms (vs 41.79 ms), `cli_script_cold_start` 4.44 ms (vs 88.90 ms) |
| `phase6-vs-egolite.json` | Phase 5–6 (Stealth & OSR integrity, human native `NSView` `take_over`, apples-to-apples SPA + stealth probe) vs EgoLite (`warmup=2, runs=7`) | Wins 12/12 metrics vs `ego-browser 0.6.3.17`: `snapshot_large_uncached` 1.9 ms (vs 17.0 ms, `-70.3%` bytes), `snapshot_large` cached 0.1 ms (vs 12.9 ms), `screenshot_viewport` 11.9 ms (vs 34.4 ms), `e2e_form_flow_script` 116.1 ms (vs 177.3 ms, `-44.9%` bytes), `spa_async_flow_script` 272.4 ms (vs 354.2 ms), `script_parallel_4_tabs` 2.7 ms (vs 40.3 ms), `cli_script_cold_start` 5.1 ms (vs 116.7 ms), `take_over_human_flow` 109.8 ms; `/stealth` 9/9 parity |
