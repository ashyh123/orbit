"""Agent-side performance benchmark: what an agent driving Orbit waits for.

Every timing is wall-clock as an MCP client sees it: Python -> `sedna mcp`
(stdio JSON-RPC) -> `agent.sock` -> Orbit's main thread -> CEF and back. That
is the latency an agent's loop pays per step, on top of its model's own time.

Three tiers:

* **op**: one tool call. `tabs_floor` and `eval_floor` are the floors: the
  first never touches a page, the second adds one renderer round trip, so
  every other op reads as "floor + its own work".
* **flow**: one task done three ways (one call per step, `batch`, `script`),
  where round trips and response bytes, the agent's token bill, both count.
* **load**: N agents at once, each its own `sedna mcp` connection and so its
  own Space, looping snapshot -> type -> click. Throughput and tail latency
  per N show whether calls serialize on Orbit's main thread.

Method, borrowed from browser perf suites (crossbench, Talos, Pinpoint):
samples are kept raw; each scenario runs in `rounds` blocks, in a shuffled
order per round, in a fresh tab of its own, so drift over the run spreads
across scenarios rather than landing on whichever ran last; each flow checks
the page actually changed, so a fast no-op cannot pass as a fast step; the
comparison against a baseline needs both a threshold and a significance test.
"""

from __future__ import annotations

import argparse
import base64
import concurrent.futures
import dataclasses
import datetime
import json
import math
import os
import pathlib
import platform
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any, Callable

from _harness_common import is_preview_bundle, screen_is_locked  # noqa: E402

from .client import (
    ROOT,
    CheckFailed,
    HarnessError,
    McpClient,
    OrbitAppRunner,
    find_ref,
    parse_tab_id,
    result_image_b64,
    result_text,
)
from .stats import (
    compare_distributions,
    describe_samples,
    format_distribution_table,
    percentile,
)
from .verify import analyze_png_rgb, default_seed_files, sample_orbit_resources
from agent_fixtures import FixtureServer  # noqa: E402

SCHEMA = "orbit-agent-bench/1"
# What `open`/`navigate` add when their load wait (app/src/agent/tools.rs `LOAD`) ran out.
STILL_LOADING = "It is still loading"


# --- Core types -----------------------------------------------------------------


@dataclasses.dataclass
class Sample:
    """One measured iteration: wall time, response bytes, and MCP round trips."""

    ms: float
    bytes: int = 0
    calls: int = 1


@dataclasses.dataclass
class Ctx:
    mcp: McpClient
    srv: FixtureServer
    app: OrbitAppRunner
    opened: list[str] = dataclasses.field(default_factory=list)
    iteration: int = 0
    scenario: str = ""
    # Replies that answered only because a wait ran out ("It is still loading"):
    # the latency is real, but it is a timeout, so it is counted and shown, never hidden in a median.
    load_timeouts: dict[str, int] = dataclasses.field(default_factory=dict)
    # Iterations whose result check failed: the call returned, but the page did not show the work.
    bad: dict[str, int] = dataclasses.field(default_factory=dict)

    # A missed click can also time out. Count the iteration once and keep both observations.
    bad_reasons: dict[str, dict[str, int]] = dataclasses.field(default_factory=dict)

    def mark_bad(self, why: str, *reasons: str) -> None:
        for reason in reasons:
            counts = self.bad_reasons.setdefault(self.scenario, {})
            counts[reason] = counts.get(reason, 0) + 1
        self.bad[self.scenario] = self.bad.get(self.scenario, 0) + 1
        if self.bad[self.scenario] <= 3:
            print(f"  [BAD ] {self.scenario}: {why}", file=sys.stderr)

    def call(self, tool: str, args: dict[str, Any] | None = None, timeout: float = 30.0) -> tuple[str, float, int]:
        res, ms, raw = self.mcp.call_tool(tool, args or {}, timeout=timeout)
        if res.get("isError"):
            raise CheckFailed(f"{tool} failed: {result_text(res)[:300] or res.get('rpcError')}")
        text = result_text(res)
        if STILL_LOADING in text:
            self.load_timeouts[self.scenario] = self.load_timeouts.get(self.scenario, 0) + 1
        return text, ms, raw

    def open_tab(self, path: str) -> str:
        """Open a fixture page in a fresh tab (untimed), wait for it, and track it for teardown."""
        txt, _, _ = self.call("open", {"url": self.srv.url(path)})
        tab = parse_tab_id(txt)
        self.opened.append(tab)
        self.call("wait", {"tab": tab, "for": "load", "timeout_ms": 10000})
        return tab

    def close_opened(self) -> None:
        while self.opened:
            tab = self.opened.pop()
            try:
                self.mcp.call_tool("close_tab", {"tab": tab}, timeout=10.0)
            except Exception:
                pass


Iteration = Callable[[], Sample]


