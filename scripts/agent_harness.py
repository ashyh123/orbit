#!/usr/bin/env python3
"""Orbit Agent E2E correctness & performance benchmark harness.

Standard library only. Launches the bundled Orbit app in a throwaway HOME
with `agents: true`, `ORBIT_DEV_BACKGROUND=1`, and private realpath
`ORBIT_DEV_AGENT_SOCKET` / `ORBIT_DEV_CLI_SOCKET`, then drives it over
persistent `orbit mcp` (newline-delimited JSON-RPC 2.0) against local
deterministic fixtures from `scripts/agent_fixtures.py`.

Usage:
    python3 scripts/agent_harness.py --mode test
    python3 scripts/agent_harness.py --mode test --list
    python3 scripts/agent_harness.py --mode bench --runs 5 --out docs/benchmarks/agent/baseline.json
    python3 scripts/agent_harness.py --mode bench --runs 5 --compare docs/benchmarks/agent/baseline.json
    python3 scripts/agent_harness.py --mode bench --runs 5 --compare-egolite
"""

from __future__ import annotations

import argparse
import pathlib
import sys

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from agent_harness_pkg import (  # noqa: E402
    ALL_CHECKS,
    DEFAULT_BUNDLE,
    VERIFY_SUITES,
    CheckFailed,
    CliClient,
    CliError,
    HarnessError,
    McpClient,
    OrbitAppRunner,
    analyze_jpeg_header,
    analyze_png_rgb,
    compare_benchmarks,
    default_seed_files,
    ensure_tab,
    find_ref,
    format_compare_table,
    parse_suite_selection,
    parse_tab_id,
    percentile,
    run_bench,
    run_tests,
    run_verify,
    sample_orbit_resources,
    summarize_samples,
)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Orbit Agent E2E test & benchmark harness")
    parser.add_argument("--mode", choices=["test", "bench", "verify"], default="test")
    parser.add_argument("--bundle", type=pathlib.Path, default=DEFAULT_BUNDLE)
    parser.add_argument("--out", type=str, default=None)
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    # Test / verify selection flags
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--only", action="append", default=[])
    parser.add_argument("--skip", action="append", default=[])
    # Bench mode flags
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--compare", type=str, default=None)
    parser.add_argument("--regression-pct", type=float, default=20.0)
    parser.add_argument("--compare-egolite", action="store_true")
    # Verify mode flags
    parser.add_argument("--profile", choices=["quick", "full"], default="quick")
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--suite", type=str, default=None)
    parser.add_argument("--max-rss-growth-mb", type=float, default=150.0)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.mode == "test":
        return run_tests(args)
    if args.mode == "verify":
        return run_verify(args)
    return run_bench(args)


__all__ = [
    "ALL_CHECKS",
    "CheckFailed",
    "CliClient",
    "CliError",
    "DEFAULT_BUNDLE",
    "HarnessError",
    "McpClient",
    "OrbitAppRunner",
    "VERIFY_SUITES",
    "analyze_jpeg_header",
    "analyze_png_rgb",
    "compare_benchmarks",
    "default_seed_files",
    "ensure_tab",
    "find_ref",
    "format_compare_table",
    "main",
    "parse_args",
    "parse_suite_selection",
    "parse_tab_id",
    "percentile",
    "run_verify",
    "sample_orbit_resources",
    "summarize_samples",
]

if __name__ == "__main__":
    raise SystemExit(main())
