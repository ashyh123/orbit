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
            return self._ok("clicked")
        if name == "dialog":
            if args.get("prompt_text") == "DELETE":
                srv.state["deleted"] = True
            return self._ok("handled")
        if name == "script":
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
            self.assertEqual(agg["tasks"], 4)
            self.assertEqual(agg["total_trials"], 8)
            self.assertEqual(agg["passed_trials"], 8)
            self.assertEqual(agg["pass@1"], 1.0)
            self.assertEqual(agg["pass@2"], 1.0)
            self.assertEqual(agg["pass^2"], 1.0)
            self.assertGreater(agg["total_tool_calls"], 0)
            self.assertGreater(agg["total_snapshot_bytes"], 0)

            results_file = out_dir / "results.json"
            self.assertTrue(results_file.exists())
            parsed = json.loads(results_file.read_text(encoding="utf-8"))
            self.assertEqual(parsed["aggregate"]["passed_trials"], 8)

            transcript = out_dir / "transcripts" / "controlled-form-wizard_trial_1.json"
            self.assertTrue(transcript.exists())
            t_data = json.loads(transcript.read_text(encoding="utf-8"))
            self.assertTrue(t_data["passed"])
            self.assertGreater(len(t_data["tool_calls"]), 0)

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


if __name__ == "__main__":
    unittest.main()
