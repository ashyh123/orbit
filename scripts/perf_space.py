#!/usr/bin/env python3
"""Real-window Space-switching performance harness for Orbit Browser.

Launches Orbit visibly in the foreground with an isolated temporary HOME,
opens heavy fixture tabs across multiple Spaces, drives real human Space
switches via `dev/command` ("Next Space" / "Previous Space"), and aggregates
`ORBIT_DEV_PERF_LOG` JSONL telemetry (`space_switch`, `pump_stall`,
`native_apply`).

Standard library only.
"""

from __future__ import annotations

import argparse
import json
import math
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from _harness_common import (  # noqa: E402
    clean_proxy_env,
    end_process_group,
    poll_until,
    screen_is_locked,
)
from agent_fixtures import FixtureServer  # noqa: E402
from agent_harness_pkg.stats import (  # noqa: E402
    compare_benchmarks,
    format_compare_table,
    percentile,
    summarize_samples,
)
import smoke_test as smoke  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parent.parent

HEAVY_ROUTES: tuple[str, ...] = ("/heavy-dom", "/heavy-canvas", "/heavy-media-sim")

EVENT_TYPES: tuple[str, ...] = ("space_switch", "pump_stall", "native_apply")

SPACE_SWITCH_FIELDS: tuple[str, ...] = (
    "duration_ms",
    "sync_ms",
    "preview_ms",
    "activate_ms",
    "max_frame_gap_ms",
    "total_hitch_16ms",
)
PUMP_STALL_FIELDS: tuple[str, ...] = (
    "total_ms",
    "cef_work_ms",
    "disposals_ms",
    "runtime_events_ms",
    "views_ms",
)
NATIVE_APPLY_FIELDS: tuple[str, ...] = (
    "queue_wait_ms",
    "exec_ms",
)


def split_setup_and_bench_lines(text: str, setup_line_count: int) -> tuple[str, str]:
    """Split JSONL text into setup and benchmark segments at `setup_line_count`."""
    lines = text.splitlines()
    split_at = max(0, setup_line_count)
    return "\n".join(lines[:split_at]), "\n".join(lines[split_at:])


def parse_perf_jsonl(text: str) -> dict[str, list[dict[str, Any]]]:
    """Parse `ORBIT_DEV_PERF_LOG` JSONL text into grouped event lists.

    Blank lines and malformed or non-object JSON lines are ignored.
    """
    grouped: dict[str, list[dict[str, Any]]] = {kind: [] for kind in EVENT_TYPES}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if not isinstance(obj, dict):
            continue
        kind = obj.get("event") or obj.get("type") or obj.get("kind")
        if not isinstance(kind, str) or not kind:
            continue
        grouped.setdefault(kind, []).append(obj)
    return grouped


def _summarize_with_p99(samples_ms: list[float]) -> dict[str, Any]:
    summary = summarize_samples(samples_ms)
    summary["p99_ms"] = round(percentile(samples_ms, 99), 2)
    return summary


def _extract_floats(records: list[dict[str, Any]], key: str) -> list[float]:
    values: list[float] = []
    for rec in records:
        val = rec.get(key)
        if type(val) in (int, float) and math.isfinite(val) and val >= 0:
            values.append(float(val))
    return values