@dataclasses.dataclass(frozen=True)
class Scenario:
    name: str
    tier: str  # "op" | "flow" | "session"
    what: str
    setup: Callable[[Ctx], Iteration]


def _timed(ctx: Ctx, tool: str, args: dict[str, Any] | None = None) -> Sample:
    _, ms, raw = ctx.call(tool, args)
    return Sample(ms, raw, 1)


def _expect_eval(ctx: Ctx, tab: str, expression: str, expected: str, label: str) -> None:
    """Untimed: prove the measured work changed the page (did the work happen?).

    A miss is counted (the `Bad` column) rather than raised, so a scenario that
    sometimes skips its work still shows its timings, and the run still fails.
    """
    got, _, _ = ctx.call("eval", {"tab": tab, "expression": expression})
    if expected not in got:
        ctx.mark_bad(f"{label}: expected {expected!r} in {got[:120]!r}")


RESULT_JS = "document.getElementById('result').textContent"


# --- op tier --------------------------------------------------------------------


def _tabs_floor(ctx: Ctx) -> Iteration:
    ctx.open_tab("/basic")
    return lambda: _timed(ctx, "tabs")


def _eval_floor(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")
    return lambda: _timed(ctx, "eval", {"tab": tab, "expression": "1 + 1"})


def _open_basic(ctx: Ctx) -> Iteration:
    def it() -> Sample:
        txt, ms, raw = ctx.call("open", {"url": ctx.srv.url("/basic")}, timeout=60.0)
        ctx.mcp.call_tool("close_tab", {"tab": parse_tab_id(txt)}, timeout=10.0)
        return Sample(ms, raw)

    return it


def _navigate_basic(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")
    paths = ["/page2", "/basic"]

    def it() -> Sample:
        ctx.iteration += 1
        return _timed(ctx, "navigate", {"tab": tab, "url": ctx.srv.url(paths[ctx.iteration % 2])})

    return it


def _snapshot_basic(ctx: Ctx) -> Iteration:
    # Unchanged page, repeated: the dirty-epoch cache path. Same as the old bench.
    tab = ctx.open_tab("/basic")
    return lambda: _timed(ctx, "snapshot", {"tab": tab})


def _snapshot_basic_uncached(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")

    def it() -> Sample:
        ctx.iteration += 1
        ctx.call("eval", {"tab": tab, "expression": f"document.body.dataset.tick = '{ctx.iteration}'"})
        return _timed(ctx, "snapshot", {"tab": tab})

    return it


def _snapshot_heavy_dom(ctx: Ctx) -> Iteration:
    # 500 cards, whole page, text included: the large-payload end of snapshot.
    tab = ctx.open_tab("/heavy-dom")

    def it() -> Sample:
        ctx.iteration += 1
        ctx.call("eval", {"tab": tab, "expression": f"document.body.dataset.tick = '{ctx.iteration}'"})
        return _timed(ctx, "snapshot", {"tab": tab, "scope": "full", "interactive": False})

    return it


SPA_STATE_JS = """({
    clicks: window.spaClicks || [],
    ready: location.pathname + location.search === "/spa?step=2" &&
        document.querySelectorAll("#spa-area #delayed-btn").length === 1 &&
        document.getElementById("delayed-btn").textContent === "Ready Now"
})"""


def _check_spa(ctx: Ctx, tab: str, happened: bool, snapshot: bool, *, diff: bool) -> None:
    """Inspect the final document outside the measurement, even after a wait timeout."""
    text, _, _ = ctx.call("eval", {"tab": tab, "expression": SPA_STATE_JS})
    state = json.loads(text)
    clicks = state["clicks"]
    reasons = []
    if not happened:
        reasons.append("wait_timeout")
    if not clicks:
        reasons.append("missed_click")
    elif len(clicks) > 1:
        reasons.append("duplicate_click")
    elif clicks[0] is not True:
        reasons.append("untrusted_click")
    elif not state["ready"]:
        reasons.append("missing_result")
    elif happened and not snapshot:
        reasons.append("missing_diff" if diff else "missing_snapshot")
    if reasons:
        ctx.mark_bad(", ".join(reasons), *reasons)


def _snapshot_diff(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/spa")

    def it() -> Sample:
        ctx.call("navigate", {"tab": tab, "url": ctx.srv.url("/spa")})
        snap, _, _ = ctx.call("snapshot", {"tab": tab, "scope": "full"})
        ctx.call("click", {"tab": tab, "ref": find_ref(snap, "Load Async")})
        wait, _, _ = ctx.call("wait", {"tab": tab, "for": "text", "value": "Ready Now", "timeout_ms": 5000})
        txt, ms, raw = ctx.call("snapshot", {"tab": tab, "scope": "full", "diff": True})
        _check_spa(ctx, tab, wait.strip() == "It happened.", "Ready Now" in txt, diff=True)
        return Sample(ms, raw)

    return it


def _basic_refs(ctx: Ctx, tab: str) -> dict[str, str]:
    snap, _, _ = ctx.call("snapshot", {"tab": tab})
    return {k: find_ref(snap, k) for k in ("Name", "Email", "Role", "Submit Form")}


def _type_only(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")
    refs = _basic_refs(ctx, tab)

    def it() -> Sample:
        ctx.iteration += 1
        return _timed(ctx, "type", {"tab": tab, "ref": refs["Name"], "text": f"User{ctx.iteration}", "clear": True})

    return it


def _click_only(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")
    refs = _basic_refs(ctx, tab)

    def it() -> Sample:
        ctx.iteration += 1
        ctx.call("type", {"tab": tab, "ref": refs["Name"], "text": f"C{ctx.iteration}", "clear": True})
        s = _timed(ctx, "click", {"tab": tab, "ref": refs["Submit Form"]})
        _expect_eval(ctx, tab, RESULT_JS, f"Submitted: C{ctx.iteration}", "click_only")
        return s

    return it


def _select_only(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")
    refs = _basic_refs(ctx, tab)
    values = ["editor", "admin", "viewer"]

    def it() -> Sample:
        ctx.iteration += 1
        return _timed(ctx, "select", {"tab": tab, "ref": refs["Role"], "values": [values[ctx.iteration % 3]]})

    return it


def _screenshot_viewport(ctx: Ctx) -> Iteration:
    # Unchanged page: Orbit answers from the last captured frame, so this is the cached path.
    tab = ctx.open_tab("/basic")
    return lambda: _timed(ctx, "screenshot", {"tab": tab})


def _screenshot_after_change(ctx: Ctx) -> Iteration:
    # What an agent does after acting: the page repainted, so the picture must show the new pixels.
    # PNG so the colors can be checked exactly; a picture of the previous state counts as bad.
    tab = ctx.open_tab("/basic")

    def it() -> Sample:
        ctx.iteration += 1
        red = ctx.iteration % 2 == 0
        color = "rgb(255,0,0)" if red else "rgb(0,0,255)"
        ctx.call("eval", {"tab": tab, "expression": f"document.body.style.background = '{color}'"})
        res, ms, raw = ctx.mcp.call_tool("screenshot", {"tab": tab, "format": "png"})
        if res.get("isError"):
            raise CheckFailed(f"screenshot failed: {result_text(res)[:200]}")
        b64, _ = result_image_b64(res)
        rgb = analyze_png_rgb(base64.b64decode(b64 or ""))
        shows_red = rgb["mean_r"] > rgb["mean_b"]
        if shows_red != red:
            ctx.mark_bad(f"asked after painting {color}, got mean rgb "
                         f"({rgb['mean_r']:.0f},{rgb['mean_g']:.0f},{rgb['mean_b']:.0f})")
        return Sample(ms, raw)

    return it


def _cli_script_cold_start(ctx: Ctx) -> Iteration:
    env = ctx.app.cli_env()

    def it() -> Sample:
        t0 = time.perf_counter()
        done = subprocess.run(
            [str(ctx.app.cli), "run", "-e", "1 + 1"], env=env, capture_output=True, text=True, timeout=30
        )
        ms = (time.perf_counter() - t0) * 1000.0
        if done.returncode != 0 or "2" not in done.stdout:
            raise CheckFailed(f"`sedna run -e` failed rc={done.returncode}: {done.stderr[:300]!r}")
        return Sample(ms, len(done.stdout.encode()), 1)

    return it


# --- session tier -----------------------------------------------------------------


def _session_cold_open(ctx: Ctx) -> Iteration:
    """A new agent: spawn `sedna mcp`, initialize, open a page (new Space), release it."""

    def it() -> Sample:
        t0 = time.perf_counter()
        total = 0
        with ctx.app.mcp_client() as mcp:
            mcp.initialize(client_name="orbit-bench-cold")
            for tool, args in (("open", {"url": ctx.srv.url("/basic")}), ("release", {"summary": "bench"})):
                res, _, raw = mcp.call_tool(tool, args)
                if res.get("isError"):
                    raise CheckFailed(f"session_cold_open {tool}: {result_text(res)[:200]}")
                total += raw
            ms = (time.perf_counter() - t0) * 1000.0
        return Sample(ms, total, 3)

    return it


# --- flow tier --------------------------------------------------------------------

FORM_CHECK = "Submitted: Grace{i} | grace{i}@orbit.dev | editor"


def _form_flow(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")

    def it() -> Sample:
        ctx.iteration += 1
        i = ctx.iteration
        t0 = time.perf_counter()
        total, calls = 0, 0
        for tool, args in (("navigate", {"tab": tab, "url": ctx.srv.url("/basic")}), ("snapshot", {"tab": tab})):
            txt, _, raw = ctx.call(tool, args)
            total, calls = total + raw, calls + 1
        refs = {k: find_ref(txt, k) for k in ("Name", "Email", "Role", "Submit Form")}
        for tool, args in (
            ("type", {"tab": tab, "ref": refs["Name"], "text": f"Grace{i}", "clear": True}),
            ("type", {"tab": tab, "ref": refs["Email"], "text": f"grace{i}@orbit.dev", "clear": True}),
            ("select", {"tab": tab, "ref": refs["Role"], "values": ["editor"]}),
            ("click", {"tab": tab, "ref": refs["Submit Form"]}),
            ("snapshot", {"tab": tab}),
        ):
            _, _, raw = ctx.call(tool, args)
            total, calls = total + raw, calls + 1
        ms = (time.perf_counter() - t0) * 1000.0
        _expect_eval(ctx, tab, RESULT_JS, FORM_CHECK.format(i=i), "e2e_form_flow")
        return Sample(ms, total, calls)

    return it


def _form_flow_batch(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")

    def it() -> Sample:
        ctx.iteration += 1
        i = ctx.iteration
        t0 = time.perf_counter()
        _, _, b1 = ctx.call("navigate", {"tab": tab, "url": ctx.srv.url("/basic")})
        snap, _, b2 = ctx.call("snapshot", {"tab": tab})
        refs = {k: find_ref(snap, k) for k in ("Name", "Email", "Role", "Submit Form")}
        steps = [
            {"tool": "type", "args": {"tab": tab, "ref": refs["Name"], "text": f"Grace{i}", "clear": True}},
            {"tool": "type", "args": {"tab": tab, "ref": refs["Email"], "text": f"grace{i}@orbit.dev", "clear": True}},
            {"tool": "select", "args": {"tab": tab, "ref": refs["Role"], "values": ["editor"]}},
            {"tool": "click", "args": {"tab": tab, "ref": refs["Submit Form"]}},
        ]
        _, _, b3 = ctx.call("batch", {"steps": steps, "then_snapshot": True})
        ms = (time.perf_counter() - t0) * 1000.0
        _expect_eval(ctx, tab, RESULT_JS, FORM_CHECK.format(i=i), "e2e_form_flow_batch")
        return Sample(ms, b1 + b2 + b3, 3)

    return it


def _form_flow_script(ctx: Ctx) -> Iteration:
    tab = ctx.open_tab("/basic")

    def it() -> Sample:
        ctx.iteration += 1
        i = ctx.iteration
        code = f"""
const page = orbit.page({json.dumps(tab)});
await page.goto({json.dumps(ctx.srv.url('/basic'))});
const s1 = await page.snapshot();
await page.type(findRef(s1, "Name"), {json.dumps(f"Grace{i}")}, {{ clear: true }});
await page.type(findRef(s1, "Email"), {json.dumps(f"grace{i}@orbit.dev")}, {{ clear: true }});
await page.select(findRef(s1, "Role"), ["editor"]);
await page.click(findRef(s1, "Submit Form"));
await page.snapshot();
"""
        s = _timed(ctx, "script", {"code": code})
        _expect_eval(ctx, tab, RESULT_JS, FORM_CHECK.format(i=i), "e2e_form_flow_script")
        return s

    return it


def _spa_async_flow_script(ctx: Ctx) -> Iteration:
    # Includes the fixture's own 180 ms setTimeout: the floor of this flow is ~180 ms by design.
    tab = ctx.open_tab("/spa")
    code = f"""
const page = orbit.page({json.dumps(tab)});
await page.goto({json.dumps(ctx.srv.url('/spa'))});
const s1 = await page.snapshot();
await page.click(findRef(s1, "Load Async"));
const wait = await page.waitForText("Ready Now", 5000);
const after = await page.snapshot();
return {{ happened: wait.happened === true, snapshot: after.includes("Ready Now") }};
"""

    def it() -> Sample:
        text, ms, raw = ctx.call("script", {"code": code})
        result = json.loads(text)
        _check_spa(ctx, tab, result["happened"], result["snapshot"], diff=False)
        return Sample(ms, raw)

    return it


def _script_parallel_4_tabs(ctx: Ctx) -> Iteration:
    tabs = [ctx.open_tab(p) for p in ("/basic", "/page2", "/spa", "/long")]
    code = f"""
const ids = {json.dumps(tabs)};
const snaps = await Promise.all(ids.map((id) => orbit.page(id).snapshot()));
snaps.length
"""

    def it() -> Sample:
        txt, ms, raw = ctx.call("script", {"code": code})
        if "4" not in txt:
            raise CheckFailed(f"script_parallel_4_tabs returned {txt[:200]!r}")
        return Sample(ms, raw)

    return it


SCENARIOS: list[Scenario] = [
    Scenario("tabs_floor", "op", "`tabs`: agent IPC + main thread, no page", _tabs_floor),
    Scenario("eval_floor", "op", "`eval 1+1`: floor plus one renderer round trip", _eval_floor),
    Scenario("open_basic", "op", "`open` a new tab and wait for it to load", _open_basic),
    Scenario("navigate_basic", "op", "`navigate` between two small pages", _navigate_basic),
    Scenario("snapshot_basic", "op", "`snapshot` of an unchanged small page (cache)", _snapshot_basic),
    Scenario("snapshot_basic_uncached", "op", "`snapshot` of a small page just mutated", _snapshot_basic_uncached),
    Scenario("snapshot_heavy_dom", "op", "full-page text `snapshot` of 500 cards", _snapshot_heavy_dom),
    Scenario("snapshot_diff", "op", "`snapshot diff` after an async DOM change", _snapshot_diff),
    Scenario("type_only", "op", "`type` into a field (clear first)", _type_only),
    Scenario("click_only", "op", "`click` a submit button (checked)", _click_only),
    Scenario("select_only", "op", "`select` an option", _select_only),
    Scenario("screenshot_viewport", "op", "`screenshot` of an unchanged page (cached frame)", _screenshot_viewport),
    Scenario("screenshot_after_change", "op", "PNG `screenshot` right after a repaint, pixels checked", _screenshot_after_change),
    Scenario("cli_script_cold_start", "op", "spawn `sedna run -e '1 + 1'`", _cli_script_cold_start),
    Scenario("session_cold_open", "session", "spawn `sedna mcp`, initialize, open, release", _session_cold_open),
    Scenario("e2e_form_flow", "flow", "form task, one call per step (7 calls)", _form_flow),
    Scenario("e2e_form_flow_batch", "flow", "form task with `batch` (3 calls)", _form_flow_batch),
    Scenario("e2e_form_flow_script", "flow", "form task as one `script`", _form_flow_script),
    Scenario("spa_async_flow_script", "flow", "SPA click + wait for async text (180 ms built in)", _spa_async_flow_script),
    Scenario("script_parallel_4_tabs", "flow", "`script` snapshots 4 tabs with Promise.all", _script_parallel_4_tabs),
]


def select_scenarios(only: list[str], skip: list[str]) -> list[Scenario]:
    """`only`/`skip` take scenario names or tier names (op, flow, session)."""
    known = {s.name for s in SCENARIOS} | {s.tier for s in SCENARIOS}
    unknown = sorted((set(only) | set(skip)) - known - {"load"})
    if unknown:
        raise HarnessError(f"unknown scenario or tier: {', '.join(unknown)} (see --list)")
    picked = [s for s in SCENARIOS if not only or s.name in only or s.tier in only]
    return [s for s in picked if s.name not in skip and s.tier not in skip]


def run_scenarios(
    ctx: Ctx,
    scenarios: list[Scenario],
    rounds: int,
    runs: int,
    warmup: int,
    seed: int,
    verbose: bool,
) -> tuple[dict[str, Any], dict[str, str]]:
    rng = random.Random(seed)
    samples: dict[str, list[Sample]] = {s.name: [] for s in scenarios}
    errors: dict[str, str] = {}
    for r in range(rounds):
        order = list(scenarios)
        rng.shuffle(order)
        for sc in order:
            if sc.name in errors:
                continue
            try:
                ctx.iteration = 0
                ctx.scenario = sc.name
                it = sc.setup(ctx)
                for _ in range(warmup):
                    it()
                for _ in range(runs):
                    samples[sc.name].append(it())
            except Exception as exc:  # keep going: one broken tool should not hide the rest
                errors[sc.name] = str(exc).splitlines()[0] if str(exc) else exc.__class__.__name__
                print(f"  [FAIL] {sc.name}: {errors[sc.name]}", file=sys.stderr)
            finally:
                ctx.close_opened()
            if verbose and sc.name not in errors:
                med = statistics.median(s.ms for s in samples[sc.name][-runs:])
                print(f"  round {r + 1}/{rounds} {sc.name:<26} p50 {med:8.2f} ms")
    metrics: dict[str, Any] = {}
    for sc in scenarios:
        got = samples[sc.name]
        if sc.name in errors or not got:
            continue
        m = describe_samples([s.ms for s in got], [s.bytes for s in got], calls=got[0].calls)
        m["tier"] = sc.tier
        if ctx.load_timeouts.get(sc.name):
            # Counted over warmup, setup and measured calls alike.
            m["load_timeouts"] = ctx.load_timeouts[sc.name]
        if ctx.bad.get(sc.name):
            m["bad"] = ctx.bad[sc.name]  # over warmup and measured iterations
        if ctx.bad_reasons.get(sc.name):
            m["bad_reasons"] = ctx.bad_reasons[sc.name]
        metrics[sc.name] = m
    for name, n in ctx.bad.items():
        if name not in errors:
            errors[name] = f"{n} iteration(s) returned without the page showing the work"
    return metrics, errors


# --- load tier --------------------------------------------------------------------


def _load_worker(
    app: OrbitAppRunner,
    srv: FixtureServer,
    worker: int,
    ready: threading.Barrier,
    measure_from: float,
    stop_at: float,
) -> dict[str, Any]:
    unit_ms: list[float] = []
    call_ms: list[float] = []
    errors = 0
    with app.mcp_client() as mcp:
        mcp.initialize(client_name=f"orbit-bench-load-{worker}")

        def call(tool: str, args: dict[str, Any]) -> tuple[str, float]:
            res, ms, _ = mcp.call_tool(tool, args)
            if res.get("isError"):
                raise CheckFailed(f"load {tool}: {result_text(res)[:200]}")
            return result_text(res), ms

        tab = parse_tab_id(call("open", {"url": srv.url("/basic")})[0])
        call("wait", {"tab": tab, "for": "load", "timeout_ms": 10000})
        ready.wait(timeout=60)
        t_base = time.perf_counter()
        i = 0
        while time.perf_counter() < t_base + stop_at:
            i += 1
            t0 = time.perf_counter()
            try:
                snap, ms1 = call("snapshot", {"tab": tab})
                _, ms2 = call("type", {"tab": tab, "ref": find_ref(snap, "Name"), "text": f"W{worker}-{i}", "clear": True})
                _, ms3 = call("click", {"tab": tab, "ref": find_ref(snap, "Submit Form")})
            except Exception:
                errors += 1
                continue
            if t0 >= t_base + measure_from:
                unit_ms.append((time.perf_counter() - t0) * 1000.0)
                call_ms.extend((ms1, ms2, ms3))
        # Prove the loop changed the page, not merely returned.
        res, _, _ = mcp.call_tool("eval", {"tab": tab, "expression": RESULT_JS})
        proved = f"Submitted: W{worker}-" in result_text(res)
        try:
            mcp.call_tool("release", {"summary": "bench load"}, timeout=15.0)
        except Exception:
            pass
    return {"unit_ms": unit_ms, "call_ms": call_ms, "errors": errors, "proved": proved}


def run_load(
    app: OrbitAppRunner,
    srv: FixtureServer,
    levels: list[int],
    seconds: float,
    warmup_s: float,
) -> dict[str, Any]:
    out: dict[str, Any] = {"unit": "snapshot -> type -> click on /basic", "seconds": seconds, "levels": {}}
    base_thr: float | None = None
    for n in levels:
        rss_before = sample_orbit_resources(app.proc.pid if app.proc else None)
        ready = threading.Barrier(n + 1)
        with concurrent.futures.ThreadPoolExecutor(max_workers=n) as pool:
            futs = [
                pool.submit(_load_worker, app, srv, w, ready, warmup_s, warmup_s + seconds)
                for w in range(n)
            ]
            ready.wait(timeout=60)  # every agent has its Space and page before anyone starts
            results = [f.result(timeout=warmup_s + seconds + 120) for f in futs]
        rss_after = sample_orbit_resources(app.proc.pid if app.proc else None)
        units = [u for r in results for u in r["unit_ms"]]
        calls = [c for r in results for c in r["call_ms"]]
        thr = len(units) / seconds
        if base_thr is None:
            base_thr = thr
        level = {
            "agents": n,
            "units": len(units),
            "throughput_units_per_s": round(thr, 2),
            "scaling_efficiency": round(thr / (base_thr * n), 3) if base_thr else None,
            "unit": describe_samples(units) if units else {},
            "call_p50_ms": round(percentile(calls, 50), 2) if calls else None,
            "call_p99_ms": round(percentile(calls, 99), 2) if len(calls) >= 100 else None,
            "errors": sum(r["errors"] for r in results),
            "all_workers_proved": all(r["proved"] for r in results),
            "rss_mb_before": rss_before.get("total_rss_mb"),
            "rss_mb_after": rss_after.get("total_rss_mb"),
        }
        level["unit"].pop("samples_ms", None)  # thousands of samples: keep the report readable
        out["levels"][str(n)] = level
        print(
            f"  load N={n:<2} {thr:7.1f} units/s  eff {level['scaling_efficiency']}  "
            f"unit p50 {level['unit'].get('p50_ms', 0):.1f} ms p99 {level['unit'].get('p99_ms', '-')}  "
            f"errors {level['errors']}"
        )
    return out


# --- environment ------------------------------------------------------------------


def _sh(cmd: list[str]) -> str:
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=10).stdout.strip()
    except Exception:
        return ""


def collect_meta(args: argparse.Namespace, app_cli: pathlib.Path | None) -> tuple[dict[str, Any], list[str]]:
    """Record what the numbers depend on, and warn about conditions that skew them."""
    warnings: list[str] = []
    preview = app_cli is not None and is_preview_bundle(app_cli)
    meta: dict[str, Any] = {
        "schema": SCHEMA,
        "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "git_sha": _sh(["git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"]),
        "git_dirty": bool(_sh(["git", "-C", str(ROOT), "status", "--porcelain", "--untracked-files=no"])),
        "bundle": str(args.bundle),
        "build_profile": "release" if preview or "release" in str(args.bundle) else "dev",
        "cli_version": _sh([str(app_cli), "--version"]) if app_cli else "",
        "os": f"{platform.system()} {platform.mac_ver()[0] or platform.release()}",
        "arch": platform.machine(),
        "cpu": _sh(["sysctl", "-n", "machdep.cpu.brand_string"]),
        "cpu_count": os.cpu_count(),
        "load_avg_1m": round(os.getloadavg()[0], 2),
        "rounds": args.rounds,
        "runs": args.runs,
        "warmup": args.warmup,
        "seed": args.seed,
    }
    if sys.platform == "darwin":
        batt = _sh(["pmset", "-g", "batt"])
        meta["power"] = "ac" if "AC Power" in batt else ("battery" if "Battery Power" in batt else "unknown")
        meta["low_power_mode"] = any(
            line.split()[-1] == "1" for line in _sh(["pmset", "-g"]).splitlines() if "lowpowermode" in line
        )
        if meta["power"] == "battery":
            warnings.append("running on battery: CPU may be throttled; plug in for numbers you keep")
        if meta["low_power_mode"]:
            warnings.append("Low Power Mode is on: numbers will be slower than normal")
    if meta["build_profile"] == "dev":
        warnings.append("dev-profile bundle: fine for A/B within one profile, not for published numbers")
    if meta["git_dirty"]:
        warnings.append("working tree has uncommitted changes")
    if meta["load_avg_1m"] > (os.cpu_count() or 8) * 0.5:
        warnings.append(f"machine is busy (1-min load {meta['load_avg_1m']})")
    return meta, warnings


# --- reporting --------------------------------------------------------------------


def format_metrics_table(metrics: dict[str, Any]) -> str:
    lines = [
        f"{'Scenario':<26} {'Tier':<8} {'n':>4} {'P50':>9} {'95% CI of P50':>19} {'P90':>9} {'Calls':>5} "
        f"{'~Tokens':>8} {'Timeouts':>8} {'Bad':>4}",
        "-" * 110,
    ]
    for tier in ("op", "session", "flow"):
        for name, m in metrics.items():
            if m.get("tier") != tier:
                continue
            lo, hi = m.get("ci95_p50_ms", [0, 0])
            tokens = m.get("est_tokens_p50", "-")
            lines.append(
                f"{name:<26} {tier:<8} {m['runs']:>4} {m['p50_ms']:>7.2f}ms {f'[{lo:.2f}, {hi:.2f}]':>19} "
                f"{m.get('p90_ms', 0):>7.2f}ms {m.get('calls', 1):>5} {tokens:>8} {m.get('load_timeouts', '-'):>8} {m.get('bad', '-'):>4}"
            )
    return "\n".join(lines)


def run_bench(args: argparse.Namespace) -> int:
    if args.vs_egolite:
        from .vs_egolite import run_vs_egolite

        return run_vs_egolite(args)
    if args.list:
        for s in SCENARIOS:
            print(f"{s.name:<26} {s.tier:<8} {s.what}")
        print(f"{'load':<26} {'load':<8} N concurrent agents (--load-levels), snapshot -> type -> click")
        return 0
    try:
        scenarios = select_scenarios(args.only, args.skip)
    except HarnessError as exc:
        print(exc, file=sys.stderr)
        return 2
    want_load = not args.no_load and ("load" in args.only or not args.only) and "load" not in args.skip
    if not scenarios and not want_load:
        print("No scenarios selected (see --list)", file=sys.stderr)
        return 2
    if scenarios and (args.rounds < 1 or args.runs < 1):
        print("--rounds and --runs must both be positive", file=sys.stderr)
        return 2
    levels = []
    if want_load:
        try:
            levels = [int(x) for x in args.load_levels.split(",")]
        except ValueError:
            levels = []
        if not levels or min(levels) < 1:
            print("--load-levels requires positive worker counts", file=sys.stderr)
            return 2
        if not math.isfinite(args.load_seconds) or args.load_seconds <= 0:
            print("--load-seconds must be positive and finite", file=sys.stderr)
            return 2

    if screen_is_locked():
        print("Screen is locked; Orbit does not draw a hidden window. Unlock and retry.", file=sys.stderr)
        return 2

    out_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-bench-agent-"))
    failed = True
    try:
        with FixtureServer() as srv, OrbitAppRunner(
            args.bundle, out_dir, keep_scratch=args.keep_scratch, seed_files=default_seed_files()
        ) as app:
            meta, warnings = collect_meta(args, app.cli)
            for w in warnings:
                print(f"warning: {w}", file=sys.stderr)
            print(f"Agent bench @ {meta['git_sha']}{' (dirty)' if meta['git_dirty'] else ''}, {meta['cli_version']}, "
                  f"{meta['build_profile']} bundle, {args.rounds}x{args.runs} samples/scenario")
            root_pid = app.proc.pid if app.proc else None
            rss_start = sample_orbit_resources(root_pid)
            metrics: dict[str, Any] = {}
            errors: dict[str, str] = {}
            if scenarios:
                with app.mcp_client() as mcp:
                    mcp.initialize(client_name="orbit-bench")
                    ctx = Ctx(mcp=mcp, srv=srv, app=app)
                    # An anchor tab keeps this connection's Space alive while scenarios open and close theirs.
                    anchor_txt, _, _ = ctx.call("open", {"url": srv.url("/page2")})
                    anchor = parse_tab_id(anchor_txt)
                    metrics, errors = run_scenarios(
                        ctx, scenarios, args.rounds, args.runs, args.warmup, args.seed, args.verbose
                    )
                    ctx.opened.append(anchor)
                    ctx.close_opened()
                    mcp.call_tool("release", {"summary": "orbit agent bench"}, timeout=15.0)
            rss_mid = sample_orbit_resources(root_pid)
            load = run_load(app, srv, levels, args.load_seconds, args.load_warmup) if levels else None
            rss_end = sample_orbit_resources(root_pid)
    except HarnessError as exc:
        print(f"HARNESS ERROR: {exc} (logs: {out_dir})", file=sys.stderr)
        return 2
    else:
        load_bad = bool(load) and any(
            not lv["units"] or lv["errors"] or not lv["all_workers_proved"] for lv in load["levels"].values()
        )
        failed = bool(errors) or load_bad
    finally:
        if not failed and not args.keep_scratch:
            shutil.rmtree(out_dir, ignore_errors=True)

    print()
    print(format_metrics_table(metrics))
    timed_out = {k: m["load_timeouts"] for k, m in metrics.items() if m.get("load_timeouts")}
    if timed_out:
        print(
            f"\nwarning: `open`/`navigate` answered \"{STILL_LOADING}\" after their full load wait "
            f"in {timed_out}: a missed load signal, not a slow page (fixtures are local and tiny).",
            file=sys.stderr,
        )
    resources = {
        "rss_mb_start": rss_start.get("total_rss_mb"),
        "rss_mb_after_scenarios": rss_mid.get("total_rss_mb"),
        "rss_mb_end": rss_end.get("total_rss_mb"),
        "proc_count_end": rss_end.get("proc_count"),
    }
    print(f"\nOrbit RSS: {resources['rss_mb_start']} MB -> {resources['rss_mb_after_scenarios']} MB "
          f"(scenarios) -> {resources['rss_mb_end']} MB (load)")
    report = {"meta": meta, "warnings": warnings, "metrics": metrics, "errors": errors, "load": load,
              "resources": resources}
    # Read the prior run before --out can replace it.
    compare_ok = True
    if args.compare:
        baseline = json.loads(pathlib.Path(args.compare).read_text(encoding="utf-8"))
        compare_ok, rows = compare_distributions(baseline, report, args.regression_pct, args.alpha)
        print(f"\nvs {args.compare} (regressed = median +{args.regression_pct:.0f}% and p < {args.alpha}):")
        print(format_distribution_table(rows))
    if args.out:
        path = pathlib.Path(args.out)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Report written to {path}")

    if failed:
        print(f"\nFailures: {errors or 'load errors'} (logs: {out_dir})", file=sys.stderr)
    return 1 if (failed or not compare_ok) else 0


def parse_args(argv: list[str] | None = None, default_bundle: pathlib.Path | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Orbit agent-side performance benchmark")
    p.add_argument("--bundle", type=pathlib.Path, default=default_bundle)
    p.add_argument("--out", help="write the full report (every sample) as JSON")
    p.add_argument("--compare", help="a previous report or docs/benchmarks/agent/*.json")
    p.add_argument("--regression-pct", type=float, default=10.0)
    p.add_argument("--alpha", type=float, default=0.01, help="Mann-Whitney significance level")
    p.add_argument("--rounds", type=int, default=3, help="blocks per scenario, in shuffled order")
    p.add_argument("--runs", type=int, default=10, help="measured samples per block")
    p.add_argument("--warmup", type=int, default=2, help="unmeasured samples per block")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--only", action="append", default=[], help="scenario or tier (op, session, flow, load)")
    p.add_argument("--skip", action="append", default=[])
    p.add_argument("--list", action="store_true")
    p.add_argument("--load-levels", default="1,2,4,8", help="concurrent agents per load level")
    p.add_argument("--load-seconds", type=float, default=10.0)
    p.add_argument("--load-warmup", type=float, default=2.0)
    p.add_argument("--no-load", action="store_true")
    p.add_argument("--vs-egolite", action="store_true",
                   help="compare with EgoLite: the same script steps in `sedna run` and `ego-browser nodejs`")
    p.add_argument("--cold-runs", type=int, default=10, help="--vs-egolite: cold CLI starts per round")
    p.add_argument("--keep-scratch", action="store_true")
    p.add_argument("--verbose", action="store_true")
    return p.parse_args(argv)
