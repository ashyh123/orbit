#!/usr/bin/env python3
"""Orbit Agent E2E verification harness.

Standard library only. Launches the bundled Orbit app in a throwaway HOME
with `agents: true`, `ORBIT_DEV_BACKGROUND=1`, and private realpath
`ORBIT_DEV_AGENT_SOCKET` / `ORBIT_DEV_CLI_SOCKET`, then drives it over
persistent `orbit mcp` (newline-delimited JSON-RPC 2.0) against local
deterministic fixtures from `scripts/agent_fixtures.py`.

Usage:
    python3 scripts/agent_harness.py
    python3 scripts/agent_harness.py --live
    python3 scripts/agent_harness.py --leak
    python3 scripts/agent_harness.py --sleep
    python3 scripts/agent_harness.py --list
    python3 scripts/agent_harness.py --compare baseline.json
"""

from __future__ import annotations

import argparse
import pathlib
import sys

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from agent_harness_pkg import (  # noqa: E402
    CHECKS,
    DEFAULT_BUNDLE,
    LEAK_CHECKS,
    SLEEP_CHECKS,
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
    parse_tab_id,
    percentile,
    run_verify,
    sample_orbit_resources,
    summarize_samples,
)


ROOT = SCRIPTS_DIR.parent


def default_bundle_binary() -> pathlib.Path:
    if sys.platform == "darwin":
        return ROOT / "target/bundle/orbit-browser.app/Contents/MacOS/orbit-browser"
    if sys.platform == "win32":
        return ROOT / "target/bundle/orbit-browser/orbit-browser.exe"
    return ROOT / "target/bundle/orbit-browser/orbit-browser"


def default_bundle_path() -> pathlib.Path:
    if sys.platform == "darwin":
        return DEFAULT_BUNDLE
    return default_bundle_binary()


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Orbit Agent E2E verification harness")
    parser.add_argument("--bundle", type=pathlib.Path, default=default_bundle_path())
    parser.add_argument("--out", type=str, default=None)
    parser.add_argument("--keep-scratch", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    # Check selection flags
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--only", action="append", default=[])
    parser.add_argument("--skip", action="append", default=[])
    # Run mode flags
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--leak", action="store_true")
    parser.add_argument("--sleep", action="store_true", help="also run the minutes-long tab/Space sleep checks")
    parser.add_argument("--max-rss-growth-mb", type=float, default=150.0)
    # Baseline comparison flags
    parser.add_argument("--compare", type=str, default=None)
    parser.add_argument("--regression-pct", type=float, default=20.0)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    return run_verify(parse_args(argv))


__all__ = [
    "CHECKS",
    "CheckFailed",
    "CliClient",
    "CliError",
    "DEFAULT_BUNDLE",
    "HarnessError",
    "LEAK_CHECKS",
    "SLEEP_CHECKS",
    "McpClient",
    "OrbitAppRunner",
    "analyze_jpeg_header",
    "analyze_png_rgb",
    "compare_benchmarks",
    "default_bundle_binary",
    "default_bundle_path",
    "default_seed_files",
    "ensure_tab",
    "find_ref",
    "format_compare_table",
    "main",
    "parse_args",
    "parse_tab_id",
    "percentile",
    "run_verify",
    "sample_orbit_resources",
    "summarize_samples",
]

if __name__ == "__main__":
    raise SystemExit(main())