def aggregate_perf_report(
    events: dict[str, list[dict[str, Any]]],
    config: dict[str, Any] | None = None,
    setup_counts: dict[str, int] | None = None,
) -> dict[str, Any]:
    """Aggregate parsed perf JSONL events into p50/p95/p99/max metrics and counts."""
    space_switches = events.get("space_switch", [])
    pump_stalls = events.get("pump_stall", [])
    native_applies = events.get("native_apply", [])

    # An interrupted wake belongs to the interrupted group only.
    interrupted, wakes, hot = [], [], []
    zero_frames = invalid = 0
    for switch in space_switches:
        frames = switch.get("frame_count")
        gap = switch.get("max_frame_gap_ms")
        if switch.get("interrupted") is True:
            interrupted.append(switch)
        elif frames == 0:
            zero_frames += 1
        elif (
            switch.get("interrupted") is not False
            or type(switch.get("target_asleep")) is not bool
            or type(frames) is not int or frames < 0
            or type(gap) not in (float, int) or not math.isfinite(gap) or gap < 0
        ):
            invalid += 1
        elif switch["target_asleep"]:
            wakes.append(switch)
        else:
            hot.append(switch)

    metrics: dict[str, dict[str, Any]] = {}
    for group, records in (("space_switch", hot), ("space_wake", wakes), ("space_interrupted", interrupted)):
        for field in SPACE_SWITCH_FIELDS:
            metrics[f"{group}.{field}"] = _summarize_with_p99(_extract_floats(records, field))
    for field in PUMP_STALL_FIELDS:
        metrics[f"pump_stall.{field}"] = _summarize_with_p99(
            _extract_floats(pump_stalls, field)
        )
    for field in NATIVE_APPLY_FIELDS:
        metrics[f"native_apply.{field}"] = _summarize_with_p99(
            _extract_floats(native_applies, field)
        )

    counts = {
        "space_switch": len(space_switches),
        "space_switch_hot": len(hot),
        "space_switch_wake": len(wakes),
        "space_switch_zero_frames": zero_frames,
        "space_switch_invalid": invalid,
        "space_switch_interrupted": len(interrupted),
        "space_switch_target_asleep": sum(
            1 for r in space_switches if r.get("target_asleep") is True
        ),
        "space_switch_total_frames": sum(
            int(r.get("frame_count", 0))
            for r in space_switches
            if type(r.get("frame_count")) is int and r["frame_count"] > 0
        ),
        "space_switch_hitch_16ms": sum(
            int(r.get("hitch_16ms", 0))
            for r in space_switches
            if isinstance(r.get("hitch_16ms"), (int, float))
        ),
        "space_switch_hitch_8ms": sum(
            int(r.get("hitch_8ms", 0))
            for r in space_switches
            if isinstance(r.get("hitch_8ms"), (int, float))
        ),
        "pump_stall": len(pump_stalls),
        "native_apply": len(native_applies),
        "native_apply_hidden_changed": sum(
            1 for r in native_applies if r.get("hidden_changed") is True
        ),
        "native_apply_keyboard_changed": sum(
            1 for r in native_applies if r.get("keyboard_changed") is True
        ),
    }

    report: dict[str, Any] = {
        "metrics": metrics,
        "counts": counts,
    }
    if config is not None:
        report["config"] = config
    if setup_counts is not None:
        report["setup_counts"] = setup_counts
    return report


def check_thresholds(
    report: dict[str, Any],
    max_p95_frame_gap_ms: float | None = None,
    baseline: dict[str, Any] | None = None,
    regression_pct: float = 20.0,
) -> tuple[bool, list[str], list[dict[str, Any]]]:
    """Evaluate absolute frame-gap thresholds and optional baseline regressions."""
    failures: list[str] = []
    compare_rows: list[dict[str, Any]] = []

    counts = report.get("counts", {})
    expected = report.get("config", {}).get("switches")
    if expected is not None and counts.get("space_switch") != expected:
        failures.append(f"Recorded {counts.get('space_switch', 0)} space switches, expected {expected}")
    zero_frames = counts.get("space_switch_zero_frames", 0)
    if zero_frames:
        failures.append(f"{zero_frames} completed space switches had zero frames")
    invalid = counts.get("space_switch_invalid", 0)
    if invalid:
        failures.append(f"{invalid} space switches had invalid telemetry")

    gap_metric = report.get("metrics", {}).get("space_switch.max_frame_gap_ms", {})
    if not gap_metric.get("runs"):
        failures.append("space_switch.max_frame_gap_ms has 0 samples from completed hot switches")
    elif max_p95_frame_gap_ms is not None and gap_metric["p95_ms"] > max_p95_frame_gap_ms:
        failures.append(
            f"space_switch.max_frame_gap_ms p95 {gap_metric['p95_ms']:.2f}ms > "
            f"threshold {max_p95_frame_gap_ms:.2f}ms"
        )

    if baseline is not None:
        old_counts = baseline.get("counts", {})
        if "space_switch_hot" not in old_counts and (
            old_counts.get("space_switch_interrupted") or old_counts.get("space_switch_target_asleep")
        ):
            failures.append("Baseline mixes hot switches with wakes or interruptions. Record a new baseline.")
            return False, failures, []
        # Wake and interrupted samples are diagnostic only.
        measured = {
            k: v for k, v in report.get("metrics", {}).items()
            if not k.startswith(("space_wake.", "space_interrupted."))
        }
        cmp_passed, compare_rows = compare_benchmarks(baseline, {"metrics": measured}, regression_pct)
        if not any(r["metric"] == "space_switch.max_frame_gap_ms" for r in compare_rows):
            failures.append("No comparable hot space_switch.max_frame_gap_ms in both reports")
        elif not cmp_passed:
            regressed_names = [r["metric"] for r in compare_rows if r.get("regressed")]
            failures.append(
                f"regression > {regression_pct:.1f}% on: {', '.join(regressed_names)}"
            )

    return not failures, failures, compare_rows


