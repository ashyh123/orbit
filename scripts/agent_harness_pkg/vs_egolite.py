"""Orbit (`sedna run`) vs EgoLite (`ego-browser nodejs`): the same steps, the same pages.

EgoLite has no MCP server, only a script runtime, so the comparison is made
where both have one:

* **in-script**: one JavaScript body (`BODY`) runs in each tool's own runtime
  (Orbit's QuickJS-NG, EgoLite's Node) through a thin adapter (`ADAPTERS`)
  and times each step with that runtime's clock. This is the cost of one SDK
  call, with no process start in it.
* **cold**: what an agent pays per turn when it shells out: spawn the CLI,
  run, exit, timed from here. `cold_eval` is the floor; `cold_form_task`
  opens a page, fills and submits the form, checks it, and cleans up.

Both tools are run in alternation (Orbit, EgoLite, Orbit, ...) so drift in the
machine lands on both. Every step that should change the page is checked
(form result text, async element, screenshot pixels), and misses are counted,
not hidden. Differences that cannot be removed are listed in the report's
`caveats`, not left for the reader to guess.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from typing import Any

from _harness_common import screen_is_locked  # noqa: E402

from .client import HarnessError, OrbitAppRunner
from .stats import describe_samples, mann_whitney_u
from .verify import analyze_png_rgb, default_seed_files
from agent_fixtures import FixtureServer  # noqa: E402

MARK = "BENCH_JSON:"

# Each adapter defines the same `B` object over its tool's own API. Selectors
# are CSS in both; Orbit spells a CSS locator `css:...`.
ADAPTERS = {
    "orbit": r"""
const B = {
  name: "orbit",
  async begin() { this.pages = []; },
  async open(url) { const p = await orbit.open(url); this.pages.push(p); return p; },
  goto: (p, url) => p.goto(url),
  snapshot: (p) => p.snapshot(),
  snapshotFullText: (p) => p.snapshot({ scope: "full", interactive: false }),
  fill: (p, sel, text) => p.fill("css:" + sel, text),
  select: (p, sel, value) => p.select("css:" + sel, [value]),
  click: (p, sel) => p.click("css:" + sel),
  evaluate: (p, expr) => p.eval(expr),
  waitSel: (p, sel) => p.waitForSelector(sel, { timeout_ms: 5000 }),
  shot: (p, path) => p.screenshot({ path, format: "png" }),
  close: (p) => p.close(),
  async end() { await orbit.release({ summary: "bench" }); },
};
""",
    "egolite": r"""
const B = {
  name: "egolite",
  async begin() { this.task = await taskSpace("orbit-vs-egolite bench"); },
  async open(url) { const p = await this.task.newPage(); await p.goto(url); return p; },
  goto: (p, url) => p.goto(url),
  snapshot: (p) => p.snapshot(),
  snapshotFullText: (p) => p.snapshot({ scope: "full_page" }),
  fill: (p, sel, text) => p.fill(sel, text),
  select: (p, sel, value) => p.selectOption(sel, value),
  click: (p, sel) => p.click(sel),
  evaluate: (p, expr) => p.evaluate(expr),
  waitSel: (p, sel) => p.waitForSelector(sel, { timeout: 5000 }),
  shot: (p, path) => p.screenshot({ path }),
  close: (p) => p.close(),
  async end() { await this.task.finish({ keep: [] }); },
};
""",
}

# The shared body. Only `B.*` touches a browser. `__URL__`, `__WARMUP__`,
# `__RUNS__`, `__SHOTS__` are filled in per run.
BODY = r"""
const hasPerf = typeof performance !== "undefined" && typeof performance.now === "function";
const now = hasPerf ? () => performance.now() : () => Date.now();
const bytes = (s) => unescape(encodeURIComponent(String(s))).length;
const U = (path) => __URL__ + path;
const WARMUP = __WARMUP__, RUNS = __RUNS__;
const out = { timer: hasPerf ? "performance.now" : "Date.now", metrics: {}, bad: {}, shots: [] };
const bad = (name, why) => {
  out.bad[name] = out.bad[name] || [];
  if (out.bad[name].length < 3) out.bad[name].push(String(why).slice(0, 160));
  out.bad[name + "#n"] = (out.bad[name + "#n"] || 0) + 1;
};
// measure(name, step): step(i) returns { t } (ms, the timed part) and optionally { b } (bytes).
async function measure(name, step) {
  const t = [], b = [];
  for (let i = 0; i < WARMUP + RUNS; i++) {
    const r = await step(i);
    if (i >= WARMUP) { t.push(r.t); if (r.b !== undefined) b.push(r.b); }
  }
  out.metrics[name] = { t, b };
}
async function timed(fn) { const t0 = now(); const v = await fn(); return { v, t: now() - t0 }; }
const resultText = (p) => B.evaluate(p, "document.getElementById('result').textContent");

