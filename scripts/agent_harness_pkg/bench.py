"""Performance benchmarks (`--mode bench`) for Orbit Agent and ego-lite."""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any

from agent_fixtures import FixtureServer

from .client import (
    ROOT,
    CheckFailed,
    HarnessError,
    McpClient,
    OrbitAppRunner,
    find_ref,
    parse_tab_id,
    require_ok,
    result_text,
)
from .stats import compare_benchmarks, format_compare_table, summarize_samples


def _git_sha() -> str:
    try:
        return subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"], text=True).strip()
    except Exception:
        return "unknown"


def _cli_version(cli: pathlib.Path) -> str:
    try:
        return subprocess.check_output([str(cli), "--version"], text=True, timeout=5).strip()
    except Exception:
        return "unknown"


def _egolite_version(ego_bin: str) -> str:
    try:
        out = subprocess.check_output([ego_bin, "--version"], text=True, timeout=5).strip()
        return " | ".join(line.strip() for line in out.splitlines() if line.strip())
    except Exception:
        return "unknown"


def _default_space_id(profile_dir: pathlib.Path) -> str:
    for filename in ("ui-preferences.json", "prefs.json"):
        path = profile_dir / filename
        if not path.exists():
            continue
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            continue
        if not isinstance(data, dict):
            continue
        spaces = data.get("spaces")
        if isinstance(spaces, list) and spaces:
            idx = data.get("current_space", 0)
            if isinstance(idx, int) and 0 <= idx < len(spaces):
                entry = spaces[idx]
                if isinstance(entry, dict) and entry.get("id") is not None:
                    return str(entry["id"])
            first = spaces[0]
            if isinstance(first, dict) and first.get("id") is not None:
                return str(first["id"])
    return "1"


def _close_tab_quietly(mcp: McpClient, tab_id: str) -> None:
    try:
        mcp.call_tool("close_tab", {"tab": tab_id})
    except Exception:
        pass


