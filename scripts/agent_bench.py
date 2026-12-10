#!/usr/bin/env python3
"""Orbit agent-side performance benchmark.

Standard library only. Launches the bundled Orbit in a throwaway HOME (like
`agent_harness.py`), then times what an agent waits for over `sedna mcp`
against local deterministic fixtures: single tool calls, multi-step tasks done
per-call / `batch` / `script`, new-agent cold start, and N concurrent agents.

    python3 scripts/agent_bench.py --list
    python3 scripts/agent_bench.py --out docs/benchmarks/agent/<name>.json
    python3 scripts/agent_bench.py --compare docs/benchmarks/agent/<baseline>.json
    python3 scripts/agent_bench.py --only flow --no-load
"""

from __future__ import annotations

import pathlib
import sys

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from agent_harness import default_bundle_path  # noqa: E402
from agent_harness_pkg.bench import parse_args, run_bench  # noqa: E402


def main(argv: list[str] | None = None) -> int:
    return run_bench(parse_args(argv, default_bundle=default_bundle_path()))


if __name__ == "__main__":
    raise SystemExit(main())
