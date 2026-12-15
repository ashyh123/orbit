"""Exit status and report contracts for the local verification tools."""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import agent_bench  # noqa: E402
import agent_harness  # noqa: E402
import smoke_test  # noqa: E402
from agent_harness_pkg.stats import (  # noqa: E402
    compare_benchmarks,
    compare_distributions,
    format_compare_table,
    format_distribution_table,
)


class SmokeSelectionTests(unittest.TestCase):
    def test_smoke_needs_at_least_one_executed_check(self) -> None:
        with self.assertRaisesRegex(SystemExit, "no checks"):
            smoke_test.selected_checks(["target-blank"], ["target-blank"])
        skip = smoke_test.Row("skipped", "", smoke_test.SKIPPED, "unavailable")
        ok = smoke_test.Row("completed", "", smoke_test.OK, "")
        self.assertEqual(smoke_test.exit_status([]), 1)
        self.assertEqual(smoke_test.exit_status([skip]), 1)
        self.assertEqual(smoke_test.exit_status([skip, ok]), 0)


class VerifySelectionTests(unittest.TestCase):
    def test_invalid_selection_is_rejected_before_browser_setup(self) -> None:
        for flags, diagnostic in (
            (["--only", "typo"], "typo"),
            (["--only", "osr-screenshot", "--only", "typo"], "typo"),
            (["--skip", "typo"], "typo"),
            (["--only", "osr-screenshot", "--skip", "osr-screenshot"], "no checks"),
        ):
            with self.subTest(flags=flags), patch("agent_harness_pkg.verify.screen_is_locked", return_value=True):
                err = io.StringIO()
                with contextlib.redirect_stderr(err):
                    self.assertEqual(agent_harness.main(flags), 2)
                self.assertIn(diagnostic, err.getvalue().lower())

    def test_live_run_with_only_isolated_checks_fails_and_reports_skips(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, patch("agent_harness_pkg.verify.McpClient"):
            root = pathlib.Path(tmp)
            (root / ("sedna.exe" if os.name == "nt" else "sedna")).touch()
            out = root / "report.json"
            err = io.StringIO()
            with patch.dict(os.environ, ORBIT_DEV_CLI_SOCKET=str(root / "missing.sock")), \
                    contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
                rc = agent_harness.main([
                    "--live", "--bundle", tmp, "--only", "quiet-space-handoff",
                    "--only", "tab-sleep-policy", "--out", str(out),
                ])
            self.assertEqual(json.loads(out.read_text())["summary"], {"ok": 0, "FAIL": 0, "skip": 2})
            self.assertEqual(rc, 1)
            self.assertIn("no checks ran", err.getvalue().lower())


class BenchSelectionTests(unittest.TestCase):
    def test_bench_rejects_runs_that_cannot_collect_samples(self) -> None:
        for flags, diagnostic in (
            (["--only", "flow", "--skip", "flow"], "no scenarios"),
            (["--only", "load", "--no-load"], "no scenarios"),
            (["--only", "load", "--load-levels", ""], "load-levels"),
            (["--only", "load", "--load-seconds", "0"], "load-seconds"),
            (["--runs", "0"], "runs"),
            (["--rounds", "-1"], "rounds"),
        ):
            with self.subTest(flags=flags), patch("agent_harness_pkg.bench.screen_is_locked", return_value=True):
                err = io.StringIO()
                with contextlib.redirect_stderr(err):
                    self.assertEqual(agent_bench.main(flags), 2)
                self.assertIn(diagnostic, err.getvalue().lower())


class ComparisonTests(unittest.TestCase):
    def test_comparison_requires_a_shared_measured_metric(self) -> None:
        valid = {"p50_ms": 8.0}
        baseline = {"metrics": {"click": valid}}
        for compare in (compare_benchmarks, compare_distributions):
            for metrics in (
                {}, {"open": valid}, {"click": {}}, {"click": {"p50_ms": 0, "runs": 0}},
                {"click": {"p50_ms": float("nan")}}, {"click": {"p50_ms": -1}},
            ):
                with self.subTest(compare=compare.__name__, metrics=metrics):
                    self.assertEqual(compare(baseline, {"metrics": metrics}), (False, []))
                    self.assertEqual(compare({"metrics": metrics}, baseline), (False, []))
            with self.subTest(compare=compare.__name__):
                ok, rows = compare(baseline, {"metrics": {"click": valid, "extra": valid}})
                self.assertTrue(ok)
                self.assertEqual([r["metric"] for r in rows], ["click"])
        self.assertIn("No comparable", format_compare_table([], 20))
        self.assertIn("No comparable", format_distribution_table([]))
