#!/usr/bin/env python3
"""Unit tests for `scripts/agent_fixtures.py` and `scripts/agent_harness.py`.

Auto-discovered by `just test` (`python3 -m unittest discover -s scripts -p 'test_*.py'`).
"""

from __future__ import annotations

import argparse
import contextlib
import datetime
import http.server
import io
import json
import os
import pathlib
import re
import shutil
import stat
import struct
import sys
import tempfile
import unittest
from unittest import mock
import urllib.request
import zlib

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from agent_fixtures import FixtureServer  # noqa: E402
from agent_harness_pkg import checks as harness_checks  # noqa: E402
from agent_harness_pkg import verify as harness_verify  # noqa: E402
from agent_harness import (  # noqa: E402
    HarnessError,
    McpClient,
    OrbitAppRunner,
    analyze_jpeg_header,
    analyze_png_rgb,
    compare_benchmarks,
    default_seed_files,
    find_ref,
    format_compare_table,
    parse_args,
    parse_suite_selection,
    parse_tab_id,
    percentile,
    summarize_samples,
)


class FixtureServerTests(unittest.TestCase):
    def test_all_routes_and_cross_origin_oopif(self) -> None:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with FixtureServer() as srv:
            self.assertNotEqual(srv.port, srv.cross_origin_port)

            routes = {
                "/basic": "Submit Form",
                "/page2": "Page 2 Destination",
                "/spa": "Load Async",
                "/toctou": "Real Target",
                "/secrets": "s3cr3t-pass",
                "/long": "Bottom Action",
                "/large": "Large DOM Stress Page",
                "/iframe-inner": "Same Origin Iframe",
                "/iframe-shadow": f"http://127.0.0.1:{srv.cross_origin_port}/oopif-inner",
                "/traps": "Trigger Alert",
                "/tamper": "Survive Tamper",
                "/stealth": "Stealth Integrity Fixture",
                "/visual-red": "VISUAL_RED",
                "/visual-blue": "VISUAL_BLUE",
                "/cache-mutate": "Mutate DOM",
            }
            for route, marker in routes.items():
                with opener.open(srv.url(route), timeout=5) as resp:
                    self.assertEqual(resp.status, 200, route)
                    text = resp.read().decode("utf-8")
                    self.assertIn(marker, text, route)

            # Verify /cookie and /api/cookie routes
            with opener.open(srv.url("/cookie"), timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                self.assertIn("COOKIE_VAL=NONE", resp.read().decode("utf-8"))

            with opener.open(srv.url("/cookie?set=alpha123"), timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                set_cookie = resp.headers.get("Set-Cookie", "")
                self.assertIn("orbit_verify=alpha123", set_cookie)
                self.assertIn("COOKIE_VAL=alpha123", resp.read().decode("utf-8"))

            req_cookie = urllib.request.Request(
                srv.url("/cookie"), headers={"Cookie": "other=1; orbit_verify=beta456"}
            )
            with opener.open(req_cookie, timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                self.assertIn("COOKIE_VAL=beta456", resp.read().decode("utf-8"))

            req_api_cookie = urllib.request.Request(
                srv.url("/api/cookie"), headers={"Cookie": "orbit_verify=beta456"}
            )
            with opener.open(req_api_cookie, timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                self.assertEqual(json.loads(resp.read().decode("utf-8")), {"cookie": "beta456"})

            with opener.open(srv.url("/api/cookie"), timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                self.assertEqual(json.loads(resp.read().decode("utf-8")), {"cookie": None})

            # Verify /large has 2,500+ deterministic elements (500 cards x 5 elements)
            with opener.open(srv.url("/large"), timeout=5) as resp:
                large_html = resp.read().decode("utf-8")
                self.assertEqual(large_html.count("class='card'"), 500)

            # Verify /api/data.json
            with opener.open(srv.url("/api/data.json"), timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                data = json.loads(resp.read().decode("utf-8"))
                self.assertTrue(data["ok"])
                self.assertEqual(data["source"], "orbit-fixture")

            # Verify cross-origin OOPIF route
            with opener.open(srv.cross_origin_url("/oopif-inner"), timeout=5) as resp:
                self.assertEqual(resp.status, 200)
                self.assertIn("Cross Origin OOPIF", resp.read().decode("utf-8"))

    def test_start_cleans_up_on_partial_bind_failure(self) -> None:
        real_server_cls = http.server.ThreadingHTTPServer
        created: list[http.server.ThreadingHTTPServer] = []

        def flaky_server(*args, **kwargs):
            if not created:
                srv = real_server_cls(*args, **kwargs)
                created.append(srv)
                return srv
            raise OSError("simulated primary bind failure")

        fixture = FixtureServer()
        with mock.patch("http.server.ThreadingHTTPServer", side_effect=flaky_server):
            with self.assertRaises(OSError):
                fixture.start()
        self.assertEqual(len(created), 1)
        # Socket should have been closed cleanly without hanging in shutdown().
        self.assertEqual(created[0].socket.fileno(), -1)
        self.assertIsNone(fixture._primary)
        self.assertIsNone(fixture._secondary)


class McpClientTests(unittest.TestCase):
    def test_newline_jsonrpc_roundtrip_and_error(self) -> None:
        mock_server = (
            "import sys, json\n"
            "for line in sys.stdin:\n"
            "    req = json.loads(line)\n"
            "    m = req['method']\n"
            "    if m == 'initialize':\n"
            "        res = {'protocolVersion': '2025-11-25', 'serverInfo': {'name': 'mock'}}\n"
            "        out = {'jsonrpc': '2.0', 'id': req['id'], 'result': res}\n"
            "    elif m == 'tools/list':\n"
            "        out = {'jsonrpc': '2.0', 'id': req['id'], 'result': {'tools': [{'name': 'ping'}]}}\n"
            "    elif m == 'tools/call' and req['params']['name'] == 'ok':\n"
            "        out = {'jsonrpc': '2.0', 'id': req['id'], 'result': {'content': [{'type': 'text', 'text': 'pong'}]}}\n"
            "    else:\n"
            "        out = {'jsonrpc': '2.0', 'id': req['id'], 'error': {'code': -32601, 'message': 'no such tool'}}\n"
            "    sys.stdout.write(json.dumps(out) + '\\n')\n"
            "    sys.stdout.flush()\n"
        )
        with McpClient([sys.executable, "-c", mock_server]) as client:
            init = client.initialize()
            self.assertEqual(init["serverInfo"]["name"], "mock")
            tools = client.list_tools()
            self.assertEqual([t["name"] for t in tools], ["ping"])

            ok_res, ms, raw_bytes = client.call_tool("ok", {"x": 1})
            self.assertFalse(ok_res.get("isError", False))
            self.assertGreaterEqual(ms, 0.0)
            self.assertGreater(raw_bytes, 0)

            err_res, _, _ = client.call_tool("missing")
            self.assertTrue(err_res.get("isError"))
            self.assertEqual(err_res["rpcError"]["code"], -32601)

    def test_close_joins_threads_and_captures_stderr(self) -> None:
        noisy_server = (
            "import sys\n"
            "sys.stderr.write('hello stderr\\n')\n"
            "sys.stderr.flush()\n"
            "sys.stdin.read()\n"
        )
        client = McpClient([sys.executable, "-c", noisy_server]).start()
        client.close()
        # Second close must be idempotent and threads must be cleared.
        client.close()
        self.assertIsNone(client._reader_thread)
        self.assertIsNone(client._stderr_thread)
        self.assertIn("hello stderr", client.stderr_text())
        with self.assertRaises(HarnessError):
            client.request("ping")

    def test_premature_exit_raises_harness_error(self) -> None:
        crashing_server = (
            "import sys\n"
            "sys.stdin.readline()\n"
            "sys.stderr.write('boom on stderr\\n')\n"
            "sys.stderr.flush()\n"
            "sys.exit(1)\n"
        )
        with McpClient([sys.executable, "-c", crashing_server]) as client:
            with self.assertRaises(HarnessError) as ctx:
                client.request("tools/list", {}, timeout=5.0)
            self.assertIn("exited before answering", str(ctx.exception))

    def test_request_timeout_raises_timeout_error(self) -> None:
        silent_server = "import sys, time\nsys.stdin.readline()\ntime.sleep(5)\n"
        with McpClient([sys.executable, "-c", silent_server]) as client:
            with self.assertRaises(TimeoutError):
                client.request("tools/list", {}, timeout=0.1)


class OrbitAppRunnerTests(unittest.TestCase):
    def _make_dummy_bundle(self, root: pathlib.Path, browser_script: str) -> pathlib.Path:
        bundle = root / "dummy.app"
        macos = bundle / "Contents/MacOS"
        macos.mkdir(parents=True)
        browser = macos / "orbit-browser"
        browser.write_text(browser_script, encoding="utf-8")
        browser.chmod(browser.stat().st_mode | stat.S_IXUSR)
        cli = macos / "orbit"
        cli.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        cli.chmod(cli.stat().st_mode | stat.S_IXUSR)
        return bundle

    def test_startup_failure_cleans_up_log_and_scratch(self) -> None:
        tmp = pathlib.Path(tempfile.mkdtemp(prefix="orbit-runner-test-"))
        try:
            bundle = self._make_dummy_bundle(tmp, "#!/bin/sh\necho 'failing fast'\nexit 7\n")
            out_dir = tmp / "out"
            runner = OrbitAppRunner(bundle, out_dir)
            # log_file must NOT be opened in __init__
            self.assertIsNone(runner.log_file)
            # CLI socket must be configured beside agent socket and <= 103 bytes
            self.assertEqual(runner.cli_sock_path, runner.sock_dir / "cli.sock")
            self.assertLessEqual(len(str(runner.cli_sock_path).encode("utf-8")), 103)
            self.assertEqual(runner.env["ORBIT_DEV_CLI_SOCKET"], str(runner.cli_sock_path))
            self.assertEqual(runner.cli_env()["ORBIT_DEV_CLI_SOCKET"], str(runner.cli_sock_path))

            scratch_path = runner.scratch
            self.assertTrue(scratch_path.exists())

            with self.assertRaises(HarnessError) as ctx:
                runner.start(timeout=5.0)
            self.assertIn("exited prematurely with code 7", str(ctx.exception))
            self.assertIsNone(runner.proc)
            self.assertIsNone(runner.log_file)
            self.assertFalse(scratch_path.exists())
            self.assertIn("failing fast", (out_dir / "app.log").read_text(encoding="utf-8"))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_startup_timeout_kills_process_and_cleans_scratch(self) -> None:
        tmp = pathlib.Path(tempfile.mkdtemp(prefix="orbit-runner-timeout-"))
        try:
            bundle = self._make_dummy_bundle(tmp, "#!/bin/sh\nsleep 30\n")
            out_dir = tmp / "out"
            runner = OrbitAppRunner(bundle, out_dir)
            scratch_path = runner.scratch

            with self.assertRaises(HarnessError) as ctx:
                runner.start(timeout=0.2)
            self.assertIn("Timed out waiting", str(ctx.exception))
            self.assertIsNone(runner.proc)
            self.assertIsNone(runner.log_file)
            self.assertFalse(scratch_path.exists())
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class StatsAndCompareTests(unittest.TestCase):
    def test_percentile_and_summary(self) -> None:
        self.assertEqual(percentile([10.0, 20.0, 30.0, 40.0, 50.0], 50), 30.0)
        summary = summarize_samples([10.0, 20.0, 30.0], [400, 800, 1200])
        self.assertEqual(summary["runs"], 3)
        self.assertEqual(summary["p50_ms"], 20.0)
        self.assertEqual(summary["payload_bytes_p50"], 800)
        self.assertEqual(summary["est_tokens_p50"], 200)

    def test_compare_regression_gate(self) -> None:
        baseline = {
            "metrics": {
                "snapshot_basic": {"p50_ms": 100.0, "payload_bytes_p50": 1000},
                "click_only": {"p50_ms": 500.0},
            }
        }
        faster = {
            "metrics": {
                "snapshot_basic": {"p50_ms": 50.0, "payload_bytes_p50": 400},
                "click_only": {"p50_ms": 40.0},
            }
        }
        passed, rows = compare_benchmarks(baseline, faster, regression_pct=20.0)
        self.assertTrue(passed)
        by_name = {r["metric"]: r for r in rows}
        self.assertEqual(by_name["snapshot_basic"]["speedup"], 2.0)
        self.assertEqual(by_name["snapshot_basic"]["bytes_delta_pct"], -60.0)
        table = format_compare_table(rows, regression_pct=20.0)
        self.assertIn("snapshot_basic", table)

        slower = {
            "metrics": {
                "snapshot_basic": {"p50_ms": 135.0, "payload_bytes_p50": 1000},
                "click_only": {"p50_ms": 500.0},
            }
        }
        passed_slow, rows_slow = compare_benchmarks(baseline, slower, regression_pct=20.0)
        self.assertFalse(passed_slow)
        self.assertTrue(any(r["metric"] == "snapshot_basic" and r["regressed"] for r in rows_slow))

    def test_snapshot_and_tab_parsers(self) -> None:
        snap = (
            '- textbox "Name" [ref=e1]\n'
            '- combobox "Role" [expanded=false, ref=e3]: Viewer\n'
            '- button "Submit Form" [ref=e4]\n'
        )
        self.assertEqual(find_ref(snap, "Role", role="combobox"), "e3")
        self.assertEqual(find_ref(snap, "Submit Form", role="button"), "e4")
        self.assertEqual(parse_tab_id("Opened t12 (Orbit Basic Fixture)"), "t12")
        self.assertEqual(parse_tab_id("w2-t14"), "w2-t14")


def _make_png(
    width: int,
    height: int,
    pixel_fn,
    color_type: int = 2,
    filter_type: int = 0,
) -> bytes:
    """Synthesize a valid PNG (RGB or RGBA) with the requested filter type (0-4)."""
    bpp = 3 if color_type == 2 else 4
    stride = width * bpp

    def _chunk(ctype: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(ctype + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + ctype + data + struct.pack(">I", crc)

    def _paeth(a: int, b: int, c: int) -> int:
        p = a + b - c
        pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
        if pa <= pb and pa <= pc:
            return a
        if pb <= pc:
            return b
        return c

    raw_rows = bytearray()
    prev = bytearray(stride)
    for y in range(height):
        cur = bytearray(stride)
        for x in range(width):
            px = pixel_fn(x, y)
            idx = x * bpp
            cur[idx : idx + bpp] = bytes(px[:bpp])
        raw_rows.append(filter_type)
        if filter_type == 0:
            raw_rows.extend(cur)
        elif filter_type == 1:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                raw_rows.append((cur[i] - a) & 0xFF)
        elif filter_type == 2:
            for i in range(stride):
                raw_rows.append((cur[i] - prev[i]) & 0xFF)
        elif filter_type == 3:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                b = prev[i]
                raw_rows.append((cur[i] - ((a + b) >> 1)) & 0xFF)
        elif filter_type == 4:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                raw_rows.append((cur[i] - _paeth(a, b, c)) & 0xFF)
        prev = cur

    ihdr = struct.pack(">IIBBBBB", width, height, 8, color_type, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _chunk(b"IHDR", ihdr)
        + _chunk(b"IDAT", zlib.compress(bytes(raw_rows)))
        + _chunk(b"IEND", b"")
    )


class VerifyHelpersTests(unittest.TestCase):
    def test_analyze_png_rgb_red_blue_black_and_filters(self) -> None:
        # Solid black -> is_blank True, variance == 0
        black_png = _make_png(16, 12, lambda x, y: (0, 0, 0), color_type=2, filter_type=0)
        black = analyze_png_rgb(black_png)
        self.assertEqual((black["width"], black["height"]), (16, 12))
        self.assertTrue(black["is_blank"])
        self.assertEqual(black["variance"], 0.0)
        self.assertEqual((black["mean_r"], black["mean_g"], black["mean_b"]), (0.0, 0.0, 0.0))

        # Predominantly red with white center box -> non-blank, mean_r >> mean_b
        red_png = _make_png(
            20,
            20,
            lambda x, y: (255, 255, 255, 255) if 6 <= x < 14 and 6 <= y < 14 else (217, 38, 38, 255),
            color_type=6,
            filter_type=4,
        )
        red = analyze_png_rgb(red_png)
        self.assertEqual((red["width"], red["height"]), (20, 20))
        self.assertFalse(red["is_blank"])
        self.assertGreater(red["mean_r"], red["mean_b"] + 100.0)

        # Predominantly blue with yellow center box across all filter types 0-4
        for filt in range(5):
            blue_png = _make_png(
                16,
                16,
                lambda x, y: (250, 204, 21) if 5 <= x < 11 and 5 <= y < 11 else (29, 78, 216),
                color_type=2,
                filter_type=filt,
            )
            blue = analyze_png_rgb(blue_png)
            self.assertFalse(blue["is_blank"], f"filter {filt}")
            self.assertGreater(blue["mean_b"], blue["mean_r"] + 80.0, f"filter {filt}")

    def test_analyze_jpeg_header_sof0_sof2_and_invalid(self) -> None:
        # Minimal valid JPEG with APP0 + SOF0 (640x400) + EOI
        app0 = b"\xff\xe0" + struct.pack(">H", 16) + (b"\x00" * 14)
        sof0_body = struct.pack(">BHHB", 8, 400, 640, 3) + (b"\x00" * 9)
        sof0 = b"\xff\xc0" + struct.pack(">H", len(sof0_body) + 2) + sof0_body
        jpg_baseline = b"\xff\xd8" + app0 + sof0 + b"\xff\xd9"
        info0 = analyze_jpeg_header(jpg_baseline)
        self.assertEqual(info0["width"], 640)
        self.assertEqual(info0["height"], 400)
        self.assertAlmostEqual(info0["aspect"], 1.6, places=4)
        self.assertEqual(info0["bytes"], len(jpg_baseline))

        # Progressive SOF2 (1280x720)
        sof2_body = struct.pack(">BHHB", 8, 720, 1280, 3) + (b"\x00" * 9)
        sof2 = b"\xff\xc2" + struct.pack(">H", len(sof2_body) + 2) + sof2_body
        jpg_prog = b"\xff\xd8" + sof2 + b"\xff\xd9"
        info2 = analyze_jpeg_header(jpg_prog)
        self.assertEqual((info2["width"], info2["height"]), (1280, 720))

        with self.assertRaises(ValueError):
            analyze_jpeg_header(b"\x00\x00not-a-jpeg")

    def test_verify_cli_parsing_and_seed_files(self) -> None:
        args = parse_args(
            [
                "--mode",
                "verify",
                "--profile",
                "full",
                "--live",
                "--suite",
                "agent,defect",
                "--max-rss-growth-mb",
                "225.5",
                "--out",
                "/tmp/verify.json",
            ]
        )
        self.assertEqual(args.mode, "verify")
        self.assertEqual(args.profile, "full")
        self.assertTrue(args.live)
        self.assertEqual(args.suite, "agent,defect")
        self.assertEqual(args.max_rss_growth_mb, 225.5)
        self.assertEqual(parse_suite_selection(args.suite), ["agent", "defect"])
        self.assertEqual(parse_suite_selection(None), ["agent", "space", "defect"])
        with self.assertRaises(HarnessError):
            parse_suite_selection("unknown-suite")

        seeds = default_seed_files()
        ui_prefs = json.loads(seeds["ui-preferences.json"])
        access = json.loads(seeds["agent-access.json"])
        self.assertEqual(len(ui_prefs["spaces"]), 4)
        self.assertEqual(access["spaces"]["1"], "allowed")
        self.assertEqual(access["spaces"]["2"], "allowed")
        self.assertEqual(access["spaces"]["3"], "none")
        self.assertEqual(access["spaces"]["4"], "ask")


class McpToolParityTests(unittest.TestCase):
    def test_expected_tools_match_rust_tools_rs(self) -> None:
        tools_rs = SCRIPTS_DIR.parent / "crates/orbit-agent/src/tools.rs"
        source = tools_rs.read_text(encoding="utf-8")
        rust_tools = set(re.findall(r'Tool\s*\{\s*name:\s*"([^"]+)"', source))
        self.assertTrue(rust_tools, "Failed to parse any Tool entries from tools.rs")
        self.assertEqual(harness_checks.EXPECTED_V0_TOOLS, rust_tools)
        self.assertEqual(harness_verify.EXPECTED_TOOLS, rust_tools)


class _DummyMcp:
    def __enter__(self) -> "_DummyMcp":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        return None

    def initialize(self, client_name: str = "dummy") -> dict:
        return {}

    def call_tool(self, name: str, args: dict | None = None) -> tuple[dict, float, int]:
        return ({"content": [{"type": "text", "text": "ok"}]}, 1.0, 2)


class _DummyApp:
    def __init__(self, bundle, out_dir, **kwargs) -> None:
        self.out_dir = out_dir
        self.cli_sock_path = pathlib.Path(out_dir) / "cli.sock"
        self.cli = pathlib.Path("/usr/bin/true")
        self.proc = None

    def __enter__(self) -> "_DummyApp":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        return None

    def mcp_client(self) -> _DummyMcp:
        return _DummyMcp()


class _DummyFixtureServer:
    def __enter__(self) -> "_DummyFixtureServer":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        return None


class _DummyCliClient:
    def __init__(self, sock_path, *, dev_verify: bool = True) -> None:
        self._dev_verify = dev_verify

    def __enter__(self) -> "_DummyCliClient":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        return None

    def hello(self) -> dict:
        return {}

    def supports_dev_verify(self) -> bool:
        return self._dev_verify

    def call(self, method: str, params: dict | None = None) -> dict:
        return {"pid": 12345}


class HarnessTempdirAndReportTests(unittest.TestCase):
    def _make_test_args(
        self,
        *,
        out: str | None = None,
        keep_scratch: bool = False,
        only: list[str] | None = None,
        skip: list[str] | None = None,
    ) -> argparse.Namespace:
        return argparse.Namespace(
            list=False,
            only=only,
            skip=skip,
            out=out,
            bundle=pathlib.Path("/tmp/fake.app"),
            keep_scratch=keep_scratch,
            verbose=False,
        )

    def _make_verify_args(
        self,
        *,
        out: str | None = None,
        keep_scratch: bool = False,
    ) -> argparse.Namespace:
        return argparse.Namespace(
            list=False,
            suite="agent",
            only=None,
            skip=None,
            profile="quick",
            live=False,
            max_rss_growth_mb=150.0,
            verbose=False,
            bundle=pathlib.Path("/tmp/fake.app"),
            keep_scratch=keep_scratch,
            out=out,
            compare=None,
            regression_pct=20.0,
        )

    def test_run_tests_cleans_tempdir_on_pass(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        checks = [("dummy-pass", lambda app, mcp, srv: None)]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_checks, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_checks, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_checks, "ALL_CHECKS", checks),
                mock.patch.object(harness_checks.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_checks.run_tests(self._make_test_args())

            self.assertEqual(rc, 0)
            self.assertEqual(len(created), 1)
            self.assertFalse(created[0].exists())
            self.assertIn("(logs cleaned up)", buf.getvalue())
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)

    def test_run_tests_preserves_tempdir_and_writes_results_on_failure(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        def failing_check(app, mcp, srv) -> None:
            raise RuntimeError("simulated check failure")

        checks = [("dummy-fail", failing_check)]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_checks, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_checks, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_checks, "ALL_CHECKS", checks),
                mock.patch.object(harness_checks.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_checks.run_tests(self._make_test_args())

            self.assertEqual(rc, 1)
            self.assertEqual(len(created), 1)
            self.assertTrue(created[0].exists())
            self.assertIn(f"(logs: {created[0]})", buf.getvalue())
            report_path = created[0] / "results.json"
            self.assertTrue(report_path.exists())
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["mode"], "test")
            self.assertEqual(report["summary"], {"ok": 0, "FAIL": 1, "skip": 0})
            self.assertEqual(len(report["checks"]), 1)
            self.assertEqual(report["checks"][0]["name"], "dummy-fail")
            self.assertEqual(report["checks"][0]["status"], "FAIL")
            self.assertEqual(report["checks"][0]["detail"], "simulated check failure")
            datetime.datetime.fromisoformat(report["timestamp"])
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)

    def test_run_tests_preserves_tempdir_on_harness_error(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        class _ExplodingApp(_DummyApp):
            def __enter__(self) -> "_ExplodingApp":
                raise HarnessError("boom")

        err_buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_checks, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_checks, "OrbitAppRunner", _ExplodingApp),
                mock.patch.object(harness_checks.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stderr(err_buf),
            ):
                rc = harness_checks.run_tests(self._make_test_args())

            self.assertEqual(rc, 2)
            self.assertEqual(len(created), 1)
            self.assertTrue(created[0].exists())
            self.assertFalse((created[0] / "results.json").exists())
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)

    def test_run_tests_preserves_tempdir_when_keep_scratch(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        checks = [("dummy-pass", lambda app, mcp, srv: None)]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_checks, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_checks, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_checks, "ALL_CHECKS", checks),
                mock.patch.object(harness_checks.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_checks.run_tests(self._make_test_args(keep_scratch=True))

            self.assertEqual(rc, 0)
            self.assertEqual(len(created), 1)
            self.assertTrue(created[0].exists())
            self.assertTrue((created[0] / "results.json").exists())
            self.assertIn(f"(logs: {created[0]})", buf.getvalue())
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)

    def test_run_tests_writes_results_json_to_explicit_out_dir(self) -> None:
        tmp = pathlib.Path(tempfile.mkdtemp(prefix="orbit-test-out-"))
        out_dir = tmp / "nested" / "out"
        checks = [
            ("pass-check", lambda app, mcp, srv: None),
            ("skip-check", lambda app, mcp, srv: None),
        ]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_checks, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_checks, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_checks, "ALL_CHECKS", checks),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_checks.run_tests(
                    self._make_test_args(out=str(out_dir), skip=["skip-check"])
                )

            self.assertEqual(rc, 0)
            self.assertTrue(out_dir.exists())
            report_path = out_dir / "results.json"
            self.assertTrue(report_path.exists())
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["mode"], "test")
            self.assertEqual(report["summary"], {"ok": 1, "FAIL": 0, "skip": 1})
            self.assertEqual([c["name"] for c in report["checks"]], ["pass-check", "skip-check"])
            self.assertEqual([c["status"] for c in report["checks"]], ["ok", "skip"])
            datetime.datetime.fromisoformat(report["timestamp"])
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_run_verify_cleans_tempdir_on_pass_and_writes_out_report(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp
        report_tmp = pathlib.Path(tempfile.mkdtemp(prefix="orbit-verify-report-"))
        out_file = report_tmp / "sub" / "verify.json"

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        passing_results = [
            {"suite": "agent", "name": "ok-check", "status": harness_verify.OK, "elapsed_ms": 1.2, "detail": ""}
        ]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_verify, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_verify, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_verify, "CliClient", _DummyCliClient),
                mock.patch.object(harness_verify, "_run_selected_checks", return_value=passing_results),
                mock.patch.object(harness_verify.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_verify.run_verify(self._make_verify_args(out=str(out_file)))

            self.assertEqual(rc, 0)
            self.assertEqual(len(created), 1)
            self.assertFalse(created[0].exists())
            self.assertIn("(logs cleaned up)", buf.getvalue())
            self.assertTrue(out_file.exists())
            report = json.loads(out_file.read_text(encoding="utf-8"))
            self.assertEqual(report["mode"], "verify")
            self.assertEqual(report["summary"], {"ok": 1, "FAIL": 0, "skip": 0})
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)
            shutil.rmtree(report_tmp, ignore_errors=True)

    def test_run_verify_preserves_tempdir_on_failure(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        failing_results = [
            {
                "suite": "agent",
                "name": "bad-check",
                "status": harness_verify.FAILED,
                "elapsed_ms": 2.5,
                "detail": "boom",
            }
        ]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_verify, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_verify, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_verify, "CliClient", _DummyCliClient),
                mock.patch.object(harness_verify, "_run_selected_checks", return_value=failing_results),
                mock.patch.object(harness_verify.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_verify.run_verify(self._make_verify_args())

            self.assertEqual(rc, 1)
            self.assertEqual(len(created), 1)
            self.assertTrue(created[0].exists())
            self.assertIn(f"(logs: {created[0]})", buf.getvalue())
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)

    def test_run_verify_preserves_tempdir_on_harness_error(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        err_buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_verify, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_verify, "OrbitAppRunner", _DummyApp),
                mock.patch.object(
                    harness_verify,
                    "CliClient",
                    lambda sock: _DummyCliClient(sock, dev_verify=False),
                ),
                mock.patch.object(harness_verify.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stderr(err_buf),
            ):
                rc = harness_verify.run_verify(self._make_verify_args())

            self.assertEqual(rc, 2)
            self.assertEqual(len(created), 1)
            self.assertTrue(created[0].exists())
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)

    def test_run_verify_preserves_tempdir_when_keep_scratch(self) -> None:
        created: list[pathlib.Path] = []
        real_mkdtemp = tempfile.mkdtemp

        def tracking_mkdtemp(*args, **kwargs) -> str:
            path = real_mkdtemp(*args, **kwargs)
            created.append(pathlib.Path(path))
            return path

        passing_results = [
            {"suite": "agent", "name": "ok-check", "status": harness_verify.OK, "elapsed_ms": 1.0, "detail": ""}
        ]
        buf = io.StringIO()
        try:
            with (
                mock.patch.object(harness_verify, "FixtureServer", _DummyFixtureServer),
                mock.patch.object(harness_verify, "OrbitAppRunner", _DummyApp),
                mock.patch.object(harness_verify, "CliClient", _DummyCliClient),
                mock.patch.object(harness_verify, "_run_selected_checks", return_value=passing_results),
                mock.patch.object(harness_verify.tempfile, "mkdtemp", side_effect=tracking_mkdtemp),
                contextlib.redirect_stdout(buf),
            ):
                rc = harness_verify.run_verify(self._make_verify_args(keep_scratch=True))

            self.assertEqual(rc, 0)
            self.assertEqual(len(created), 1)
            self.assertTrue(created[0].exists())
            self.assertIn(f"(logs: {created[0]})", buf.getvalue())
        finally:
            for d in created:
                shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