def _bench_orbit(
    app: OrbitAppRunner,
    srv: FixtureServer,
    warmup: int,
    runs: int,
) -> tuple[dict[str, Any], dict[str, Any] | None]:
    metrics: dict[str, Any] = {}
    stealth_probe: dict[str, Any] | None = None
    with app.mcp_client() as mcp:
        mcp.initialize()
        # Prime the agent window with one initial tab
        first_open_res, first_open_ms, first_open_bytes = mcp.call_tool("open", {"url": srv.url("/basic")})
        base_tab = parse_tab_id(require_ok(first_open_res, "initial open"))
        metrics["mcp_first_open"] = summarize_samples([first_open_ms], [first_open_bytes])

        # 1. open_basic (open new tab + close it)
        samples: list[float] = []
        sizes: list[int] = []
        for i in range(warmup + runs):
            res, ms, raw = mcp.call_tool("open", {"url": srv.url("/basic")})
            txt = require_ok(res, "bench open_basic")
            tab_id = parse_tab_id(txt)
            try:
                if i >= warmup:
                    samples.append(ms)
                    sizes.append(raw)
            finally:
                require_ok(mcp.call_tool("close_tab", {"tab": tab_id})[0], "bench close_tab")
        metrics["open_basic"] = summarize_samples(samples, sizes)

        # 2. snapshot_basic
        require_ok(mcp.call_tool("navigate", {"url": srv.url("/basic")})[0], "nav /basic")
        samples, sizes = [], []
        for i in range(warmup + runs):
            res, ms, raw = mcp.call_tool("snapshot")
            require_ok(res, "bench snapshot_basic")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["snapshot_basic"] = summarize_samples(samples, sizes)

        # 3. snapshot_large (2,500 DOM nodes) + snapshot_cached + snapshot_large_uncached
        require_ok(mcp.call_tool("navigate", {"url": srv.url("/large")})[0], "nav /large")
        samples, sizes = [], []
        for i in range(warmup + runs):
            res, ms, raw = mcp.call_tool("snapshot")
            require_ok(res, "bench snapshot_large")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["snapshot_large"] = summarize_samples(samples, sizes)

        # 3a. snapshot_cached (unchanged repeat snapshot on /large -> dirty-epoch cache hit)
        require_ok(mcp.call_tool("snapshot")[0], "prime snapshot_cached")
        samples, sizes = [], []
        for i in range(warmup + runs):
            res, ms, raw = mcp.call_tool("snapshot")
            require_ok(res, "bench snapshot_cached")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["snapshot_cached"] = summarize_samples(samples, sizes)

        # 3b. snapshot_large_uncached (mutate benign attribute before each snapshot on /large)
        samples, sizes = [], []
        for i in range(warmup + runs):
            require_ok(
                mcp.call_tool("eval", {"expression": "document.body.dataset.tick = String(Date.now())"})[0],
                "bench mutate /large",
            )
            res, ms, raw = mcp.call_tool("snapshot")
            require_ok(res, "bench snapshot_large_uncached")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["snapshot_large_uncached"] = summarize_samples(samples, sizes)

        # 4. click_only & click_and_type on /basic
        require_ok(mcp.call_tool("navigate", {"url": srv.url("/basic")})[0], "nav /basic for click")
        snap = require_ok(mcp.call_tool("snapshot")[0], "snap /basic")
        ref_name = find_ref(snap, "Name")
        ref_submit = find_ref(snap, "Submit Form")

        click_samples, ct_samples = [], []
        for i in range(warmup + runs):
            res_t, ms_t, _ = mcp.call_tool("type", {"ref": ref_name, "text": f"User{i}", "clear": True})
            require_ok(res_t, "bench type")
            res_c, ms_c, _ = mcp.call_tool("click", {"ref": ref_submit})
            require_ok(res_c, "bench click")
            if i >= warmup:
                click_samples.append(ms_c)
                ct_samples.append(ms_t + ms_c)
        metrics["click_only"] = summarize_samples(click_samples)
        metrics["click_and_type"] = summarize_samples(ct_samples)

        # 5. screenshot_viewport
        samples, sizes = [], []
        for i in range(warmup + runs):
            res, ms, raw = mcp.call_tool("screenshot")
            if res.get("isError"):
                raise CheckFailed(f"bench screenshot error: {result_text(res)}")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["screenshot_viewport"] = summarize_samples(samples, sizes)

        # 6. e2e_form_flow: navigate -> snapshot -> type name -> type email -> select role -> click submit -> snapshot
        samples, sizes = [], []
        for i in range(warmup + runs):
            t0 = time.perf_counter()
            total_bytes = 0
            r, _, b = mcp.call_tool("navigate", {"url": srv.url("/basic")})
            require_ok(r, "flow nav")
            total_bytes += b
            r, _, b = mcp.call_tool("snapshot")
            s = require_ok(r, "flow snap1")
            total_bytes += b
            rn = find_ref(s, "Name")
            re_ = find_ref(s, "Email")
            rr = find_ref(s, "Role")
            rs = find_ref(s, "Submit Form")
            for tool_name, tool_args in (
                ("type", {"ref": rn, "text": "Grace", "clear": True}),
                ("type", {"ref": re_, "text": "grace@orbit.dev", "clear": True}),
                ("select", {"ref": rr, "values": ["editor"]}),
                ("click", {"ref": rs}),
            ):
                r, _, b = mcp.call_tool(tool_name, tool_args)
                require_ok(r, f"flow {tool_name}")
                total_bytes += b
            r, _, b = mcp.call_tool("snapshot")
            require_ok(r, "flow snap2")
            total_bytes += b
            elapsed = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                samples.append(elapsed)
                sizes.append(total_bytes)
        metrics["e2e_form_flow"] = summarize_samples(samples, sizes)

        # 7. e2e_form_flow_batch: navigate -> snapshot -> 1 batch call with then_snapshot
        samples, sizes = [], []
        for i in range(warmup + runs):
            t0 = time.perf_counter()
            total_bytes = 0
            r, _, b = mcp.call_tool("navigate", {"url": srv.url("/basic")})
            require_ok(r, "batch flow nav")
            total_bytes += b
            r, _, b = mcp.call_tool("snapshot")
            s = require_ok(r, "batch flow snap1")
            total_bytes += b
            rn = find_ref(s, "Name")
            re_ = find_ref(s, "Email")
            rr = find_ref(s, "Role")
            rs = find_ref(s, "Submit Form")
            r, _, b = mcp.call_tool(
                "batch",
                {
                    "steps": [
                        {"tool": "type", "args": {"ref": rn, "text": "Grace", "clear": True}},
                        {"tool": "type", "args": {"ref": re_, "text": "grace@orbit.dev", "clear": True}},
                        {"tool": "select", "args": {"ref": rr, "values": ["editor"]}},
                        {"tool": "click", "args": {"ref": rs}},
                    ],
                    "then_snapshot": True,
                },
            )
            require_ok(r, "batch flow batch")
            total_bytes += b
            elapsed = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                samples.append(elapsed)
                sizes.append(total_bytes)
        metrics["e2e_form_flow_batch"] = summarize_samples(samples, sizes)

        # 8. snapshot_diff: /spa full snapshot -> mutation -> diff snapshot
        samples, sizes = [], []
        for i in range(warmup + runs):
            require_ok(mcp.call_tool("navigate", {"url": srv.url("/spa")})[0], "bench diff nav /spa")
            snap = require_ok(mcp.call_tool("snapshot", {"scope": "full"})[0], "bench diff full /spa")
            load_ref = find_ref(snap, "Load Async")
            require_ok(mcp.call_tool("click", {"ref": load_ref})[0], "bench diff click")
            require_ok(
                mcp.call_tool("wait", {"for": "text", "value": "Ready Now", "timeout_ms": 5000})[0],
                "bench diff wait",
            )
            res, ms, raw = mcp.call_tool("snapshot", {"scope": "full", "diff": True})
            diff_txt = require_ok(res, "bench snapshot_diff")
            if "[diff:" not in diff_txt or "Ready Now" not in diff_txt:
                raise CheckFailed(f"bench snapshot_diff unexpected output: {diff_txt[:200]!r}")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["snapshot_diff"] = summarize_samples(samples, sizes)

        # 9. concurrent_4_tabs: wall-clock of 4 parallel snapshot calls across 4 open tabs
        bench_pages = ["/basic", "/page2", "/spa", "/long"]
        require_ok(mcp.call_tool("navigate", {"tab": base_tab, "url": srv.url(bench_pages[0])})[0], "bench nav /basic")
        extra_tabs: list[str] = []
        try:
            for path in bench_pages[1:]:
                open_txt = require_ok(mcp.call_tool("open", {"url": srv.url(path)})[0], f"bench open {path}")
                extra_tabs.append(parse_tab_id(open_txt))
            tab_ids = [base_tab, *extra_tabs]
            samples, sizes = [], []
            for i in range(warmup + runs):
                t0 = time.perf_counter()

                def _snap_tab(tid: str) -> int:
                    r, _, b = mcp.call_tool("snapshot", {"tab": tid})
                    require_ok(r, f"bench concurrent snapshot {tid}")
                    return b

                with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
                    futs = [pool.submit(_snap_tab, tid) for tid in tab_ids]
                    total_bytes = sum(f.result(timeout=30.0) for f in futs)
                elapsed = (time.perf_counter() - t0) * 1000.0
                if i >= warmup:
                    samples.append(elapsed)
                    sizes.append(total_bytes)
            metrics["concurrent_4_tabs"] = summarize_samples(samples, sizes)
        finally:
            for tid in extra_tabs:
                _close_tab_quietly(mcp, tid)

        # 10. e2e_form_flow_script: single MCP script doing navigate -> snapshot -> findRef -> fill/select/click -> snapshot
        form_script = f"""
const tabs = await orbit.tabs();
const page = tabs[0];
await page.goto({json.dumps(srv.url('/basic'))});
const s1 = await page.snapshot();
const rn = findRef(s1, "Name");
const re = findRef(s1, "Email");
const rr = findRef(s1, "Role");
const rs = findRef(s1, "Submit Form");
await page.fill(rn, "Grace");
await page.fill(re, "grace@orbit.dev");
await page.select(rr, ["editor"]);
await page.click(rs);
await page.snapshot();
"""
        samples, sizes = [], []
        for i in range(warmup + runs):
            r, ms, raw = mcp.call_tool("script", {"code": form_script})
            require_ok(r, "bench e2e_form_flow_script")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["e2e_form_flow_script"] = summarize_samples(samples, sizes)

        # 11. script_parallel_4_tabs: single MCP script running Promise.all snapshots across 4 open tabs
        require_ok(mcp.call_tool("navigate", {"tab": base_tab, "url": srv.url(bench_pages[0])})[0], "bench script nav /basic")
        script_extra_tabs: list[str] = []
        try:
            for path in bench_pages[1:]:
                open_txt = require_ok(mcp.call_tool("open", {"url": srv.url(path)})[0], f"bench script open {path}")
                script_extra_tabs.append(parse_tab_id(open_txt))
            script_tab_ids = [base_tab, *script_extra_tabs]
            parallel_script = f"""
const ids = {json.dumps(script_tab_ids)};
const snaps = await Promise.all(ids.map((id) => orbit.page(id).snapshot()));
({{ count: snaps.length, totalChars: snaps.reduce((acc, s) => acc + s.length, 0) }})
"""
            samples, sizes = [], []
            for i in range(warmup + runs):
                r, ms, raw = mcp.call_tool("script", {"code": parallel_script})
                require_ok(r, "bench script_parallel_4_tabs")
                if i >= warmup:
                    samples.append(ms)
                    sizes.append(raw)
            metrics["script_parallel_4_tabs"] = summarize_samples(samples, sizes)
        finally:
            for tid in script_extra_tabs:
                _close_tab_quietly(mcp, tid)

        # 12. spa_async_flow_script: single MCP script doing goto(/spa) -> snapshot -> click Load Async -> waitForText -> snapshot
        spa_script = f"""
const page = orbit.page({json.dumps(base_tab)});
await page.goto({json.dumps(srv.url('/spa'))});
const s1 = await page.snapshot();
const btn = findRef(s1, "Load Async");
await page.click(btn);
await page.waitForText("Ready Now", 5000);
await page.snapshot();
"""
        samples, sizes = [], []
        for i in range(warmup + runs):
            r, ms, raw = mcp.call_tool("script", {"code": spa_script})
            txt = require_ok(r, "bench spa_async_flow_script")
            if "Ready Now" not in txt:
                raise CheckFailed(f"bench spa_async_flow_script missing Ready Now: {txt[:200]!r}")
            if i >= warmup:
                samples.append(ms)
                sizes.append(raw)
        metrics["spa_async_flow_script"] = summarize_samples(samples, sizes)

        # 13. Stealth fingerprint probe on /stealth (Phase 5)
        require_ok(
            mcp.call_tool("navigate", {"tab": base_tab, "url": srv.url("/stealth")})[0],
            "bench nav /stealth",
        )
        stealth_raw = require_ok(
            mcp.call_tool(
                "eval",
                {"tab": base_tab, "expression": "JSON.stringify(window.runStealthAudit())"},
            )[0],
            "bench eval /stealth",
        )
        try:
            stealth_probe = json.loads(stealth_raw)
        except Exception:
            stealth_probe = {"raw": stealth_raw}

        # 14. cli_script_cold_start: wall-clock P50 of spawning `orbit run -e "1 + 1"`
        cli_env = app.cli_env()
        samples = []
        for i in range(warmup + runs):
            t0 = time.perf_counter()
            done = subprocess.run(
                [str(app.cli), "run", "-e", "1 + 1"],
                env=cli_env,
                capture_output=True,
                text=True,
                timeout=15,
            )
            elapsed = (time.perf_counter() - t0) * 1000.0
            if done.returncode != 0 or "2" not in done.stdout:
                raise CheckFailed(
                    f"bench cli_script_cold_start failed (rc={done.returncode}): {done.stderr!r}"
                )
            if i >= warmup:
                samples.append(elapsed)
        metrics["cli_script_cold_start"] = summarize_samples(samples)

    # 15. take_over_human_flow (Phase 6): attach human native NSView window -> open -> snapshot -> type -> click -> screenshot -> close_tab -> release
    profile_dir = app.home / "Library/Application Support/Orbit Browser"
    space_id = _default_space_id(profile_dir)
    access_path = profile_dir / "agent-access.json"
    had_access = access_path.exists()
    prev_access = access_path.read_bytes() if had_access else None
    try:
        access_path.write_text(
            json.dumps({"version": 1, "spaces": {space_id: "allowed"}}, indent=2),
            encoding="utf-8",
        )
        bump = time.time() + 2.0
        os.utime(access_path, (bump, bump))

        samples, sizes = [], []
        for i in range(warmup + runs):
            with app.mcp_client() as mcp_take:
                mcp_take.initialize(client_name=f"orbit-bench-takeover-{i}")
                t0 = time.perf_counter()
                total_bytes = 0
                r, _, b = mcp_take.call_tool("take_over", {"reason": "Benchmark native NSView takeover"})
                require_ok(r, "bench take_over")
                total_bytes += b
                r, _, b = mcp_take.call_tool("open", {"url": srv.url("/basic"), "new_tab": True})
                agent_tab = parse_tab_id(require_ok(r, "bench take_over open"))
                total_bytes += b
                try:
                    r, _, b = mcp_take.call_tool("snapshot", {"tab": agent_tab})
                    snap = require_ok(r, "bench take_over snapshot")
                    total_bytes += b
                    rn = find_ref(snap, "Name")
                    rs = find_ref(snap, "Submit Form")
                    r, _, b = mcp_take.call_tool("type", {"ref": rn, "text": f"Human{i}", "clear": True})
                    require_ok(r, "bench take_over type")
                    total_bytes += b
                    r, _, b = mcp_take.call_tool("click", {"ref": rs})
                    require_ok(r, "bench take_over click")
                    total_bytes += b
                    r, _, b = mcp_take.call_tool("screenshot", {"tab": agent_tab})
                    require_ok(r, "bench take_over screenshot")
                    total_bytes += b
                finally:
                    _close_tab_quietly(mcp_take, agent_tab)
                r, _, b = mcp_take.call_tool("release", {"summary": "bench done"})
                require_ok(r, "bench take_over release")
                total_bytes += b
                elapsed = (time.perf_counter() - t0) * 1000.0
                if i >= warmup:
                    samples.append(elapsed)
                    sizes.append(total_bytes)
        metrics["take_over_human_flow"] = summarize_samples(samples, sizes)
    finally:
        if had_access and prev_access is not None:
            access_path.write_bytes(prev_access)
        elif access_path.exists():
            access_path.unlink()

    return metrics, stealth_probe