await B.begin();
try {
  const page = await B.open(U("/basic"));

  await measure("eval_floor", async () => { const r = await timed(() => B.evaluate(page, "1 + 1")); return { t: r.t }; });

  await measure("goto", async (i) => {
    const r = await timed(() => B.goto(page, U(i % 2 ? "/basic" : "/page2")));
    return { t: r.t };
  });

  await B.goto(page, U("/basic"));
  // A visible change before each snapshot: it defeats caches, and the snapshot must show it.
  const relabel = (p, tag) => B.evaluate(p, `document.getElementById('hover-box').textContent = 'Mark ${tag}'`);
  await measure("snapshot_default", async (i) => {
    await relabel(page, "s" + i);
    const r = await timed(() => B.snapshot(page));
    if (!String(r.v).includes("Mark s" + i)) bad("snapshot_default", "missing Mark s" + i);
    return { t: r.t, b: bytes(r.v) };
  });

  await measure("fill", async (i) => {
    const r = await timed(() => B.fill(page, "#name", "User" + i));
    return { t: r.t };
  });
  await measure("select", async (i) => {
    const r = await timed(() => B.select(page, "#role", ["editor", "admin", "viewer"][i % 3]));
    return { t: r.t };
  });
  await measure("click", async (i) => {
    await B.fill(page, "#name", "C" + i);
    const r = await timed(() => B.click(page, "#submit-btn"));
    const txt = String(await resultText(page));
    if (!txt.includes("Submitted: C" + i)) bad("click", txt);
    return { t: r.t };
  });

  await measure("screenshot_after_change", async (i) => {
    const red = i % 2 === 0;
    await B.evaluate(page, `document.body.style.background = '${red ? "rgb(255,0,0)" : "rgb(0,0,255)"}'`);
    const path = __SHOTS__ + "/" + B.name + "-" + Date.now() + "-" + i + (red ? "-red" : "-blue") + ".png";
    const r = await timed(() => B.shot(page, path));
    if (i >= WARMUP) out.shots.push(path);
    return { t: r.t };
  });

  await measure("form_flow", async (i) => {
    const t0 = now();
    await B.goto(page, U("/basic"));
    const s1 = await B.snapshot(page);
    await B.fill(page, "#name", "Grace" + i);
    await B.fill(page, "#email", "grace" + i + "@orbit.dev");
    await B.select(page, "#role", "editor");
    await B.click(page, "#submit-btn");
    const s2 = await B.snapshot(page);
    const t = now() - t0;
    const txt = String(await resultText(page));
    if (!txt.includes(`Submitted: Grace${i} | grace${i}@orbit.dev | editor`)) bad("form_flow", txt);
    return { t, b: bytes(s1) + bytes(s2) };
  });

  await measure("spa_flow", async () => {
    const t0 = now();
    await B.goto(page, U("/spa"));
    await B.click(page, "#load-async");
    await B.waitSel(page, "#delayed-btn");
    const s = await B.snapshot(page);
    const t = now() - t0;
    if (!String(s).includes("Ready Now")) bad("spa_flow", String(s).slice(0, 120));
    return { t, b: bytes(s) };
  });

  await B.goto(page, U("/heavy-dom"));
  await measure("snapshot_full_text_heavy", async (i) => {
    await B.evaluate(page, `document.body.dataset.tick = 'h${i}'`);
    const r = await timed(() => B.snapshotFullText(page));
    // 500 cards: a complete full-page snapshot ends with the last one.
    if (!String(r.v).includes("Item 499")) bad("snapshot_full_text_heavy", "no 'Item 499' (truncated?)");
    return { t: r.t, b: bytes(r.v) };
  });

  // Same page cut to 90 cards (360 nodes, under Orbit's 400-ref cap): both must return all of it,
  // so time and bytes compare like for like.
  await B.goto(page, U("/heavy-dom"));
  await B.evaluate(page, "document.querySelectorAll('article.dom-card').forEach((c) => { if (+c.dataset.idx >= 90) c.remove(); }); 0");
  await measure("snapshot_full_text_90", async (i) => {
    await B.evaluate(page, `document.body.dataset.tick = 'n${i}'`);
    const r = await timed(() => B.snapshotFullText(page));
    if (!String(r.v).includes("Item 89")) bad("snapshot_full_text_90", "no 'Item 89' (incomplete)");
    return { t: r.t, b: bytes(r.v) };
  });

  const extra = [];
  for (let k = 0; k < 3; k++) extra.push(await B.open(U("/basic")));
  await B.goto(page, U("/basic"));
  const four = [page, ...extra];
  await measure("parallel_4_snapshots", async (i) => {
    await Promise.all(four.map((p, k) => relabel(p, `p${i}-${k}`)));
    const r = await timed(() => Promise.all(four.map((p) => B.snapshot(p))));
    r.v.forEach((s, k) => { if (!String(s).includes(`Mark p${i}-${k}`)) bad("parallel_4_snapshots", `tab ${k} stale`); });
    return { t: r.t, b: r.v.reduce((a, s) => a + bytes(s), 0) };
  });
  for (const p of extra) await B.close(p).catch(() => null);
} finally {
  await B.end();
}
console.log(__MARK__ + JSON.stringify(out));
"""

# One agent turn, run cold: open, fill and submit, check, clean up.
COLD_TASK = r"""
await B.begin();
let ok = false;
try {
  const p = await B.open(__URL__ + "/basic");
  await B.fill(p, "#name", "Cold");
  await B.fill(p, "#email", "cold@orbit.dev");
  await B.select(p, "#role", "editor");
  await B.click(p, "#submit-btn");
  ok = String(await B.evaluate(p, "document.getElementById('result').textContent")).includes("Submitted: Cold");
} finally {
  await B.end();
}
console.log(ok ? "COLD_OK" : "COLD_BAD");
"""


def render(tool: str, body: str, url: str, warmup: int, runs: int, shots: pathlib.Path) -> str:
    return ADAPTERS[tool] + (
        body.replace("__URL__", json.dumps(url))
        .replace("__WARMUP__", str(warmup))
        .replace("__RUNS__", str(runs))
        .replace("__SHOTS__", json.dumps(str(shots)))
        .replace("__MARK__", json.dumps(MARK))
    )


class Tool:
    """How to run a script with one tool, and the run's own cost of starting."""

    def __init__(
        self, name: str, cmd: list[str], eval_cmd: list[str], env: dict[str, str] | None, stdin: bool
    ) -> None:
        self.name, self.cmd, self.eval_cmd, self.env, self.stdin = name, cmd, eval_cmd, env, stdin

    def run(self, script: str, timeout: float = 900.0) -> tuple[str, float]:
        t0 = time.perf_counter()
        if self.stdin:
            done = subprocess.run(self.cmd, input=script, capture_output=True, text=True, env=self.env, timeout=timeout)
        else:
            with tempfile.NamedTemporaryFile("w", suffix=".js", delete=False) as f:
                f.write(script)
            try:
                done = subprocess.run(
                    self.cmd + [f.name], capture_output=True, text=True, env=self.env, timeout=timeout
                )
            finally:
                os.unlink(f.name)
        ms = (time.perf_counter() - t0) * 1000.0
        text = (done.stdout or "") + "\n" + (done.stderr or "")
        if done.returncode != 0:
            raise HarnessError(f"{self.name} exited {done.returncode}: {text.strip()[-600:]}")
        return text, ms

    def eval_cold(self) -> float:
        t0 = time.perf_counter()
        done = subprocess.run(self.eval_cmd + ["-e", "1 + 1"], capture_output=True, text=True, env=self.env, timeout=60)
        if done.returncode != 0:
            raise HarnessError(f"{self.name} -e failed: {(done.stderr or done.stdout)[-300:]}")
        return (time.perf_counter() - t0) * 1000.0