def format_summary_table(report: dict[str, Any]) -> str:
    """Render a human-readable summary table of aggregated perf metrics."""
    lines = [
        f"{'Metric':<32} {'Runs':>5} {'P50':>9} {'P95':>9} {'P99':>9} {'Max':>9}",
        "-" * 78,
    ]
    for name, stats in report.get("metrics", {}).items():
        runs = int(stats.get("runs", 0))
        if runs == 0:
            continue
        lines.append(
            f"{name:<32} {runs:>5} "
            f"{float(stats.get('p50_ms', 0.0)):>7.2f}ms "
            f"{float(stats.get('p95_ms', 0.0)):>7.2f}ms "
            f"{float(stats.get('p99_ms', 0.0)):>7.2f}ms "
            f"{float(stats.get('max_ms', 0.0)):>7.2f}ms"
        )
    counts = report.get("counts", {})
    lines.append("-" * 78)
    lines.append(
        "Events: "
        f"space_switch={counts.get('space_switch', 0)} "
        f"(hot={counts.get('space_switch_hot', 0)}, "
        f"wake={counts.get('space_switch_wake', 0)}, "
        f"interrupted={counts.get('space_switch_interrupted', 0)}, "
        f"zero_frames={counts.get('space_switch_zero_frames', 0)}, "
        f"invalid={counts.get('space_switch_invalid', 0)}, "
        f"hitch_16ms={counts.get('space_switch_hitch_16ms', 0)}, "
        f"hitch_8ms={counts.get('space_switch_hitch_8ms', 0)}), "
        f"pump_stall={counts.get('pump_stall', 0)}, "
        f"native_apply={counts.get('native_apply', 0)}"
    )
    return "\n".join(lines)


def _send_orbit_page_message(core: smoke.Page, payload: dict[str, Any]) -> None:
    core.eval(
        "(window.perfChannel ||= new BroadcastChannel('orbit-pages'))"
        f".postMessage({json.dumps(payload)}); 1"
    )


def _find_core_page(port: int, timeout: float = 20.0) -> smoke.Page:
    def _probe() -> smoke.Page | None:
        try:
            targets = smoke.http_json(port, "/json/list", timeout=2)
        except (OSError, ValueError):
            return None
        for target in targets:
            url = target.get("url", "")
            if not url.startswith("chrome-extension://") or not url.endswith(smoke.CORE_HOST):
                continue
            try:
                page = smoke.Page(target, port)
                if page.eval("typeof window.__orbitPage === 'function'", timeout=3):
                    return page
                page.close()
            except (smoke.Failed, OSError):
                pass
        return None

    page = poll_until(
        _probe,
        lambda v: v is not None,
        timeout=timeout,
        interval=0.2,
        label="Orbit core extension page",
    )
    assert page is not None
    return page


def _open_tab_and_wait_complete(
    core: smoke.Page,
    port: int,
    url: str,
    timeout: float = 20.0,
) -> None:
    _send_orbit_page_message(core, {"page": "dev", "action": "open", "url": url})

    def _find_target() -> dict[str, Any] | None:
        try:
            targets = smoke.http_json(port, "/json/list", timeout=2)
        except (OSError, ValueError):
            return None
        for target in targets:
            if smoke.is_page(target) and url in target.get("url", ""):
                return target
        return None

    target = poll_until(
        _find_target,
        lambda t: t is not None,
        timeout=timeout,
        interval=0.1,
        label=f"target for {url}",
    )
    assert target is not None
    page = smoke.Page(target, port)
    try:
        poll_until(
            lambda: _safe_ready_state(page),
            lambda state: state == "complete",
            timeout=timeout,
            interval=0.1,
            label=f"document.readyState === 'complete' for {url}",
        )
    finally:
        page.close()


