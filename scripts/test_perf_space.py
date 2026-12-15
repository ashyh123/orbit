"""Unit and fixture contract tests for scripts/perf_space.py and heavy fixtures.

    python3 -m unittest discover -s scripts -p 'test_*.py'
"""

from __future__ import annotations

import json
import pathlib
import sys
import unittest
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from agent_fixtures import FixtureServer  # noqa: E402
import perf_space  # noqa: E402


class PerfSpaceParsingAndAggregationTests(unittest.TestCase):
    def test_zero_frames_fail_even_if_p95_hides_one_stall(self) -> None:
        events = {"space_switch": [
            {"frame_count": 0, "interrupted": True},
            {"frame_count": 0, "interrupted": False},
            {"frame_count": 5},
        ]}
        report = perf_space.aggregate_perf_report(events)
        self.assertEqual(report["counts"]["space_switch_zero_frames"], 1)
        passed, failures, _ = perf_space.check_thresholds(report)
        self.assertFalse(passed)
        self.assertIn("zero frames", failures[0])

    def test_parse_perf_jsonl_ignores_blank_and_malformed_lines(self) -> None:
        raw = "\n".join(
            [
                "",
                "   ",
                "not valid json {",
                "[1, 2, 3]",
                json.dumps({"no_event_key": 123}),
                json.dumps(
                    {
                        "event": "space_switch",
                        "from_space": "s0",
                        "to_space": "s1",
                        "target_asleep": False,
                        "interrupted": False,
                        "sync_ms": 1.5,
                        "preview_ms": 4.0,
                        "activate_ms": 6.5,
                        "duration_ms": 12.0,
                        "frame_count": 3,
                        "max_frame_gap_ms": 8.5,
                        "hitch_16ms": 0,
                        "hitch_8ms": 1,
                        "total_hitch_16ms": 0.0,
                    }
                ),
                json.dumps(
                    {
                        "event": "pump_stall",
                        "total_ms": 22.4,
                        "cef_work_ms": 14.1,
                        "disposals_ms": 1.2,
                        "runtime_events_ms": 2.0,
                        "views_ms": 5.1,
                        "views_count": 10,
                    }
                ),
                json.dumps(
                    {
                        "event": "native_apply",
                        "queue_wait_ms": 0.8,
                        "exec_ms": 3.4,
                        "hidden_changed": True,
                        "hidden": False,
                        "keyboard_changed": False,
                    }
                ),
            ]
        )

        parsed = perf_space.parse_perf_jsonl(raw)
        self.assertEqual(len(parsed["space_switch"]), 1)
        self.assertEqual(len(parsed["pump_stall"]), 1)
        self.assertEqual(len(parsed["native_apply"]), 1)
        self.assertEqual(parsed["space_switch"][0]["duration_ms"], 12.0)
        self.assertEqual(parsed["pump_stall"][0]["views_count"], 10)
        self.assertTrue(parsed["native_apply"][0]["hidden_changed"])

    def test_aggregate_perf_report_computes_percentiles_and_counts(self) -> None:
        events = {
            "space_switch": [
                {
                    "event": "space_switch",
                    "duration_ms": float(10 * i),
                    "sync_ms": float(i),
                    "preview_ms": float(2 * i),
                    "activate_ms": float(3 * i),
                    "max_frame_gap_ms": float(4 * i),
                    "total_hitch_16ms": float(i if i > 8 else 0),
                    "frame_count": 5,
                    "hitch_16ms": 1 if i > 8 else 0,
                    "hitch_8ms": 1 if i > 5 else 0,
                    "interrupted": i == 10,
                    "target_asleep": i <= 2,
                }
                for i in range(1, 11)
            ],
            "pump_stall": [
                {
                    "event": "pump_stall",
                    "total_ms": 18.0,
                    "cef_work_ms": 10.0,
                    "disposals_ms": 2.0,
                    "runtime_events_ms": 1.0,
                    "views_ms": 5.0,
                }
            ],
            "native_apply": [
                {
                    "event": "native_apply",
                    "queue_wait_ms": 1.2,
                    "exec_ms": 4.5,
                    "hidden_changed": True,
                    "keyboard_changed": False,
                }
            ],
        }

        report = perf_space.aggregate_perf_report(events, config={"switches": 10})
        dur = report["metrics"]["space_switch.duration_ms"]
        # Only switches 3 through 9 were completed against an awake Space.
        self.assertEqual(dur["runs"], 7)
        self.assertEqual(dur["p50_ms"], 60.0)
        self.assertEqual(dur["p95_ms"], 87.0)
        self.assertEqual(dur["p99_ms"], 89.4)
        self.assertEqual(dur["max_ms"], 90.0)
        self.assertEqual(report["metrics"]["space_wake.duration_ms"]["samples_ms"], [10, 20])
        self.assertEqual(report["metrics"]["space_interrupted.duration_ms"]["samples_ms"], [100])
        self.assertTrue(perf_space.check_thresholds(report, max_p95_frame_gap_ms=36)[0])

        counts = report["counts"]
        self.assertEqual(counts["space_switch"], 10)
        self.assertEqual(counts["space_switch_hot"], 7)
        self.assertEqual(counts["space_switch_interrupted"], 1)
        self.assertEqual(counts["space_switch_target_asleep"], 2)
        self.assertEqual(counts["space_switch_hitch_16ms"], 2)
        self.assertEqual(counts["space_switch_hitch_8ms"], 5)
        self.assertEqual(counts["space_switch_total_frames"], 50)
        self.assertEqual(counts["pump_stall"], 1)
        self.assertEqual(counts["native_apply"], 1)
        self.assertEqual(counts["native_apply_hidden_changed"], 1)
        self.assertEqual(counts["native_apply_keyboard_changed"], 0)

        table = perf_space.format_summary_table(report)
        self.assertIn("space_switch.duration_ms", table)
        self.assertIn("space_switch=10", table)
        self.assertIn("hot=7", table)

    def test_split_setup_and_bench_lines(self) -> None:
        lines = [
            json.dumps({"event": "pump_stall", "total_ms": 20.0}),
            json.dumps({"event": "native_apply", "queue_wait_ms": 1.0, "exec_ms": 2.0}),
            json.dumps({"event": "space_switch", "duration_ms": 12.0}),
            json.dumps({"event": "space_switch", "duration_ms": 15.0}),
        ]
        raw = "\n".join(lines) + "\n"

        # Normal split
        setup_text, bench_text = perf_space.split_setup_and_bench_lines(raw, 2)
        setup_events = perf_space.parse_perf_jsonl(setup_text)
        bench_events = perf_space.parse_perf_jsonl(bench_text)
        self.assertEqual(len(setup_events["pump_stall"]), 1)
        self.assertEqual(len(setup_events["native_apply"]), 1)
        self.assertEqual(len(setup_events["space_switch"]), 0)
        self.assertEqual(len(bench_events["space_switch"]), 2)
        self.assertEqual(len(bench_events["pump_stall"]), 0)

        # setup_line_count=0
        setup_zero, bench_zero = perf_space.split_setup_and_bench_lines(raw, 0)
        self.assertEqual(setup_zero, "")
        self.assertEqual(len(perf_space.parse_perf_jsonl(bench_zero)["space_switch"]), 2)
        self.assertEqual(len(perf_space.parse_perf_jsonl(bench_zero)["pump_stall"]), 1)

        # setup_line_count >= len(lines)
        for count in (len(lines), len(lines) + 5):
            setup_all, bench_empty = perf_space.split_setup_and_bench_lines(raw, count)
            self.assertEqual(bench_empty, "")
            parsed_all = perf_space.parse_perf_jsonl(setup_all)
            self.assertEqual(len(parsed_all["pump_stall"]), 1)
            self.assertEqual(len(parsed_all["space_switch"]), 2)

    def test_aggregate_perf_report_records_setup_counts(self) -> None:
        bench_events = {
            "space_switch": [
                {
                    "event": "space_switch",
                    "duration_ms": 14.0,
                    "frame_count": 2,
                    "interrupted": False,
                    "target_asleep": False,
                    "sync_ms": 1.0,
                    "preview_ms": 2.0,
                    "activate_ms": 3.0,
                    "max_frame_gap_ms": 9.0,
                    "total_hitch_16ms": 0.0,
                }
            ],
            "pump_stall": [],
            "native_apply": [],
        }
        setup_counts = {"space_switch": 0, "pump_stall": 3, "native_apply": 7}
        report = perf_space.aggregate_perf_report(
            bench_events, config={"switches": 1}, setup_counts=setup_counts
        )
        self.assertEqual(report["setup_counts"], setup_counts)
        self.assertEqual(report["counts"]["space_switch"], 1)
        self.assertEqual(report["counts"]["pump_stall"], 0)
        self.assertEqual(report["counts"]["native_apply"], 0)