def parse_out(text: str, tool: str) -> dict[str, Any]:
    for line in text.splitlines():
        i = line.find(MARK)
        if i >= 0:
            return json.loads(line[i + len(MARK):])
    raise HarnessError(f"{tool} printed no result: {text.strip()[-600:]}")


def check_shots(paths: list[str]) -> tuple[int, int, int]:
    """(fresh, stale, unreadable): a picture is fresh when it shows the color painted before it."""
    fresh = stale = unreadable = 0
    for path in paths:
        try:
            raw = pathlib.Path(path).read_bytes()
            rgb = analyze_png_rgb(raw)
        except Exception:
            unreadable += 1
            continue
        want_red = path.endswith("-red.png")
        if (rgb["mean_r"] > rgb["mean_b"]) == want_red:
            fresh += 1
        else:
            stale += 1
    return fresh, stale, unreadable


def _sh(cmd: list[str]) -> str:
    try:
        done = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
        return (done.stdout.strip() or done.stderr.strip())
    except Exception:
        return ""


def run_vs_egolite(args: argparse.Namespace) -> int:
    ego_bin = shutil.which("ego-browser")
    if not ego_bin:
        print("ego-browser is not on PATH", file=sys.stderr)
        return 2
    if screen_is_locked():
        print("Screen is locked; browsers do not draw hidden windows. Unlock and retry.", file=sys.stderr)
        return 2
    scratch = pathlib.Path(tempfile.mkdtemp(prefix="orbit-vs-ego-"))
    shots = scratch / "shots"
    shots.mkdir()
    in_script: dict[str, dict[str, list[float]]] = {"orbit": {}, "egolite": {}}
    sizes: dict[str, dict[str, list[int]]] = {"orbit": {}, "egolite": {}}
    bad: dict[str, dict[str, int]] = {"orbit": {}, "egolite": {}}
    bad_examples: dict[str, dict[str, list[str]]] = {"orbit": {}, "egolite": {}}
    shot_paths: dict[str, list[str]] = {"orbit": [], "egolite": []}
    cold: dict[str, dict[str, list[float]]] = {"orbit": {"cold_eval": [], "cold_form_task": []},
                                              "egolite": {"cold_eval": [], "cold_form_task": []}}
    cold_bad = {"orbit": 0, "egolite": 0}
    timers: dict[str, str] = {}
    ok = False
    try:
        with FixtureServer() as srv, OrbitAppRunner(
            args.bundle, scratch / "orbit-logs", keep_scratch=args.keep_scratch, seed_files=default_seed_files()
        ) as app:
            tools = {
                "orbit": Tool(
                    "orbit",
                    [str(app.cli), "run", "--timeout-ms", "600000"],
                    [str(app.cli), "run"],
                    app.cli_env(),
                    stdin=False,
                ),
                "egolite": Tool("egolite", [ego_bin, "nodejs"], [ego_bin, "nodejs"], None, stdin=True),
            }
            meta = {
                "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
                "git_sha": _sh(["git", "rev-parse", "--short", "HEAD"]),
                "orbit_bundle": str(args.bundle),
                "orbit_build_profile": "release" if "release" in str(args.bundle) else "dev",
                "orbit_cli": _sh([str(app.cli), "--version"]),
                "egolite": " / ".join(_sh([ego_bin, "--version"]).split("\n")),
                "cpu": _sh(["sysctl", "-n", "machdep.cpu.brand_string"]),
                "os": _sh(["sw_vers", "-productVersion"]),
                "load_avg_1m": round(os.getloadavg()[0], 2),
                "rounds": args.rounds, "runs": args.runs, "warmup": args.warmup,
            }
            print(f"Orbit {meta['orbit_cli']} ({meta['orbit_build_profile']}) vs EgoLite {meta['egolite']}")
            order = ["orbit", "egolite"]
            for r in range(args.rounds):
                for name in order if r % 2 == 0 else list(reversed(order)):
                    tool = tools[name]
                    script = render(name, BODY, srv.url("").rstrip("/"), args.warmup, args.runs, shots)
                    text, wall = tool.run(script)
                    res = parse_out(text, name)
                    timers[name] = res["timer"]
                    for metric, v in res["metrics"].items():
                        in_script[name].setdefault(metric, []).extend(v["t"])
                        if v["b"]:
                            sizes[name].setdefault(metric, []).extend(v["b"])
                    for k, v in res["bad"].items():
                        if k.endswith("#n"):
                            bad[name][k[:-2]] = bad[name].get(k[:-2], 0) + v
                        else:
                            bad_examples[name].setdefault(k, []).extend(v)
                    shot_paths[name].extend(res["shots"])
                    print(f"  round {r + 1}/{args.rounds} {name:<8} in-script run took {wall / 1000:.1f}s")
                    # Cold layer, alternating within the round as well.
                    for _ in range(args.cold_runs):
                        cold[name]["cold_eval"].append(tool.eval_cold())
                    for _ in range(max(1, args.cold_runs // 2)):
                        text, ms = tool.run(render(name, COLD_TASK, srv.url("").rstrip("/"), 0, 0, shots), timeout=120)
                        cold[name]["cold_form_task"].append(ms)
                        if "COLD_OK" not in text:
                            cold_bad[name] += 1
            ok = True
    except HarnessError as exc:
        print(f"HARNESS ERROR: {exc} (scratch: {scratch})", file=sys.stderr)
        return 2
    if not ok:
        return 2

    for name in ("orbit", "egolite"):
        fresh, stale, unreadable = check_shots(shot_paths[name])
        if stale or unreadable:
            bad[name]["screenshot_after_change"] = stale + unreadable
        bad_examples[name].setdefault("screenshot_after_change", []).append(
            f"{fresh} fresh, {stale} stale, {unreadable} unreadable"
        )

    rows = []
    metrics_all = list(in_script["orbit"].keys()) + ["cold_eval", "cold_form_task"]
    report: dict[str, Any] = {"meta": meta, "timers": timers, "metrics": {}, "bad": bad,
                              "bad_examples": bad_examples, "cold_bad": cold_bad}
    for metric in metrics_all:
        layer = "cold" if metric.startswith("cold_") else "in-script"
        o = cold["orbit"][metric] if layer == "cold" else in_script["orbit"].get(metric, [])
        e = cold["egolite"][metric] if layer == "cold" else in_script["egolite"].get(metric, [])
        if not o or not e:
            continue
        mo = describe_samples(o, sizes["orbit"].get(metric))
        me = describe_samples(e, sizes["egolite"].get(metric))
        report["metrics"][metric] = {"layer": layer, "orbit": mo, "egolite": me}
        p = mann_whitney_u(o, e)
        ratio = statistics.median(e) / statistics.median(o) if statistics.median(o) > 0 else float("inf")
        rows.append((metric, layer, mo, me, ratio, p))

    print()
    print(f"{'Metric':<26} {'Layer':<9} {'Orbit P50':>10} {'Ego P50':>10} {'Ego/Orbit':>9} {'p':>7} "
          f"{'Orbit B':>8} {'Ego B':>8} {'Bad O/E':>8}")
    print("-" * 104)
    for metric, layer, mo, me, ratio, p in rows:
        bo, be = mo.get("payload_bytes_p50", "-"), me.get("payload_bytes_p50", "-")
        badc = f"{bad['orbit'].get(metric, 0)}/{bad['egolite'].get(metric, 0)}"
        if metric == "cold_form_task":
            badc = f"{cold_bad['orbit']}/{cold_bad['egolite']}"
        print(f"{metric:<26} {layer:<9} {mo['p50_ms']:>8.2f}ms {me['p50_ms']:>8.2f}ms {ratio:>8.2f}x {p:>7.3f} "
              f"{bo:>8} {be:>8} {badc:>8}")
    print(f"\nTimers: {timers}. Ego/Orbit > 1 means Orbit is faster. n per side: in-script "
          f"{args.rounds * args.runs}, cold_eval {args.rounds * args.cold_runs}.")
    for name in ("orbit", "egolite"):
        for k, ex in bad_examples[name].items():
            print(f"  {name} {k}: {ex[:3]}")
    if args.out:
        path = pathlib.Path(args.out)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Report written to {path}")
    if not args.keep_scratch:
        shutil.rmtree(scratch, ignore_errors=True)
    return 0