def _safe_ready_state(page: smoke.Page) -> str | None:
    try:
        val = page.eval("document.readyState", timeout=3)
        return val if isinstance(val, str) else None
    except (smoke.Failed, OSError):
        return None


def _perf_log_line_count(perf_log_path: pathlib.Path) -> int:
    if not perf_log_path.exists():
        return 0
    try:
        return len(perf_log_path.read_text(encoding="utf-8", errors="replace").splitlines())
    except OSError:
        return 0


def _wait_for_perf_log_settle(
    perf_log_path: pathlib.Path,
    settle_s: float = 0.35,
    timeout: float = 2.5,
) -> int:
    """Poll `perf.jsonl` line count until it stops growing for `settle_s` (bounded by `timeout`)."""
    state: dict[str, Any] = {
        "count": _perf_log_line_count(perf_log_path),
        "changed_at": time.monotonic(),
    }

    def _is_settled() -> bool:
        now = time.monotonic()
        count = _perf_log_line_count(perf_log_path)
        if count != state["count"]:
            state["count"] = count
            state["changed_at"] = now
            return False
        return (now - state["changed_at"]) >= settle_s

    try:
        poll_until(
            _is_settled,
            lambda ok: ok,
            timeout=timeout,
            interval=0.05,
            label="perf.jsonl setup settle",
        )
    except TimeoutError:
        pass
    return (
        len(perf_log_path.read_text(encoding="utf-8", errors="replace").splitlines())
        if perf_log_path.exists()
        else 0
    )


def _read_perf_events(perf_log_path: pathlib.Path) -> dict[str, list[dict[str, Any]]]:
    try:
        text = perf_log_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return {kind: [] for kind in EVENT_TYPES}
    return parse_perf_jsonl(text)


