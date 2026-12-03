#!/usr/bin/env python3
"""Unit tests for `scripts/agent_eval.py`.

Auto-discovered by `just test` (`python3 -m unittest discover -s scripts -p 'test_*.py'`).
Zero live browser launches: `OrbitAppRunner` and `McpClient` are mocked.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import pathlib
import shutil
import sys
import tempfile
import unittest
import urllib.error
import urllib.request
from typing import Any

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import agent_eval  # noqa: E402
import _harness_common  # noqa: E402


class MetricsTests(unittest.TestCase):
    def test_pass_at_k(self) -> None:
        self.assertEqual(agent_eval.pass_at_k(0, 0, 1), 0.0)
        self.assertEqual(agent_eval.pass_at_k(5, 0, 1), 0.0)
        self.assertEqual(agent_eval.pass_at_k(5, 5, 1), 1.0)
        self.assertAlmostEqual(agent_eval.pass_at_k(4, 2, 1), 0.5)
        # With n=4, c=2, k=2: 1 - comb(2,2)/comb(4,2) = 1 - 1/6 = 5/6
        self.assertAlmostEqual(agent_eval.pass_at_k(4, 2, 2), 5.0 / 6.0)
        # If n - c < k, at least one pass is guaranteed
        self.assertEqual(agent_eval.pass_at_k(4, 2, 3), 1.0)

    def test_pass_pow_k(self) -> None:
        self.assertEqual(agent_eval.pass_pow_k(0, 0, 1), 0.0)
        self.assertEqual(agent_eval.pass_pow_k(5, 0, 1), 0.0)
        self.assertEqual(agent_eval.pass_pow_k(5, 5, 3), 1.0)
        self.assertEqual(agent_eval.pass_pow_k(4, 2, 3), 0.0)
        # With n=4, c=2, k=2: comb(2,2)/comb(4,2) = 1/6
        self.assertAlmostEqual(agent_eval.pass_pow_k(4, 2, 2), 1.0 / 6.0)
        self.assertAlmostEqual(agent_eval.pass_pow_k(4, 2, 1), 0.5)


class FixtureAndGraderTests(unittest.TestCase):
    def setUp(self) -> None:
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def _get(self, url: str) -> tuple[int, str]:
        with self.opener.open(url, timeout=5) as resp:
            return resp.status, resp.read().decode("utf-8")

    def _post_json(self, url: str, payload: dict[str, Any]) -> tuple[int, dict[str, Any]]:
        data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            url,
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with self.opener.open(req, timeout=5) as resp:
                return resp.status, json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as err:
            with err:
                return err.code, json.loads(err.read().decode("utf-8"))

    def test_wizard_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, html = self._get(srv.url("/tasks/wizard"))
            self.assertEqual(code, 200)
            self.assertIn("Onboarding Wizard", html)

            ok, _ = agent_eval.grade_controlled_form_wizard(srv, None)
            self.assertFalse(ok)

            _, val_bad = self._post_json(srv.url("/api/wizard/validate"), {"name": "", "email": "bad"})
            self.assertFalse(val_bad["ok"])

            _, val_ok = self._post_json(
                srv.url("/api/wizard/validate"),
                {"name": "Ada Lovelace", "email": "ada@example.test"},
            )
            self.assertTrue(val_ok["ok"])

            _, sub = self._post_json(srv.url("/api/wizard/submit"), agent_eval.EXPECTED_WIZARD)
            self.assertTrue(sub["ok"])
            ok, _ = agent_eval.grade_controlled_form_wizard(srv, None)
            self.assertTrue(ok)

            srv.reset_state()
            ok, _ = agent_eval.grade_controlled_form_wizard(srv, None)
            self.assertFalse(ok)

    def test_shadow_iframe_checkout_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, html = self._get(srv.url("/tasks/checkout"))
            self.assertEqual(code, 200)
            self.assertIn("attachShadow", html)
            code_f, html_f = self._get(srv.url("/tasks/checkout-frame"))
            self.assertEqual(code_f, 200)
            self.assertIn("Place Order", html_f)

            # Placing order without adding to cart must fail
            status, body = self._post_json(
                srv.url("/api/checkout/order"),
                {"recipient": "Grace Hopper", "address": "42 Harbor Way"},
            )
            self.assertEqual(status, 400)
            self.assertFalse(body["ok"])
            ok, _ = agent_eval.grade_shadow_iframe_checkout(srv, None)
            self.assertFalse(ok)

            # Add to cart then place order
            status, body = self._post_json(srv.url("/api/checkout/cart"), {"item": "orbit-kbd", "quantity": 1})
            self.assertEqual(status, 200)
            self.assertTrue(body["ok"])

            status, body = self._post_json(
                srv.url("/api/checkout/order"),
                {"recipient": "Grace Hopper", "address": "42 Harbor Way"},
            )
            self.assertEqual(status, 200)
            self.assertTrue(body["ok"])
            ok, _ = agent_eval.grade_shadow_iframe_checkout(srv, None)
            self.assertTrue(ok)

    def test_dialog_gated_delete_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, html = self._get(srv.url("/tasks/delete"))
            self.assertEqual(code, 200)
            self.assertIn("Delete Workspace", html)

            ok, _ = agent_eval.grade_dialog_gated_delete(srv, None)
            self.assertFalse(ok)

            status, body = self._post_json(srv.url("/api/delete"), {"confirm": "NOPE"})
            self.assertEqual(status, 400)
            self.assertFalse(body["ok"])
            ok, _ = agent_eval.grade_dialog_gated_delete(srv, None)
            self.assertFalse(ok)

            status, body = self._post_json(srv.url("/api/delete"), {"confirm": "DELETE"})
            self.assertEqual(status, 200)
            self.assertTrue(body["ok"])
            ok, _ = agent_eval.grade_dialog_gated_delete(srv, None)
            self.assertTrue(ok)

    def test_parallel_catalog_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, idx = self._get(srv.url("/tasks/catalog"))
            self.assertEqual(code, 200)
            for path, expected_sku in (
                ("/tasks/catalog/p1", "SKU-101"),
                ("/tasks/catalog/p2", "SKU-102"),
                ("/tasks/catalog/p3", "SKU-103"),
            ):
                self.assertIn(path, idx)
                c, body = self._get(srv.url(path))
                self.assertEqual(c, 200)
                self.assertIn(expected_sku, body)

            ok, _ = agent_eval.grade_parallel_catalog_extract(srv, agent_eval.EXPECTED_CATALOG)
            self.assertTrue(ok)
            ok, _ = agent_eval.grade_parallel_catalog_extract(
                srv, json.dumps(agent_eval.EXPECTED_CATALOG)
            )
            self.assertTrue(ok)

            # Out-of-stock cheapest item (SKU-102) must fail
            ok, _ = agent_eval.grade_parallel_catalog_extract(
                srv, {"cheapest_in_stock_sku": "SKU-102", "in_stock_count": 2}
            )
            self.assertFalse(ok)
            ok, _ = agent_eval.grade_parallel_catalog_extract(srv, "not-json")
            self.assertFalse(ok)

    def test_ptc_paginated_table_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, html = self._get(srv.url("/tasks/paginated-table"))
            self.assertEqual(code, 200)
            self.assertIn("ROW-001", html)
            self.assertIn("ROW-100", html)
            self.assertIn("next-page", html)

            ok, _ = agent_eval.grade_ptc_paginated_table_extract(srv, agent_eval.EXPECTED_PAGINATED_TABLE)
            self.assertTrue(ok)
            ok, _ = agent_eval.grade_ptc_paginated_table_extract(
                srv, json.dumps(agent_eval.EXPECTED_PAGINATED_TABLE)
            )
            self.assertTrue(ok)
            ok, _ = agent_eval.grade_ptc_paginated_table_extract(srv, {"matching_count": 0})
            self.assertFalse(ok)
            ok, _ = agent_eval.grade_ptc_paginated_table_extract(srv, "bad-json")
            self.assertFalse(ok)

    def test_dense_list_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, html = self._get(srv.url("/tasks/dense-list"))
            self.assertEqual(code, 200)
            self.assertIn("Priority Target 087", html)
            self.assertIn("ITEM-120", html)

            ok, _ = agent_eval.grade_dense_list_snapshot_budget(srv, None)
            self.assertFalse(ok)

            status, body = self._post_json(srv.url("/api/dense-list/select"), {"id": "ITEM-087"})
            self.assertEqual(status, 200)
            self.assertTrue(body["ok"])
            ok, _ = agent_eval.grade_dense_list_snapshot_budget(srv, None)
            self.assertTrue(ok)

    def test_cross_turn_error_recovery_route_and_grader(self) -> None:
        with agent_eval.EvalServer() as srv:
            code, html = self._get(srv.url("/tasks/error-recovery"))
            self.assertEqual(code, 200)
            self.assertIn("Refresh List", html)
            self.assertIn("window.confirm", html)

            ok, _ = agent_eval.grade_cross_turn_error_recovery(srv, None)
            self.assertFalse(ok)

            # First commit returns 503 transient error
            status1, body1 = self._post_json(srv.url("/api/recovery/commit"), {"action": "commit"})
            self.assertEqual(status1, 503)
            self.assertFalse(body1["ok"])
            ok, _ = agent_eval.grade_cross_turn_error_recovery(srv, None)
            self.assertFalse(ok)

            # Second commit succeeds
            status2, body2 = self._post_json(srv.url("/api/recovery/commit"), {"action": "commit"})
            self.assertEqual(status2, 200)
            self.assertTrue(body2["ok"])
            ok, _ = agent_eval.grade_cross_turn_error_recovery(srv, None)
            self.assertTrue(ok)


class CliArgTests(unittest.TestCase):
    def test_parse_args_defaults_and_validation(self) -> None:
        args = agent_eval.parse_args([])
        self.assertEqual(args.driver, "scripted")
        self.assertEqual(args.trials, 1)
        self.assertFalse(args.keep_scratch)

        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                agent_eval.parse_args(["--driver", "cmd"])

            with self.assertRaises(SystemExit):
                agent_eval.parse_args(["--trials", "0"])

    def test_select_tasks(self) -> None:
        selected = agent_eval._select_tasks(["controlled-form-wizard,dialog-gated-delete", "dialog-gated-delete"])
        self.assertEqual([t.task_id for t in selected], ["controlled-form-wizard", "dialog-gated-delete"])
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                agent_eval._select_tasks(["nonexistent-task"])


class _FakeMcpClient:
    """In-memory mock McpClient that simulates Orbit MCP responses against EvalServer."""

    def __init__(self, srv_box: list[agent_eval.EvalServer]) -> None:
        self._srv_box = srv_box
        self._current_url = ""
        self._step = 0

    def start(self) -> "_FakeMcpClient":
        return self

    def initialize(self, _client_name: str = "orbit-eval") -> dict[str, Any]:
        return {}

    def close(self) -> None:
        return

    def _ok(self, text: str) -> tuple[dict[str, Any], float, int]:
        raw = text.encode("utf-8")
        return {"isError": False, "content": [{"type": "text", "text": text}]}, 1.5, len(raw)

    def call_tool(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        timeout: float = 30.0,  # noqa: ARG002
    ) -> tuple[dict[str, Any], float, int]:
        args = arguments or {}
        srv = self._srv_box[0]
        if name == "tabs":
            return self._ok("t1 active")
        if name in ("open", "navigate"):
            self._current_url = str(args.get("url", ""))
            self._step = 0
            return self._ok("t1")
        if name == "wait":
            return self._ok("ok")
        if name == "snapshot":
            if "/tasks/wizard" in self._current_url:
                if self._step == 0:
                    return self._ok(
                        '- textbox "Full Name" [ref=e1]\n- textbox "Email" [ref=e2]\n- button "Next" [ref=e3]'
                    )
                return self._ok('- textbox "Role" [ref=e4]\n- button "Submit" [ref=e5]')
            if "/tasks/checkout" in self._current_url:
                if self._step == 0:
                    return self._ok('- button "Add to Cart" [ref=e10]')
                return self._ok(
                    '- textbox "Recipient" [ref=e11]\n- textbox "Address" [ref=e12]\n- button "Place Order" [ref=e13]'
                )
            if "/tasks/delete" in self._current_url:
                return self._ok('- button "Delete Workspace" [ref=e20]')
            if "/tasks/dense-list" in self._current_url:
                return self._ok('- button "Claim ITEM-087" [ref=e30]')
            if "/tasks/error-recovery" in self._current_url:
                if self._step == 0:
                    return self._ok('- button "Refresh List" [ref=e40]\n- button "Proceed" [ref=e41]')
                return self._ok('- button "Refresh List" [ref=e42]\n- button "Proceed" [ref=e43]')
            return self._ok("")
        if name == "type":
            return self._ok("typed")
        if name == "click":
            ref = args.get("ref")
            if ref == "e3":
                self._step = 1
            elif ref == "e5":
                srv.state["wizard_submission"] = dict(agent_eval.EXPECTED_WIZARD)
            elif ref == "e10":
                srv.state["checkout_cart"] = {"item": "orbit-kbd", "quantity": 1}
                self._step = 1
            elif ref == "e13":
                srv.state["checkout_order"] = dict(agent_eval.EXPECTED_CHECKOUT)
            elif ref == "e30" or f"Claim {agent_eval.DENSE_LIST_EXPECTED_ID}" in str(args.get("locator", "")):
                srv.state["dense_list_selected"] = agent_eval.DENSE_LIST_EXPECTED_ID
            elif ref == "e40":
                self._step = 1
            return self._ok("clicked")
        if name == "dialog":
            if args.get("prompt_text") == "DELETE":
                srv.state["deleted"] = True
            elif "/tasks/error-recovery" in self._current_url and args.get("accept"):
                srv.state["recovery_attempts"] = int(srv.state.get("recovery_attempts", 0)) + 1
                if srv.state["recovery_attempts"] >= 2:
                    srv.state["recovery_committed"] = True
            return self._ok("handled")
        if name in ("hand_off", "wait_for_control", "release"):
            return self._ok("ok")
        if name == "script":
            code = str(args.get("code", ""))
            if "/tasks/paginated-table" in code:
                return self._ok(json.dumps(agent_eval.EXPECTED_PAGINATED_TABLE))
            if "/eval/price-compare" in code:
                return self._ok(json.dumps(agent_eval.EXPECTED_PRICE_COMPARE))
            if "/eval/ticket" in code:
                srv.state["ticket_submission"] = dict(agent_eval.EXPECTED_TICKET)
                return self._ok(json.dumps({"receipt": agent_eval.EXPECTED_TICKET["receipt"]}))
            if "/eval/shop" in code or "/eval/articles" in code or "/eval/account-report" in code:
                return self._ok(json.dumps({"ok": True}))
            return self._ok(json.dumps(agent_eval.EXPECTED_CATALOG))
        return {"isError": True, "content": [{"type": "text", "text": f"unknown tool {name}"}]}, 1.0, 20


class _FakeAppRunner:
    def __init__(
        self,
        bundle: pathlib.Path,  # noqa: ARG002
        out_dir: pathlib.Path,
        keep_scratch: bool = False,
        srv_box: list[agent_eval.EvalServer] | None = None,
    ) -> None:
        self.out_dir = out_dir
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.keep_scratch = keep_scratch
        self.scratch = pathlib.Path(os.path.realpath(tempfile.mkdtemp(prefix="orbit-fake-app-")))
        self.sock_path = self.scratch / "a.sock"
        self.cli = self.scratch / "orbit"
        self._srv_box = srv_box if srv_box is not None else []

    def cli_env(self) -> dict[str, str]:
        return dict(os.environ)

    def mcp_client(self) -> _FakeMcpClient:
        return _FakeMcpClient(self._srv_box)

    def __enter__(self) -> "_FakeAppRunner":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        if not self.keep_scratch:
            shutil.rmtree(self.scratch, ignore_errors=True)


class MockDriverExecutionTests(unittest.TestCase):
    def test_scripted_driver_all_tasks_and_artifacts(self) -> None:
        srv_box: list[agent_eval.EvalServer] = []
        orig_enter = agent_eval.EvalServer.__enter__

        def capture_enter(self_srv: agent_eval.EvalServer) -> agent_eval.EvalServer:
            srv_box.clear()
            srv_box.append(self_srv)
            return orig_enter(self_srv)

        with tempfile.TemporaryDirectory() as out_tmp:
            out_dir = pathlib.Path(out_tmp) / "eval-out"
            args = agent_eval.parse_args(["--trials", "2", "--out", str(out_dir)])
            orig_enter_attr = agent_eval.EvalServer.__enter__
            agent_eval.EvalServer.__enter__ = capture_enter  # type: ignore[method-assign]
            try:
                summary = agent_eval.run_eval(
                    args,
                    runner_factory=lambda **kw: _FakeAppRunner(srv_box=srv_box, **kw),
                )
            finally:
                agent_eval.EvalServer.__enter__ = orig_enter_attr  # type: ignore[method-assign]

            agg = summary["aggregate"]
            self.assertEqual(agg["tasks"], 13)
            self.assertEqual(agg["total_trials"], 26)
            self.assertEqual(agg["passed_trials"], 26)
            self.assertEqual(agg["pass@1"], 1.0)
            self.assertEqual(agg["pass@2"], 1.0)
            self.assertEqual(agg["pass^2"], 1.0)
            self.assertGreater(agg["total_tool_calls"], 0)
            self.assertGreater(agg["total_snapshot_bytes"], 0)
            self.assertGreater(agg["total_payload_bytes"], 0)
            self.assertGreater(agg["est_total_tokens"], 0)
            self.assertGreater(agg["est_snapshot_tokens"], 0)
            self.assertGreaterEqual(agg["script_call_count"], 4)
            self.assertEqual(agg["error_count"], 0)
            self.assertGreater(agg["bytes_per_ref"], 0.0)

            results_file = out_dir / "results.json"
            self.assertTrue(results_file.exists())
            parsed = json.loads(results_file.read_text(encoding="utf-8"))
            self.assertEqual(parsed["aggregate"]["passed_trials"], 26)

            transcript = out_dir / "transcripts" / "controlled-form-wizard_trial_1.json"
            self.assertTrue(transcript.exists())
            t_data = json.loads(transcript.read_text(encoding="utf-8"))
            self.assertTrue(t_data["passed"])
            self.assertGreater(len(t_data["tool_calls"]), 0)
            self.assertGreater(t_data["est_total_tokens"], 0)

    def test_cmd_driver_executes_external_command_with_env(self) -> None:
        agent_script = (
            "import json, os, urllib.request; "
            "assert os.environ['ORBIT_TASK_ID'] == 'parallel-catalog-extract'; "
            "assert '/tasks/catalog' in os.environ['ORBIT_START_URL']; "
            "assert os.environ['ORBIT_SOCKET']; "
            "assert os.environ['ORBIT_CLI']; "
            "assert os.environ['ORBIT_TASK_PROMPT']; "
            "open(os.environ['ORBIT_RESULT_FILE'], 'w').write(json.dumps("
            "{'cheapest_in_stock_sku': 'SKU-103', 'in_stock_count': 2, "
            "'_eval_meta': {'snapshot_bytes': 128, 'tool_calls': [{'tool': 'script', 'latency_ms': 10.0, 'raw_bytes': 64, 'is_error': False}]}}"
            "))"
        )
        cmd = f"{sys.executable} -c {json.dumps(agent_script)}"
        with tempfile.TemporaryDirectory() as out_tmp:
            args = agent_eval.parse_args(
                [
                    "--driver",
                    "cmd",
                    "--agent-cmd",
                    cmd,
                    "--only",
                    "parallel-catalog-extract",
                    "--out",
                    out_tmp,
                ]
            )
            summary = agent_eval.run_eval(
                args,
                runner_factory=lambda **kw: _FakeAppRunner(**kw),
            )
            agg = summary["aggregate"]
            self.assertEqual(agg["passed_trials"], 1)
            self.assertEqual(agg["pass@1"], 1.0)
            self.assertEqual(agg["total_tool_calls"], 1)
            self.assertEqual(agg["total_snapshot_bytes"], 128)
            self.assertEqual(agg["total_payload_bytes"], 64)
            self.assertEqual(agg["est_total_tokens"], 16)
            self.assertEqual(agg["est_snapshot_tokens"], 32)
            self.assertEqual(agg["script_call_count"], 1)
            self.assertEqual(agg["error_count"], 0)

    def test_cmd_driver_nonzero_exit_timeout_and_invalid_json(self) -> None:
        cases = [
            ("nonzero", f"{sys.executable} -c \"import sys; sys.stderr.write('boom'); sys.exit(2)\"", 5.0, "HarnessError"),
            ("timeout", f"{sys.executable} -c \"import time; time.sleep(2.0)\"", 0.2, "TimeoutExpired"),
            ("badjson", f"{sys.executable} -c \"import os; open(os.environ['ORBIT_RESULT_FILE'], 'w').write('{{bad')\"", 5.0, "JSONDecodeError"),
        ]
        for label, cmd, timeout_s, expected_err in cases:
            with self.subTest(case=label):
                args = agent_eval.parse_args(
                    [
                        "--driver",
                        "cmd",
                        "--agent-cmd",
                        cmd,
                        "--only",
                        "parallel-catalog-extract",
                        "--timeout",
                        str(timeout_s),
                    ]
                )
                summary = agent_eval.run_eval(
                    args,
                    runner_factory=lambda **kw: _FakeAppRunner(**kw),
                )
                self.assertEqual(summary["aggregate"]["passed_trials"], 0)
                trial = summary["trials"][0]
                self.assertFalse(trial["passed"])
                self.assertIn(expected_err, trial["error"])

    def test_scratch_dir_cleanup_respects_keep_scratch(self) -> None:
        created_scratches: list[pathlib.Path] = []

        def tracking_runner(**kw: Any) -> _FakeAppRunner:
            r = _FakeAppRunner(**kw)
            created_scratches.append(r.scratch)
            return r

        # Default: keep_scratch=False -> cleaned up
        args_clean = agent_eval.parse_args(
            ["--driver", "cmd", "--agent-cmd", f"{sys.executable} -c pass", "--only", "dialog-gated-delete"]
        )
        agent_eval.run_eval(args_clean, runner_factory=tracking_runner)
        self.assertEqual(len(created_scratches), 1)
        self.assertFalse(created_scratches[0].exists())

        # --keep-scratch -> retained
        args_keep = agent_eval.parse_args(
            [
                "--driver",
                "cmd",
                "--agent-cmd",
                f"{sys.executable} -c pass",
                "--only",
                "dialog-gated-delete",
                "--keep-scratch",
            ]
        )
        agent_eval.run_eval(args_keep, runner_factory=tracking_runner)
        self.assertEqual(len(created_scratches), 2)
        self.assertTrue(created_scratches[1].exists())
        shutil.rmtree(created_scratches[1], ignore_errors=True)


class CompareAndCommonTests(unittest.TestCase):
    def test_compare_eval_results_detects_pass_token_and_latency_regressions(self) -> None:
        baseline = {
            "tasks": {
                "t1": {"pass@1": 1.0, "mean_est_total_tokens": 100.0, "mean_latency_ms": 200.0},
                "t2": {"pass@1": 1.0, "mean_est_total_tokens": 100.0, "mean_latency_ms": 200.0},
            }
        }
        ok_curr = {
            "tasks": {
                "t1": {"pass@1": 1.0, "mean_est_total_tokens": 110.0, "mean_latency_ms": 210.0},
                "t2": {"pass@1": 1.0, "mean_est_total_tokens": 90.0, "mean_latency_ms": 190.0},
            }
        }
        passed, rows = agent_eval.compare_eval_results(baseline, ok_curr, regression_pct=20.0)
        self.assertTrue(passed)
        self.assertEqual(len(rows), 2)
        self.assertFalse(any(r["regressed"] for r in rows))

        # Token regression (>20%)
        tok_regr = {
            "tasks": {
                "t1": {"pass@1": 1.0, "mean_est_total_tokens": 150.0, "mean_latency_ms": 200.0},
            }
        }
        passed, rows = agent_eval.compare_eval_results(baseline, tok_regr, regression_pct=20.0)
        self.assertFalse(passed)
        self.assertTrue(rows[0]["regressed"])

        # Pass rate drop
        pass_regr = {
            "tasks": {
                "t1": {"pass@1": 0.5, "mean_est_total_tokens": 100.0, "mean_latency_ms": 200.0},
            }
        }
        passed, rows = agent_eval.compare_eval_results(baseline, pass_regr, regression_pct=20.0)
        self.assertFalse(passed)
        self.assertTrue(rows[0]["regressed"])

        table = agent_eval.format_eval_compare_table(rows, 20.0)
        self.assertIn("REGR>20%", table)

    def test_harness_common_helpers(self) -> None:
        env = {"PATH": "/usr/bin", "http_proxy": "http://127.0.0.1:8888", "HTTPS_PROXY": "http://x"}
        cleaned = _harness_common.clean_proxy_env(env)
        self.assertEqual(cleaned, {"PATH": "/usr/bin"})

        attempts = {"n": 0}

        def _fn() -> int:
            attempts["n"] += 1
            return attempts["n"]

        self.assertEqual(_harness_common.poll_until(_fn, lambda v: v >= 3, timeout=1.0, interval=0.005), 3)
        with self.assertRaises(TimeoutError):
            _harness_common.poll_until(lambda: False, bool, timeout=0.05, interval=0.01, label="never")


if __name__ == "__main__":
    unittest.main()