class PerfSpaceThresholdAndCompareTests(unittest.TestCase):
    def _make_report(self, duration: float, gap: float) -> dict:
        events = {
            "space_switch": [
                {
                    "event": "space_switch",
                    "duration_ms": duration,
                    "frame_count": 2,
                    "interrupted": False,
                    "target_asleep": False,
                    "sync_ms": 1.0,
                    "preview_ms": 2.0,
                    "activate_ms": 3.0,
                    "max_frame_gap_ms": gap,
                    "total_hitch_16ms": 0.0,
                }
            ],
            "pump_stall": [],
            "native_apply": [],
        }
        return perf_space.aggregate_perf_report(events)

    def test_max_p95_frame_gap_threshold_passes_and_fails(self) -> None:
        report = self._make_report(duration=25.0, gap=14.0)
        ok, failures, _ = perf_space.check_thresholds(report, max_p95_frame_gap_ms=16.0)
        self.assertTrue(ok)
        self.assertEqual(failures, [])

        ok, failures, _ = perf_space.check_thresholds(report, max_p95_frame_gap_ms=12.0)
        self.assertFalse(ok)
        self.assertEqual(len(failures), 1)
        self.assertIn("max_frame_gap_ms", failures[0])

    def test_empty_samples_fails_threshold(self) -> None:
        empty = perf_space.aggregate_perf_report(
            {"space_switch": [], "pump_stall": [], "native_apply": []}
        )
        ok, failures, _ = perf_space.check_thresholds(empty, max_p95_frame_gap_ms=20.0)
        self.assertFalse(ok)
        self.assertIn("0 samples", failures[0])

    def test_no_valid_hot_samples_cannot_pass_even_without_a_budget(self) -> None:
        completed = {"interrupted": False, "target_asleep": False, "frame_count": 2, "max_frame_gap_ms": 10.0}
        for change in (
            {"interrupted": True}, {"target_asleep": True}, {"frame_count": 0},
            {"frame_count": None}, {"max_frame_gap_ms": float("nan")}, {"max_frame_gap_ms": None},
        ):
            with self.subTest(change=change):
                report = perf_space.aggregate_perf_report({"space_switch": [{**completed, **change}]})
                self.assertEqual(report["counts"]["space_switch_hot"], 0)
                self.assertFalse(perf_space.check_thresholds(report)[0])

    def test_interrupted_wake_does_not_count_as_a_completed_wake(self) -> None:
        events = {"space_switch": [
            {"interrupted": True, "target_asleep": True, "frame_count": 0, "max_frame_gap_ms": 200},
            {"interrupted": False, "target_asleep": False, "frame_count": 4, "max_frame_gap_ms": 10},
        ]}
        report = perf_space.aggregate_perf_report(events)
        self.assertTrue(perf_space.check_thresholds(report, max_p95_frame_gap_ms=15)[0])
        self.assertEqual(report["counts"]["space_switch_interrupted"], 1)
        self.assertEqual(report["counts"]["space_switch_wake"], 0)

    def test_incomplete_sample_is_visible_among_good_switches(self) -> None:
        event = {"interrupted": False, "target_asleep": False, "frame_count": 4, "max_frame_gap_ms": 10}
        report = perf_space.aggregate_perf_report({"space_switch": [event, {**event, "frame_count": None}]})
        self.assertEqual(report["counts"]["space_switch_hot"], 1)
        self.assertEqual(report["counts"]["space_switch_invalid"], 1)
        self.assertFalse(perf_space.check_thresholds(report)[0])

    def test_unexpected_setup_or_missing_switch_cannot_pass(self) -> None:
        event = {"interrupted": False, "target_asleep": False, "frame_count": 4, "max_frame_gap_ms": 10}
        for received in (1, 3):
            with self.subTest(received=received):
                report = perf_space.aggregate_perf_report({"space_switch": [event] * received}, {"switches": 2})
                ok, failures, _ = perf_space.check_thresholds(report)
                self.assertFalse(ok)
                self.assertIn("expected 2", failures[0])

    def test_baseline_regression_comparison(self) -> None:
        baseline = self._make_report(duration=20.0, gap=10.0)
        within_budget = self._make_report(duration=22.0, gap=11.0)
        regressed = self._make_report(duration=30.0, gap=10.0)

        ok, failures, rows = perf_space.check_thresholds(
            within_budget, baseline=baseline, regression_pct=20.0
        )
        self.assertTrue(ok)
        self.assertEqual(failures, [])
        self.assertGreater(len(rows), 0)

        ok, failures, rows = perf_space.check_thresholds(
            regressed, baseline=baseline, regression_pct=20.0
        )
        self.assertFalse(ok)
        self.assertTrue(any("space_switch.duration_ms" in f for f in failures))
        self.assertTrue(any(r["regressed"] for r in rows))

    def test_baseline_must_share_a_hot_frame_gap_measurement(self) -> None:
        report = self._make_report(duration=20, gap=10)
        for baseline in (
            {"metrics": {}},
            {"metrics": {"space_switch.duration_ms": {"p50_ms": 20}}},
            {"metrics": report["metrics"], "counts": {"space_switch_target_asleep": 2}},
        ):
            with self.subTest(baseline=baseline):
                ok, failures, _ = perf_space.check_thresholds(report, baseline=baseline)
                self.assertFalse(ok)
                self.assertIn("hot", failures[0])

    def test_wake_delay_does_not_fail_hot_comparison(self) -> None:
        def with_wake(gap):
            return perf_space.aggregate_perf_report({"space_switch": [
                {"interrupted": False, "target_asleep": False, "frame_count": 3, "max_frame_gap_ms": 10},
                {"interrupted": False, "target_asleep": True, "frame_count": 3, "max_frame_gap_ms": gap},
            ]})

        ok, failures, rows = perf_space.check_thresholds(with_wake(500), baseline=with_wake(50))
        self.assertTrue(ok, failures)
        self.assertEqual([r["metric"] for r in rows], ["space_switch.max_frame_gap_ms"])

    def test_compare_compatible_with_baseline_lacking_setup_counts(self) -> None:
        old_baseline = self._make_report(duration=20.0, gap=10.0)
        self.assertNotIn("setup_counts", old_baseline)
        del old_baseline["counts"]["space_switch_hot"]

        current = perf_space.aggregate_perf_report(
            {
                "space_switch": [
                    {
                        "event": "space_switch",
                        "duration_ms": 21.0,
                        "frame_count": 2,
                        "interrupted": False,
                        "target_asleep": False,
                        "sync_ms": 1.0,
                        "preview_ms": 2.0,
                        "activate_ms": 3.0,
                        "max_frame_gap_ms": 10.5,
                        "total_hitch_16ms": 0.0,
                    }
                ],
                "pump_stall": [],
                "native_apply": [],
            },
            setup_counts={"space_switch": 0, "pump_stall": 2, "native_apply": 4},
        )
        ok, failures, rows = perf_space.check_thresholds(
            current, baseline=old_baseline, regression_pct=20.0
        )
        self.assertTrue(ok)
        self.assertEqual(failures, [])
        self.assertGreater(len(rows), 0)


class HeavyFixtureRoutesTests(unittest.TestCase):
    def test_heavy_routes_return_200_with_expected_content(self) -> None:
        with FixtureServer() as srv:
            for route, markers in (
                ("/heavy-dom", ("backdrop-filter: blur(8px)", "dom-card", 'data-idx="499"')),
                ("/heavy-canvas", ("<canvas id=\"perf-canvas\">", "requestAnimationFrame")),
                ("/heavy-media-sim", ("@keyframes orbitPulse", "setInterval", "sim-tile")),
            ):
                with urllib.request.urlopen(srv.url(route), timeout=5) as resp:
                    self.assertEqual(resp.status, 200, route)
                    html = resp.read().decode("utf-8")
                    for marker in markers:
                        self.assertIn(marker, html, f"{route} missing {marker}")


if __name__ == "__main__":
    unittest.main()
