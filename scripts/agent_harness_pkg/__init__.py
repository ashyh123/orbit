"""Modular package backing `scripts/agent_harness.py`."""

from __future__ import annotations

from .bench import run_bench
from .checks import ALL_CHECKS, run_tests
from .client import (
    DEFAULT_BUNDLE,
    ROOT,
    SCRIPTS_DIR,
    SUPPORT_DIR,
    CheckFailed,
    HarnessError,
    McpClient,
    OrbitAppRunner,
    ensure_tab,
    find_ref,
    parse_tab_id,
    require_ok,
    result_image_b64,
    result_text,
)
from .stats import (
    compare_benchmarks,
    format_compare_table,
    percentile,
    summarize_samples,
)
from .verify import (
    VERIFY_SUITES,
    CliClient,
    CliError,
    analyze_jpeg_header,
    analyze_png_rgb,
    default_seed_files,
    parse_suite_selection,
    run_verify,
    sample_orbit_resources,
)

__all__ = [
    "ALL_CHECKS",
    "CheckFailed",
    "CliClient",
    "CliError",
    "DEFAULT_BUNDLE",
    "HarnessError",
    "McpClient",
    "OrbitAppRunner",
    "ROOT",
    "SCRIPTS_DIR",
    "SUPPORT_DIR",
    "VERIFY_SUITES",
    "analyze_jpeg_header",
    "analyze_png_rgb",
    "compare_benchmarks",
    "default_seed_files",
    "ensure_tab",
    "find_ref",
    "format_compare_table",
    "parse_suite_selection",
    "parse_tab_id",
    "percentile",
    "require_ok",
    "result_image_b64",
    "result_text",
    "run_bench",
    "run_tests",
    "run_verify",
    "sample_orbit_resources",
    "summarize_samples",
]