def _bench_egolite(
    srv: FixtureServer,
    warmup: int,
    runs: int,
) -> tuple[dict[str, Any], dict[str, Any] | None, str | None]:
    """Optional side-by-side local-only benchmark using `ego-browser --session`."""
    ego_bin = shutil.which("ego-browser")
    if not ego_bin:
        return {"error": "ego-browser not found in PATH"}, None, None
    ego_ver = _egolite_version(ego_bin)

    session_id = f"orbit-bench-{os.getpid()}"
    fd, out_json_path = tempfile.mkstemp(prefix="ego-bench-", suffix=".json")
    os.close(fd)
    os.unlink(out_json_path)

    script = f"""
const nodeFs = await import("node:fs");
const basicUrl = {json.dumps(srv.url('/basic'))};
const page2Url = {json.dumps(srv.url('/page2'))};
const spaUrl = {json.dumps(srv.url('/spa'))};
const longUrl = {json.dumps(srv.url('/long'))};
const largeUrl = {json.dumps(srv.url('/large'))};
const stealthUrl = {json.dumps(srv.url('/stealth'))};
const outPath = {json.dumps(out_json_path)};
const warmup = {warmup};
const runs = {runs};
const task = await taskSpace("orbit-bench-tmp");
const out = {{}};
try {{
  const page = await task.newPage();
  await page.goto(basicUrl);
  const measure = async (name, fn, {{ before, after }} = {{}}) => {{
    const times = [];
    const bytes = [];
    for (let i = 0; i < warmup + runs; i++) {{
      const ctx = before ? await before(i) : undefined;
      let result;
      let dt = 0;
      try {{
        const t0 = performance.now();
        result = await fn(i, ctx);
        dt = performance.now() - t0;
      }} finally {{
        if (after) await after(i, ctx, result);
      }}
      if (i >= warmup) {{
        times.push(dt);
        const b = typeof result === "number"
          ? result
          : (result && typeof result.bytes === "number" ? result.bytes : undefined);
        if (typeof b === "number") bytes.push(b);
      }}
    }}
    out[name] = {{ times, bytes }};
  }};
  await measure(
    "open_basic",
    async () => {{
      const p = await task.newPage();
      await p.goto(basicUrl);
      return {{ page: p, bytes: 0 }};
    }},
    {{
      after: async (_i, _ctx, res) => {{
        if (res && res.page) await res.page.close();
      }},
    }}
  );
  await page.goto(basicUrl);
  await measure("snapshot_basic", async () => {{
    const s = await page.snapshot();
    return Buffer.byteLength(String(s));
  }});
  await page.goto(largeUrl);
  await measure("snapshot_large", async () => {{
    const s = await page.snapshot();
    return Buffer.byteLength(String(s));
  }});
  await measure(
    "snapshot_large_uncached",
    async () => {{
      const s = await page.snapshot();
      return Buffer.byteLength(String(s));
    }},
    {{
      before: async (i) => {{
        await page.evaluate((idx) => {{
          document.body.dataset.tick = String(idx);
        }}, i);
      }},
    }}
  );
  await page.goto(basicUrl);
  await measure("click_only", async () => {{
    await page.click("#submit-btn");
  }});
  await page.goto(basicUrl);
  await measure("click_and_type", async (i) => {{
    await page.fill("#name", "User" + i);
    await page.click("#submit-btn");
  }});
  await measure("screenshot_viewport", async () => {{
    const r = await page.screenshot();
    if (Buffer.isBuffer(r)) return r.length;
    if (typeof r === "string") {{
      try {{ return nodeFs.statSync(r).size; }} catch {{ return Buffer.byteLength(r); }}
    }}
    if (r && typeof r === "object") {{
      if (Buffer.isBuffer(r.buffer)) return r.buffer.length;
      if (typeof r.data === "string") return Buffer.byteLength(r.data, "base64");
      if (typeof r.path === "string") {{
        try {{ return nodeFs.statSync(r.path).size; }} catch {{}}
      }}
    }}
    return 0;
  }});
  await measure("e2e_form_flow", async () => {{
    await page.goto(basicUrl);
    const s1 = await page.snapshot();
    await page.fill("#name", "Grace");
    await page.fill("#email", "grace@orbit.dev");
    await page.selectOption("#role", "editor");
    await page.click("#submit-btn");
    const s2 = await page.snapshot();
    return Buffer.byteLength(String(s1)) + Buffer.byteLength(String(s2));
  }});
  await measure("e2e_form_flow_script", async () => {{
    await page.goto(basicUrl);
    const s1 = await page.snapshot();
    await page.fill("#name", "Grace");
    await page.fill("#email", "grace@orbit.dev");
    await page.selectOption("#role", "editor");
    await page.click("#submit-btn");
    const s2 = await page.snapshot();
    return Buffer.byteLength(String(s2));
  }});
  await measure("spa_async_flow_script", async () => {{
    await page.goto(spaUrl);
    await page.snapshot();
    await page.click("#load-async");
    if (typeof page.waitForSelector === "function") {{
      await page.waitForSelector("#delayed-btn", {{ timeout: 5000 }});
    }} else {{
      await page.locator("#delayed-btn").waitFor({{ timeout: 5000 }});
    }}
    const s2 = await page.snapshot();
    return Buffer.byteLength(String(s2));
  }});

  const p2 = await task.newPage();
  const p3 = await task.newPage();
  const p4 = await task.newPage();
  try {{
    await Promise.all([
      page.goto(basicUrl),
      p2.goto(page2Url),
      p3.goto(spaUrl),
      p4.goto(longUrl),
    ]);
    const pages = [page, p2, p3, p4];
    await measure("script_parallel_4_tabs", async () => {{
      const snaps = await Promise.all(pages.map((p) => p.snapshot()));
      const summary = {{
        count: snaps.length,
        totalChars: snaps.reduce((acc, s) => acc + String(s).length, 0),
      }};
      return Buffer.byteLength(JSON.stringify(summary));
    }});
  }} finally {{
    await p2.close().catch(() => {{}});
    await p3.close().catch(() => {{}});
    await p4.close().catch(() => {{}});
  }}
  await page.goto(stealthUrl);
  out.__stealth = await page.evaluate(() => window.runStealthAudit());
  nodeFs.writeFileSync(outPath, JSON.stringify(out), "utf8");
}} finally {{
  await task.finish({{ keep: [] }});
}}
"EGO_BENCH_DONE"
"""
    try:
        done = subprocess.run(
            [ego_bin, "nodejs", "--session", session_id, "--timeout-ms", "180000"],
            input=script,
            capture_output=True,
            text=True,
            timeout=200,
        )
        if done.returncode != 0:
            err = (done.stderr or done.stdout).strip()[:400]
            return {"error": f"ego-browser exited {done.returncode}: {err}"}, None, ego_ver
        if not os.path.exists(out_json_path):
            return (
                {"error": f"ego-browser did not write {out_json_path} (stdout={done.stdout.strip()[:200]!r})"},
                None,
                ego_ver,
            )
        raw = json.loads(pathlib.Path(out_json_path).read_text(encoding="utf-8"))
        ego_stealth = raw.pop("__stealth", None)
        metrics: dict[str, Any] = {
            k: summarize_samples(v["times"], v["bytes"] or None)
            for k, v in raw.items()
        }

        # Measure cold CLI+Node startup: `ego-browser nodejs -e "1 + 1"`
        cold_samples: list[float] = []
        for i in range(warmup + runs):
            t0 = time.perf_counter()
            c = subprocess.run(
                [ego_bin, "nodejs", "-e", "1 + 1"],
                capture_output=True,
                text=True,
                timeout=30,
            )
            dt = (time.perf_counter() - t0) * 1000.0
            if c.returncode != 0:
                break
            if i >= warmup:
                cold_samples.append(dt)
        if cold_samples:
            metrics["cli_script_cold_start"] = summarize_samples(cold_samples)
        return metrics, ego_stealth, ego_ver
    finally:
        try:
            subprocess.run(
                [ego_bin, "nodejs", "--session", session_id, "-e", "process.exit(0)"],
                capture_output=True,
                text=True,
                timeout=10,
            )
        except Exception:
            pass
        try:
            if os.path.exists(out_json_path):
                os.unlink(out_json_path)
        except OSError:
            pass


