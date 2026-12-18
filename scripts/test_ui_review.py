"""Portable contracts for the native JSONL session. Real windows use --check."""

import base64
import contextlib
import io
import json
import os
from pathlib import Path
import socket
import subprocess
import threading
import tempfile
import unittest
from unittest.mock import patch

from ui_review import CliError, Review, build_pilot, interact, main


def frame(number, surface=1):
    def node(key, role, name, children=(), **props):
        return {"key": key, "id": f"{role}-{key}", "role": role, "name": name,
                "focused": False, "token": f"token-{key}", "children": list(children),
                "bounds": [0, 0, 20, 20], **props}
    return {
        "ready": True, "frame": number, "surface": surface, "window": 1, "layer": "browser",
        "focus": "page", "state": {"tab_count": 2},
        "nodes": [
            node("1", "Window", "", ["2", "3", "clipped"]),
            node("2", "Tab", "Twin", ["4"], selected=True),
            node("3", "Tab", "Twin", ["5"], selected=False),
            node("4", "Button", "Close"), node("5", "Button", "Close"),
        ],
    }


class FakeClient:
    def __init__(self):
        self.frame = 0
        self.writes = []
        self.fail = False

    def call(self, method, params):
        if method != "dev_verify_ui":
            raise AssertionError(method)
        if params["op"] == "observe":
            self.frame += 1
            result = frame(self.frame)
            if params["capture"]:
                result["png"] = base64.b64encode(b"\x89PNG\r\n\x1a\n").decode()
            return result
        self.writes.append(params)
        if self.fail:
            raise CliError("stale_ref", "Control moved")
        return {"frame": self.frame, "dispatched": True}


class ReviewTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = build_pilot()

    def session(self, client):
        # Exercise the same JSONL process and private socket as the Mac launcher.
        directory = tempfile.TemporaryDirectory(dir=Path("/tmp").resolve())
        self.addCleanup(directory.cleanup)
        sock = Path(directory.name) / "cli.sock"
        self.assertLessEqual(len(os.fsencode(sock)), 103)
        listener = socket.socket(socket.AF_UNIX)
        self.addCleanup(listener.close)
        listener.bind(str(sock))
        listener.listen(1)
        listener.settimeout(5)

        def serve():
            conn, _ = listener.accept()
            with conn, conn.makefile("rb") as reader:
                conn.settimeout(10)
                for line in reader:
                    req = json.loads(line)
                    reply = {"id": req["id"]}
                    try:
                        reply["result"] = ({"protocol": 1} if req["method"] == "hello"
                                           else client.call(req["method"], req["params"]))
                    except CliError as exc:
                        reply["error"] = {"code": exc.code, "message": str(exc)}
                    except EOFError:
                        return
                    conn.sendall((json.dumps(reply) + "\n").encode())

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        ui = Review(self.binary, sock, self.out)
        self.addCleanup(ui.__exit__, None, None, None)
        return ui

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name)
        self.client = FakeClient()
        self.ui = self.session(self.client)

    def test_refs_are_scoped_and_filtered_tree_keeps_visible_descendants(self):
        nodes = self.ui.request({"op": "snapshot"})["nodes"]
        self.assertEqual(nodes[0]["children"], [nodes[1]["ref"], nodes[2]["ref"]])
        self.assertNotIn("token", nodes[0])
        self.assertNotIn("key", nodes[0])
        target = {"within": {"within": nodes[0]["ref"], "selected": False}, "name": "Close"}
        self.assertEqual(self.ui.request({"op": "find", "target": target})["matches"], [nodes[4]])
        target = {"within": {"role": "Tab"}, "name": "Close"}
        self.assertFalse(self.ui.request({"op": "find", "target": target})["ok"])
        target = {"role": "Tab", "contains": "win"}
        self.assertEqual(len(self.ui.request({"op": "find", "target": target})["matches"]), 2)

    def test_ref_never_rebinds_and_ambiguous_click_never_dispatches(self):
        initial = self.ui.request({"op": "snapshot"})
        self.ui.request({"op": "snapshot"})
        other = self.session(FakeClient())
        other.request({"op": "snapshot"})
        result = other.request({"op": "click", "target": initial["nodes"][1]["ref"]})
        self.assertEqual(result["code"], "stale_ref")
        for target in (initial["nodes"][1]["ref"], {"name": "Twin"}, {"typo": "Close"}):
            result = self.ui.request({"op": "ui.click", "target": target})
            self.assertFalse(result["ok"])
            self.assertTrue((self.out / result["screenshot"]).is_file())
        self.assertFalse(self.client.writes)

    def test_one_write_then_read_even_on_stale_backend_guard(self):
        for fail in (False, True):
            self.client.fail = fail
            current = self.ui.request({"op": "snapshot"})
            result = self.ui.request({"op": "click", "target": current["nodes"][4]["ref"]})
            self.assertEqual(result["ok"], not fail)
            self.assertGreater(self.client.frame, current["frame"])
            self.assertEqual(self.client.writes[-1], {
                "op": "click", "guard": {"surface": 1, "token": "token-5"},
            })
        self.assertEqual(len(self.client.writes), 2)
        self.assertEqual(result["outcome"], "rejected")

    def test_effect_requires_independent_assertion(self):
        self.ui.request({"op": "snapshot"})
        self.assertTrue(self.ui.request({"op": "click", "target": {"id": "Button-4"}})["ok"])
        result = self.ui.request({"op": "expect", "state": {"tab_count": 1}, "timeout": 0.01})
        self.assertFalse(result["ok"])
        self.assertEqual(len(self.client.writes), 1)
        self.assertIn("assertions passed 0/1", (self.out / "report.md").read_text())

    def test_assertions_distinguish_absence_duplicates_and_invalid_selectors(self):
        def check(**params):
            return self.ui.request({"op": "expect", "timeout": 0.1, **params})
        self.assertTrue(check(target={"name": "Twin"}, count=2, focus="page")["ok"])
        self.assertTrue(check(target={"name": "X", "within": {"id": "gone"}}, count=0)["ok"])
        self.assertFalse(check(target={"selected": True}, count=2)["ok"])
        for invalid in ({}, {"state": {}}, {"count": 2}, {"target": "u1.1"}, {"state": {"bad": None}}):
            self.assertEqual(check(**invalid)["code"], "bad_request")

    def test_watch_is_explicit_and_always_isolated_from_fixture_mode(self):
        with patch("sys.argv", ["ui_review.py", "--watch"]), patch("ui_review.run") as run:
            self.assertEqual(main(), 0)
            options = run.call_args.args[0]
            self.assertTrue(options.watch and options.live and not options.record)
        for flag in ("--check", "--same-title", "--record"):
            with patch("sys.argv", ["ui_review.py", "--watch", flag]), patch("ui_review.run") as run:
                with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                    main()
                run.assert_not_called()

    def test_follow_keeps_jsonl_separate_and_writes_safe_readable_files(self):
        events = [
            {"window": 9, "surface": 9, "kind": "start", "seq": 1,
             "source": "gpui", "t_us": 0, "data": {"layer": "primary"}},
            {"window": 9, "surface": 9, "kind": "input", "seq": 2,
             "source": "platform", "t_us": 25, "data": {"action": "press", "key": "cmd-l"}},
            {"window": 9, "surface": 10, "kind": "change", "seq": 3,
             "source": "gpui", "t_us": 40, "after_input": 2, "data": {"layer": "<script>bad</script>"}},
            {"window": 9, "surface": 9, "kind": "closed", "seq": 4,
             "source": "gpui", "t_us": 45, "data": {}},
        ]
        with tempfile.TemporaryDirectory(dir=Path("/tmp").resolve()) as d:
            sock = Path(d) / "observer.sock"
            self.assertLessEqual(len(os.fsencode(sock)), 103)
            with socket.socket(socket.AF_UNIX) as server:
                server.bind(str(sock))
                server.listen(1)
                server.settimeout(5)
                with subprocess.Popen([self.binary, "--socket", sock, "--follow", "--out", self.out,
                                       "--window", "9"], stdout=subprocess.PIPE, text=True) as proc:
                    try:
                        conn, _ = server.accept()
                        with conn, conn.makefile("rb") as reader:
                            conn.settimeout(5)
                            for i, event in enumerate([None, *events]):
                                req = json.loads(reader.readline())
                                if i:
                                    self.assertEqual(req["params"], {"op": "timeline", "window": 9,
                                                                    "after": i - 1 or None})
                                    result = {"events": [event], "cursor": i, "dropped": 0}
                                else:
                                    self.assertEqual(req["method"], "hello")
                                    result = {"protocol": 1}
                                conn.sendall((json.dumps({"id": req["id"], "result": result}) + "\n").encode())
                        stdout, _ = proc.communicate(timeout=5)
                        self.assertEqual(proc.returncode, 0)
                    finally:
                        if proc.poll() is None:
                            proc.kill()
            self.assertEqual(list(map(json.loads, stdout.splitlines())), events)
            self.assertEqual((self.out / "timeline.jsonl").read_text(), stdout)
            for ext in ("html", "md", "jsonl"):
                self.assertEqual((self.out / f"timeline.{ext}").stat().st_mode & 0o777, 0o600)
            html = (self.out / "timeline.html").read_text()
            self.assertNotIn("<script>bad", html)
            self.assertIn("cmd-l", html)
            self.assertIn("after #2", html)

    def test_live_rejects_fixture_flags_before_starting_a_browser(self):
        for flag in ("--check", "--same-title"):
            with patch("sys.argv", ["ui_review.py", "--live", flag]), patch("ui_review.run") as run:
                with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                    main()
                run.assert_not_called()

    def test_jsonl_recovers_from_bad_requests_and_persists_evidence_on_eof(self):
        stdin = io.StringIO('bad\n[]\n{"op":"resize","width":NaN}\n'
                            '{"op":"ui.note","kind":"friction","text":"按钮不易发现"}\n'
                            '{"op":"ui.expect","state":{"tab_count":2}}\n')
        stdout = io.StringIO()
        with patch("sys.stdin", stdin), contextlib.redirect_stdout(stdout):
            interact(self.ui, [], "OSR")
        responses = [json.loads(line) for line in stdout.getvalue().splitlines()]
        self.assertEqual([r["ok"] for r in responses[:-1]], [True, False, False, False, True, True])
        self.assertEqual(len(json.loads((self.out / "steps.json").read_text())), 3)
        report = Path(responses[-1]["report"]).read_text()
        self.assertIn("按钮不易发现", report)
        self.assertIn("001.png", report)
        self.assertIn("assertions passed 1/1", report)

    def test_wait_for_states_and_validation(self):
        for args in ({"state": "unknown"}, {"target": "u1.1"}, {"target": {}},
                     {"target": {"focused": False}, "state": "focused"},
                     {"target": {"disabled": True}, "state": "enabled"},
                     {"target": {"disabled": False}, "state": "disabled"},
                     {"target": {"hit": False}, "state": "hit"}):
            result = self.ui.request({"op": "wait_for", "target": {"role": "Tab"}, **args})
            self.assertEqual(result["code"], "bad_request")
        for target, state in (
            ({"within": "u1.0", "name": "Close"}, "visible"),
            ({"typo": 1}, "visible"),
            ({"id": "x"}, 123),
        ):
            result = self.ui.request({"op": "wait_for", "target": target, "state": state})
            self.assertEqual(result["code"], "bad_request", (target, state, result))

    def test_wait_for_polls_dynamic_nodes_and_all_states(self):
        class DynamicClient(FakeClient):
            def __init__(self, frames):
                super().__init__()
                self.frames = frames

            def call(self, method, params):
                if params["op"] == "observe":
                    self.frame += 1
                    idx = min(self.frame - 1, len(self.frames) - 1)
                    result = self.frames[idx](self.frame)
                    if params["capture"]:
                        result["png"] = base64.b64encode(b"\x89PNG\r\n\x1a\n").decode()
                    return result
                return super().call(method, params)

        def make_frame(number, extra=()):
            base = frame(number)
            base["nodes"].extend(extra)
            return base

        node_hidden = lambda n: make_frame(n)
        node_ready = lambda n: make_frame(n, [
            {"key": "6", "id": "input-6", "role": "TextInput", "name": "Address",
             "focused": True, "disabled": False, "hit": True, "token": "t6",
             "children": [], "bounds": [0, 0, 100, 24]},
            {"key": "7", "id": "btn-7", "role": "Button", "name": "Submit",
             "focused": False, "disabled": True, "hit": False, "token": "t7",
             "children": [], "bounds": [0, 30, 80, 24]},
        ])

        ui = self.session(DynamicClient([node_hidden, node_ready]))
        res = ui.request({"op": "wait_for", "target": {"id": "input-6"}, "state": "focused", "timeout": 1})
        self.assertTrue(res["ok"])
        self.assertEqual(res["waited"], {"target": {"id": "input-6"}, "state": "focused"})
        self.assertEqual(len(res["matches"]), 1)
        self.assertEqual(res["matches"][0]["id"], "input-6")

        for target, state, expected_id in (
            ({"id": "input-6"}, "visible", "input-6"),
            ({"id": "input-6"}, "enabled", "input-6"),
            ({"id": "btn-7"}, "disabled", "btn-7"),
            ({"id": "input-6"}, "hit", "input-6"),
        ):
            r = ui.request({"op": "wait_for", "target": target, "state": state, "timeout": 1})
            self.assertTrue(r["ok"], (target, state, r))
            self.assertEqual(r["matches"][0]["id"], expected_id)

        ui_hide = self.session(DynamicClient([node_ready, node_hidden]))
        r_hide = ui_hide.request({"op": "wait_for", "target": {"id": "input-6"}, "state": "hidden", "timeout": 1})
        self.assertTrue(r_hide["ok"])
        self.assertEqual(r_hide["matches"], [])

    def test_wait_for_timeout_captures_screenshot_and_report_counts_checks(self):
        fail = self.ui.request({"op": "wait_for", "target": {"id": "missing"}, "state": "visible", "timeout": 0.01})
        self.assertFalse(fail["ok"])
        self.assertTrue((self.out / fail["screenshot"]).is_file())
        self.assertTrue(self.ui.request({"op": "wait_for", "target": {"id": "Button-4"}, "state": "visible"})["ok"])
        self.assertTrue(self.ui.request({"op": "expect", "state": {"tab_count": 2}})["ok"])
        report = (self.out / "report.md").read_text()
        self.assertIn("assertions passed 2/3", report)
        steps = json.loads((self.out / "steps.json").read_text())
        self.assertIn("after", steps[0])
        self.assertIn("after", steps[1])

    def test_settle_waits_for_token_and_state_changes_with_same_bounds(self):
        class ChangingStateClient(FakeClient):
            def __init__(self, frames):
                super().__init__()
                self.frames = frames

            def call(self, method, params):
                if params["op"] == "observe":
                    idx = min(self.frame, len(self.frames) - 1)
                    self.frame += 1
                    return self.frames[idx](self.frame)
                return super().call(method, params)

        def f1(n):
            return frame(n)

        def f2(n):
            res = frame(n)
            res["nodes"][1]["token"] = "token-2-updated"
            return res

        def f3(n):
            res = f2(n)
            res["state"]["tab_count"] = 3
            return res

        client = ChangingStateClient([f1, f2, f3, f3])
        ui = self.session(client)
        result = ui.request({"op": "snapshot"})
        self.assertEqual(client.frame, 5)
        self.assertEqual(result["state"]["tab_count"], 3)
        ui.request({"op": "click", "target": result["nodes"][1]["ref"]})
        self.assertEqual(client.writes[-1]["guard"]["token"], "token-2-updated")

    def test_windows_and_select_window_scope_observe_and_action(self):
        class MultiWindowClient(FakeClient):
            def __init__(self):
                super().__init__()
                self.observes = []
                self.window_list = [
                    {"window": 1, "kind": "browser", "title": "Sedna"},
                    {"window": 2, "kind": "settings", "title": "Settings"},
                ]

            def call(self, method, params):
                if method != "dev_verify_ui":
                    raise AssertionError(method)
                if params["op"] == "list_windows":
                    return {"windows": self.window_list}
                if params["op"] == "observe":
                    self.observes.append(params)
                    self.frame += 1
                    result = frame(self.frame)
                    if "window" in params:
                        result["window"] = params["window"]
                    return result
                return super().call(method, params)

        client = MultiWindowClient()
        ui = self.session(client)

        listed = ui.request({"op": "windows"})
        self.assertTrue(listed["ok"])
        self.assertEqual(len(listed["windows"]), 2)
        self.assertIsNone(listed["selected_window"])

        selected = ui.request({"op": "select_window", "window": 2})
        self.assertTrue(selected["ok"])
        self.assertEqual(selected["selected_window"], 2)
        self.assertEqual(client.observes[-1].get("window"), 2)

        clicked = ui.request({"op": "click", "target": selected["nodes"][4]["ref"]})
        self.assertTrue(clicked["ok"])
        self.assertEqual(client.writes[-1]["window"], 2)

        bad = ui.request({"op": "select_window", "window": 99})
        self.assertFalse(bad["ok"])
        self.assertEqual(bad["code"], "stale_ref")

        bad_bool = ui.request({"op": "select_window", "window": True})
        self.assertFalse(bad_bool["ok"])

        reset = ui.request({"op": "select_window", "window": None})
        self.assertTrue(reset["ok"])
        self.assertIsNone(reset["selected_window"])
        self.assertNotIn("window", client.observes[-1])

        ref_after_reset = reset["nodes"][4]["ref"]
        clicked_after_reset = ui.request({"op": "click", "target": ref_after_reset})
        self.assertTrue(clicked_after_reset["ok"])
        self.assertNotIn("window", client.writes[-1])

    def test_disconnected_error_code_on_broken_transport(self):
        class DeadClient:
            def call(self, method, params):
                raise EOFError()

        ui = self.session(DeadClient())
        res = ui.request({"op": "snapshot"})
        self.assertFalse(res["ok"])
        self.assertEqual(res.get("code"), "disconnected")
        self.assertIsInstance(res.get("error"), str)
        self.assertTrue(res["error"].strip())

        # Also verify abrupt socket reset without a JSON-RPC reply.
        directory = tempfile.TemporaryDirectory(dir=Path("/tmp").resolve())
        self.addCleanup(directory.cleanup)
        sock = Path(directory.name) / "reset.sock"
        listener = socket.socket(socket.AF_UNIX)
        self.addCleanup(listener.close)
        listener.bind(str(sock))
        listener.listen(1)
        listener.settimeout(5)

        def reset_serve():
            conn, _ = listener.accept()
            with conn, conn.makefile("rb") as reader:
                conn.settimeout(10)
                for line in reader:
                    req = json.loads(line)
                    if req["method"] == "hello":
                        reply = {"id": req["id"], "result": {"protocol": 1}}
                        conn.sendall((json.dumps(reply) + "\n").encode())
                    else:
                        conn.shutdown(socket.SHUT_RDWR)
                        return

        thread = threading.Thread(target=reset_serve, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        with Review(self.binary, sock, self.out) as reset_ui:
            reset_res = reset_ui.request({"op": "snapshot"})
        self.assertFalse(reset_res["ok"])
        self.assertEqual(reset_res.get("code"), "disconnected")
        self.assertIsInstance(reset_res.get("error"), str)
        self.assertTrue(reset_res["error"].strip())

    def test_action_closing_pinned_window_unpins_and_falls_back(self):
        class ClosingWindowClient(FakeClient):
            def __init__(self):
                super().__init__()
                self.window_2_open = True

            def call(self, method, params):
                if method != "dev_verify_ui":
                    raise AssertionError(method)
                if params["op"] == "list_windows":
                    windows = [{"window": 1, "kind": "browser", "title": "Main"}]
                    if self.window_2_open:
                        windows.append({"window": 2, "kind": "settings", "title": "Settings"})
                    return {"windows": windows}
                if params["op"] == "observe":
                    req_win = params.get("window")
                    if req_win == 2 and not self.window_2_open:
                        raise CliError("stale_ref", "Requested window is no longer available.")
                    self.frame += 1
                    res = frame(self.frame)
                    res["window"] = req_win or 1
                    res["state"] = {"window_kind": "settings" if req_win == 2 else "browser"}
                    return res
                if params["op"] == "press":
                    self.window_2_open = False
                    self.frame += 1
                    return {"dispatched": True, "frame": self.frame}
                return super().call(method, params)

        ui = self.session(ClosingWindowClient())
        selected = ui.request({"op": "select_window", "window": 2})
        self.assertTrue(selected["ok"])
        self.assertEqual(selected["selected_window"], 2)

        closed = ui.request({"op": "press", "key": "cmd-w"})
        self.assertTrue(closed["ok"])
        self.assertEqual(closed["window_closed"], 2)
        self.assertIsNone(closed["selected_window"])
        self.assertEqual(closed["state"]["window_kind"], "browser")


class ExportGpuiPilotTests(unittest.TestCase):
    REPO_ROOT = Path(__file__).resolve().parent.parent
    SCRIPT = REPO_ROOT / "scripts" / "export_gpui_pilot.sh"

    def test_export_rejects_nonempty_dir_symlink_and_file_without_overwrite(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Non-empty directory with sentinel + target/sentinel
            nonempty = root / "nonempty"
            (nonempty / "target").mkdir(parents=True)
            (nonempty / "keep.txt").write_text("sentinel", encoding="utf-8")
            (nonempty / "target" / "keep.bin").write_text("target-sentinel", encoding="utf-8")
            res = subprocess.run(
                ["bash", str(self.SCRIPT), str(nonempty)],
                cwd=self.REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertEqual((nonempty / "keep.txt").read_text(encoding="utf-8"), "sentinel")
            self.assertEqual((nonempty / "target" / "keep.bin").read_text(encoding="utf-8"), "target-sentinel")

            # 2. Symlink target
            real_dir = root / "real_dir"
            real_dir.mkdir()
            (real_dir / "keep.txt").write_text("real-sentinel", encoding="utf-8")
            sym = root / "sym_dir"
            os.symlink(real_dir, sym)
            res_sym = subprocess.run(
                ["bash", str(self.SCRIPT), str(sym)],
                cwd=self.REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_sym.returncode, 0)
            self.assertEqual((real_dir / "keep.txt").read_text(encoding="utf-8"), "real-sentinel")

            # 3. Regular file target
            reg_file = root / "regular.txt"
            reg_file.write_text("file-sentinel", encoding="utf-8")
            res_file = subprocess.run(
                ["bash", str(self.SCRIPT), str(reg_file)],
                cwd=self.REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(res_file.returncode, 0)
            self.assertEqual(reg_file.read_text(encoding="utf-8"), "file-sentinel")

    def test_export_with_gpui_path_supports_offline_lockfile(self):
        gpui_dir = self.REPO_ROOT / "vendor" / "zed" / "crates" / "gpui"
        if not (gpui_dir / "Cargo.toml").is_file():
            self.skipTest("vendor/zed/crates/gpui not present")

        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "exported-pilot"
            res = subprocess.run(
                ["bash", str(self.SCRIPT), "--gpui-path", str(gpui_dir), str(target)],
                cwd=self.REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            cargo_toml = (target / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn(f'path = "{gpui_dir.resolve()}"', cargo_toml)
            self.assertNotIn('git = "https://github.com/zed-industries/zed"', cargo_toml)
            self.assertTrue((target / "patches" / "gpui-ui-review.patch").is_file())
            self.assertTrue((target / "patches" / "gpui-ui-timeline.patch").is_file())

            lock_res = subprocess.run(
                ["cargo", "generate-lockfile", "--offline"],
                cwd=target,
                capture_output=True,
                text=True,
            )
            self.assertEqual(lock_res.returncode, 0, lock_res.stderr)
            self.assertTrue((target / "Cargo.lock").is_file())
