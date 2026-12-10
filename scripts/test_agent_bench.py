"""Contract tests for `agent_bench.py`'s statistics and scenario selection (no app needed)."""

from __future__ import annotations

import pathlib
import sys
import unittest

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from agent_harness_pkg.bench import SCENARIOS, select_scenarios  # noqa: E402
from agent_harness_pkg.client import HarnessError  # noqa: E402
from agent_harness_pkg.stats import (  # noqa: E402
    bootstrap_median_ci,
    compare_distributions,
    describe_samples,
    mann_whitney_u,
)


def report(samples: list[float]) -> dict:
    return {"metrics": {"m": describe_samples(samples)}}


class MannWhitneyTest(unittest.TestCase):
    def test_fully_separated_samples(self) -> None:
        # U = 0, n1 = n2 = 5, continuity-corrected normal approximation: z = 12 / sqrt(22.9167).
        self.assertAlmostEqual(mann_whitney_u([1, 2, 3, 4, 5], [6, 7, 8, 9, 10]), 0.01219, places=4)

    def test_identical_samples_are_not_different(self) -> None:
        self.assertEqual(mann_whitney_u([3, 3, 3], [3, 3, 3]), 1.0)
        self.assertGreater(mann_whitney_u([1, 2, 3, 4], [1, 2, 3, 4]), 0.9)

    def test_symmetric(self) -> None:
        a, b = [1.0, 4.0, 2.5, 7.0], [3.0, 5.0, 6.0, 8.0, 9.0]
        self.assertAlmostEqual(mann_whitney_u(a, b), mann_whitney_u(b, a))


class SummaryTest(unittest.TestCase):
    def test_ci_brackets_median(self) -> None:
        samples = [10.0 + (i % 7) for i in range(40)]
        lo, hi = bootstrap_median_ci(samples)
        self.assertLessEqual(lo, 13.0)
        self.assertGreaterEqual(hi, 13.0)

    def test_p99_only_with_enough_samples(self) -> None:
        self.assertNotIn("p99_ms", describe_samples([1.0] * 99))
        self.assertIn("p99_ms", describe_samples([1.0] * 100))

    def test_keeps_old_report_keys(self) -> None:
        m = describe_samples([1.0, 2.0, 3.0], [100, 200, 300], calls=7)
        for key in ("runs", "p50_ms", "p95_ms", "samples_ms", "payload_bytes_p50", "est_tokens_p50"):
            self.assertIn(key, m)
        self.assertEqual(m["calls"], 7)


class CompareTest(unittest.TestCase):
    def test_large_significant_slowdown_regresses(self) -> None:
        ok, rows = compare_distributions(report([10.0 + i * 0.1 for i in range(30)]),
                                         report([20.0 + i * 0.1 for i in range(30)]))
        self.assertFalse(ok)
        self.assertEqual(rows[0]["verdict"], "regressed")

    def test_noisy_overlap_is_not_a_regression(self) -> None:
        # Median +27.5% (20 -> 25.5), but the sets overlap heavily: not significant, so not a regression.
        base = [10, 30, 11, 29, 12, 28]
        curr = [11, 32, 25, 26, 12, 31]
        ok, rows = compare_distributions(report(base), report(curr))
        self.assertGreater(rows[0]["delta_pct"], 10.0)
        self.assertTrue(ok)
        self.assertEqual(rows[0]["verdict"], "same")

    def test_small_significant_change_is_within_threshold(self) -> None:
        ok, rows = compare_distributions(report([10.0] * 20 + [10.1] * 10), report([10.5] * 30))
        self.assertTrue(ok)
        self.assertEqual(rows[0]["verdict"], "same")

    def test_old_baseline_without_samples_uses_threshold_only(self) -> None:
        base = {"metrics": {"m": {"p50_ms": 10.0}}}
        ok, rows = compare_distributions(base, report([15.0] * 10))
        self.assertFalse(ok)
        self.assertIsNone(rows[0]["p_value"])

    def test_improvement(self) -> None:
        ok, rows = compare_distributions(report([20.0 + i * 0.1 for i in range(30)]),
                                         report([10.0 + i * 0.1 for i in range(30)]))
        self.assertTrue(ok)
        self.assertEqual(rows[0]["verdict"], "improved")


class SelectionTest(unittest.TestCase):
    def test_names_are_unique(self) -> None:
        names = [s.name for s in SCENARIOS]
        self.assertEqual(len(names), len(set(names)))

    def test_select_by_tier_and_skip(self) -> None:
        flows = select_scenarios(["flow"], ["e2e_form_flow"])
        self.assertTrue(flows)
        self.assertTrue(all(s.tier == "flow" for s in flows))
        self.assertNotIn("e2e_form_flow", {s.name for s in flows})

    def test_load_alone_selects_no_scenarios(self) -> None:
        self.assertEqual(select_scenarios(["load"], []), [])

    def test_unknown_name_is_rejected(self) -> None:
        with self.assertRaises(HarnessError):
            select_scenarios(["snapshot_typo"], [])


class VsEgoliteScriptTest(unittest.TestCase):
    def test_rendered_scripts_have_no_placeholders(self) -> None:
        from agent_harness_pkg.vs_egolite import ADAPTERS, BODY, COLD_TASK, render

        for tool in ADAPTERS:
            for body in (BODY, COLD_TASK):
                js = render(tool, body, "http://127.0.0.1:1", 1, 2, pathlib.Path("/tmp/shots"))
                self.assertNotIn("__", js.replace("__proto__", ""), f"{tool}: unfilled placeholder")
                self.assertIn("const B = {", js)

    def test_adapters_define_the_same_operations(self) -> None:
        import re

        from agent_harness_pkg.vs_egolite import ADAPTERS

        ops = {t: set(re.findall(r"^\s+(?:async )?(\w+)[:(]", js, re.M)) for t, js in ADAPTERS.items()}
        self.assertEqual(ops["orbit"], ops["egolite"])

    def test_screenshot_freshness_reads_the_color_painted(self) -> None:
        import struct
        import tempfile
        import zlib

        from agent_harness_pkg.vs_egolite import check_shots

        def png(rgb: tuple[int, int, int]) -> bytes:
            raw = b"".join(b"\x00" + bytes(rgb) * 4 for _ in range(4))
            chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
            ihdr = struct.pack(">IIBBBBB", 4, 4, 8, 2, 0, 0, 0)
            return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")

        with tempfile.TemporaryDirectory() as d:
            fresh = pathlib.Path(d, "a-1-red.png")
            stale = pathlib.Path(d, "a-2-blue.png")
            fresh.write_bytes(png((255, 0, 0)))
            stale.write_bytes(png((255, 0, 0)))  # asked for blue, shows red: a stale frame
            self.assertEqual(check_shots([str(fresh), str(stale)]), (1, 1, 0))


if __name__ == "__main__":
    unittest.main()