def _format_stealth_comparison(
    orbit_stealth: dict[str, Any] | None,
    ego_stealth: dict[str, Any] | None,
) -> str:
    def _val(d: dict[str, Any] | None, key: str) -> str:
        if not isinstance(d, dict):
            return "-"
        if key == "screen":
            s = d.get("screen") or {}
            return f"{s.get('w')}x{s.get('h')} (availH={s.get('availH')}, d={s.get('colorDepth')})"
        if key == "win":
            w = d.get("win") or {}
            return f"outerH={w.get('outerH')} innerH={w.get('innerH')} dpr={w.get('dpr')}"
        return str(d.get(key))

    rows = [
        ("navigator.webdriver", "webdriver"),
        ("CDP prepareStackTrace", "leakPrepare"),
        ("CDP error.stack getter", "leakErrorStack"),
        ("suspectGlobals", "suspectGlobals"),
        ("screen geometry", "screen"),
        ("window outer/inner", "win"),
        ("hasChrome", "hasChrome"),
        ("pluginsLen", "pluginsLen"),
        ("languagesLen", "languagesLen"),
    ]
    lines = [
        "\nStealth Fingerprint Probe (/stealth):",
        f"{'Check':<25} {'Orbit (Phase 5)':<36} {'ego lite':<36}",
        "-" * 99,
    ]
    for label, key in rows:
        lines.append(f"{label:<25} {_val(orbit_stealth, key):<36} {_val(ego_stealth, key):<36}")
    return "\n".join(lines)