def _find_xctrace() -> str | None:
    if shutil.which("xcrun") is None:
        return None
    try:
        res = subprocess.run(
            ["xcrun", "-f", "xctrace"],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if res.returncode == 0 and res.stdout.strip():
        return res.stdout.strip()
    return None


def _run_harness(args: argparse.Namespace) -> int:
    if screen_is_locked():
        print(
            "ERROR: macOS screen is locked; GPUI/CEF will not render frames. "
            "Unlock the display session before running perf_space.py.",
            file=sys.stderr,
        )
        return 2

    bundle = args.bundle.resolve()
    executable = smoke.bundle_executable(bundle)
    if not executable.exists():
        print(f"ERROR: Orbit bundle executable not found at {executable}", file=sys.stderr)
        return 2

    xctrace_bin: str | None = None
    if args.xctrace:
        xctrace_bin = _find_xctrace()
        if xctrace_bin is None:
            print(
                "WARNING: --xctrace requested but `xcrun -f xctrace` is unavailable; "
                "continuing with JSONL perf log only.",
                file=sys.stderr,
            )

    scratch = pathlib.Path(tempfile.mkdtemp(prefix="orbit-perf-space-"))
    proc: subprocess.Popen[bytes] | None = None
    xctrace_proc: subprocess.Popen[bytes] | None = None
    core: smoke.Page | None = None
    log_handle = None

    try:
        home = scratch / "home"
        downloads = scratch / "Downloads"
        home.mkdir(parents=True)
        downloads.mkdir(parents=True)
        profile = home / smoke.support_dir_for(executable, smoke.SUPPORT_DIR)
        smoke.write_test_extension(profile)
        profile.mkdir(parents=True, exist_ok=True)
        (profile / smoke.SETTINGS_FILE).write_text('{"onboarded": true}', encoding="utf-8")
        prefs_path = profile / smoke.PREFS_FILE

        perf_log_path = scratch / "perf.jsonl"
        app_log_path = scratch / "app.log"
        cef_log_path = scratch / "cef.log"

        debug_port = smoke.free_port()
        env = clean_proxy_env()
        env.update(
            HOME=str(home),
            ORBIT_DEV_COMMANDS="1",
            ORBIT_DEV_HOME="about:blank",
            ORBIT_DOWNLOAD_DIR=str(downloads),
            ORBIT_DEV_PERF_LOG=str(perf_log_path),
            ORBIT_DEBUG_PORT=str(debug_port),
            GPUI_CEF_LOG=str(cef_log_path),
            RUST_LOG="perf=debug,warn",
            RUST_BACKTRACE="1",
        )
        # Ensure foreground launch: never inherit background flags.
        env.pop("ORBIT_DEV_BACKGROUND", None)

        with FixtureServer() as site:
            log_handle = open(app_log_path, "wb")
            proc = subprocess.Popen(
                [str(executable), "--no-proxy-server"],
                env=env,
                stdout=log_handle,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )

            def _first_page_ready() -> bool:
                if proc is not None and proc.poll() is not None:
                    return True
                try:
                    targets = smoke.http_json(debug_port, "/json/list", timeout=2)
                    return any(smoke.is_page(t) for t in targets)
                except (OSError, ValueError):
                    return False

            poll_until(
                _first_page_ready,
                lambda ok: ok,
                timeout=args.startup_timeout,
                interval=0.2,
                label="Orbit first CDP page",
            )
            if proc.poll() is not None:
                print(
                    f"ERROR: Orbit exited early with code {proc.returncode}. "
                    f"See {app_log_path}",
                    file=sys.stderr,
                )
                return 2

            core = _find_core_page(debug_port, timeout=args.startup_timeout)

            # Populate Space 0 (initial Space) and create remaining Spaces.
            for space_idx in range(args.spaces):
                if space_idx > 0:
                    _send_orbit_page_message(
                        core, {"page": "dev", "action": "command", "name": "New Space"}
                    )

                    def _answer_and_wait_space() -> int | None:
                        assert core is not None
                        _send_orbit_page_message(
                            core, {"page": "dev", "action": "space-answer"}
                        )
                        # The first save may persist the initial Space and
                        # the newly appended one together.
                        ids = smoke.space_ids(smoke.read_json(prefs_path))
                        return ids[space_idx] if len(ids) > space_idx else None

                    new_id = poll_until(
                        _answer_and_wait_space,
                        lambda sid: sid is not None,
                        timeout=15.0,
                        interval=0.25,
                        label=f"New Space {space_idx}",
                    )
                    # Preferences change before the animation ends. Otherwise the
                    # first measured command can interrupt setup and count it as #1.
                    poll_until(
                        lambda: any(
                            event.get("to_space") == new_id
                            for event in _read_perf_events(perf_log_path)["space_switch"]
                        ),
                        bool,
                        timeout=5.0,
                        label=f"setup switch to Space {space_idx}",
                    )

                for tab_idx in range(args.tabs_per_space):
                    route = HEAVY_ROUTES[(space_idx * args.tabs_per_space + tab_idx) % len(HEAVY_ROUTES)]
                    url = site.url(f"{route}?space={space_idx}&tab={tab_idx}")
                    _open_tab_and_wait_complete(core, debug_port, url, timeout=25.0)

            setup_line_count = _wait_for_perf_log_settle(
                perf_log_path, settle_s=0.35, timeout=2.5
            )

            if xctrace_bin is not None:
                trace_out = scratch / "space_switch.trace"
                xctrace_proc = subprocess.Popen(
                    [
                        xctrace_bin,
                        "record",
                        "--template",
                        "Time Profiler",
                        "--attach",
                        str(proc.pid),
                        "--output",
                        str(trace_out),
                    ],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    start_new_session=True,
                )

            # Drive real human Space switches by ping-ponging Next/Previous Space.
            space_cursor = max(0, args.spaces - 1)
            direction = -1 if args.spaces > 1 else 1
            for switch_idx in range(args.switches):
                before_count = len(_read_perf_events(perf_log_path).get("space_switch", []))
                if args.spaces <= 1:
                    cmd = "Next Space"
                else:
                    if space_cursor >= args.spaces - 1:
                        direction = -1
                    elif space_cursor <= 0:
                        direction = 1
                    cmd = "Next Space" if direction > 0 else "Previous Space"
                    space_cursor += direction

                _send_orbit_page_message(
                    core, {"page": "dev", "action": "command", "name": cmd}
                )

                poll_until(
                    lambda: len(_read_perf_events(perf_log_path).get("space_switch", [])),
                    lambda count: count > before_count,
                    timeout=5.0,
                    interval=0.05,
                    label=f"space_switch #{switch_idx + 1} ({cmd})",
                )

        full_text = (
            perf_log_path.read_text(encoding="utf-8", errors="replace")
            if perf_log_path.exists()
            else ""
        )
        setup_text, bench_text = split_setup_and_bench_lines(full_text, setup_line_count)
        setup_events = parse_perf_jsonl(setup_text)
        bench_events = parse_perf_jsonl(bench_text)
        setup_counts = {kind: len(setup_events.get(kind, [])) for kind in EVENT_TYPES}
        config = {
            "spaces": args.spaces,
            "tabs_per_space": args.tabs_per_space,
            "switches": args.switches,
            "bundle": str(bundle),
        }
        report = aggregate_perf_report(
            bench_events, config=config, setup_counts=setup_counts
        )

        print(format_summary_table(report))

        baseline: dict[str, Any] | None = None
        if args.compare is not None:
            baseline = json.loads(args.compare.read_text(encoding="utf-8"))

        passed, failures, compare_rows = check_thresholds(
            report,
            max_p95_frame_gap_ms=args.max_p95_frame_gap_ms,
            baseline=baseline,
            regression_pct=args.regression_pct,
        )

        if compare_rows:
            print()
            print(format_compare_table(compare_rows, args.regression_pct))

        if args.out is not None:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

        if not passed:
            for msg in failures:
                print(f"FAIL: {msg}", file=sys.stderr)
            return 1
        return 0
    except TimeoutError as exc:
        print(f"FAIL: {exc}. Keep the test window visible during measurement.", file=sys.stderr)
        return 1
    finally:
        if xctrace_proc is not None:
            end_process_group(xctrace_proc, grace=3.0)
        if core is not None:
            core.close()
        if proc is not None:
            end_process_group(proc, grace=3.0)
        if log_handle is not None:
            log_handle.close()
        if args.keep_scratch:
            print(f"Scratch kept at: {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Measure Orbit Space-switching performance under heavy tabs."
    )
    parser.add_argument(
        "--bundle",
        type=pathlib.Path,
        default=ROOT / "target/bundle/orbit-browser.app",
        help="Path to orbit-browser.app (default: target/bundle/orbit-browser.app)",
    )
    parser.add_argument(
        "--spaces",
        type=int,
        default=4,
        help="Number of Spaces to create and populate (default: 4)",
    )
    parser.add_argument(
        "--tabs-per-space",
        type=int,
        default=5,
        help="Heavy fixture tabs to open per Space (default: 5)",
    )
    parser.add_argument(
        "--switches",
        type=int,
        default=24,
        help="Number of Next/Previous Space switches to execute (default: 24)",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        default=None,
        help="Optional path to write the aggregated JSON report",
    )
    parser.add_argument(
        "--compare",
        type=pathlib.Path,
        default=None,
        help="Optional baseline JSON report to compare against",
    )
    parser.add_argument(
        "--regression-pct",
        type=float,
        default=20.0,
        help="Allowed p50 regression percentage vs --compare (default: 20.0)",
    )
    parser.add_argument(
        "--max-p95-frame-gap-ms",
        type=float,
        default=None,
        help="Optional fail threshold for space_switch.max_frame_gap_ms p95",
    )
    parser.add_argument(
        "--xctrace",
        action="store_true",
        help="Record Time Profiler trace via xcrun xctrace if available",
    )
    parser.add_argument(
        "--keep-scratch",
        action="store_true",
        help="Keep the temporary HOME and perf.jsonl scratch directory",
    )
    parser.add_argument(
        "--startup-timeout",
        type=float,
        default=60.0,
        help="Seconds to wait for Orbit CDP startup (default: 60.0)",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return _run_harness(args)


if __name__ == "__main__":
    sys.exit(main())