def run_bench(args: argparse.Namespace) -> int:
    out_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-agent-bench-"))
    try:
        with FixtureServer() as srv, OrbitAppRunner(args.bundle, out_dir, keep_scratch=args.keep_scratch) as app:
            orbit_metrics, orbit_stealth = _bench_orbit(app, srv, args.warmup, args.runs)
            cli_ver = _cli_version(app.cli)
            egolite_metrics = None
            egolite_stealth = None
            egolite_ver = None
            if args.compare_egolite:
                egolite_metrics, egolite_stealth, egolite_ver = _bench_egolite(srv, args.warmup, args.runs)
    except (HarnessError, CheckFailed, TimeoutError) as exc:
        print(f"BENCH ERROR: {exc}", file=sys.stderr)
        return 2
    finally:
        if not args.keep_scratch:
            shutil.rmtree(out_dir, ignore_errors=True)

    meta: dict[str, Any] = {
        "git_sha": _git_sha(),
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "macos_version": platform.mac_ver()[0],
        "arch": platform.machine(),
        "bundle": str(args.bundle),
        "orbit_cli_version": cli_ver,
        "warmup": args.warmup,
        "runs": args.runs,
    }
    if egolite_ver:
        meta["egolite_version"] = egolite_ver

    report: dict[str, Any] = {
        "meta": meta,
        "metrics": orbit_metrics,
    }
    if egolite_metrics is not None:
        report["egolite_metrics"] = egolite_metrics
    if orbit_stealth is not None or egolite_stealth is not None:
        stealth_comp: dict[str, Any] = {}
        if orbit_stealth is not None:
            stealth_comp["orbit"] = orbit_stealth
        if egolite_stealth is not None:
            stealth_comp["egolite"] = egolite_stealth
        report["stealth_comparison"] = stealth_comp

    print(f"\nOrbit Agent Benchmark (sha={report['meta']['git_sha']}, warmup={args.warmup}, runs={args.runs}):")
    print(f"{'Metric':<24} {'P50':>10} {'P95':>10} {'Min':>10} {'Bytes(P50)':>12} {'~Tokens':>9}")
    print("-" * 80)
    for name, m in orbit_metrics.items():
        b = str(m["payload_bytes_p50"]) if "payload_bytes_p50" in m else "-"
        tok = str(m["est_tokens_p50"]) if "est_tokens_p50" in m else "-"
        print(f"{name:<24} {m['p50_ms']:>8.1f}ms {m['p95_ms']:>8.1f}ms {m['min_ms']:>8.1f}ms {b:>12} {tok:>9}")

    if egolite_metrics is not None:
        if "error" in egolite_metrics:
            print(f"\nego-browser comparison skipped/failed: {egolite_metrics['error']}", file=sys.stderr)
        else:
            print("\nSide-by-side vs ego lite (Base = ego-browser --session, Curr = Orbit; Speedup > 1x = Orbit faster):")
            _, rows = compare_benchmarks({"metrics": egolite_metrics}, report, regression_pct=9999.0)
            print(format_compare_table(rows, regression_pct=9999.0))

    if orbit_stealth is not None or egolite_stealth is not None:
        print(_format_stealth_comparison(orbit_stealth, egolite_stealth))

    if args.out:
        out_path = pathlib.Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"\nSaved benchmark JSON to {out_path}")

    if args.compare:
        baseline = json.loads(pathlib.Path(args.compare).read_text(encoding="utf-8"))
        passed, rows = compare_benchmarks(baseline, report, regression_pct=args.regression_pct)
        print(f"\nComparison against {args.compare} (regression threshold: +{args.regression_pct:.1f}%):")
        print(format_compare_table(rows, args.regression_pct))
        if not passed:
            return 1

    return 0
