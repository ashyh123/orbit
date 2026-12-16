"""Portable contracts for the native JSONL session. Real windows use --check."""

import base64
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from ui_review import CliError, Review, diff, expose, find, interact, matches, wait_for_condition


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
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name)
        self.client = FakeClient()
        self.ui = Review(self.client, self.out)

    def test_refs_are_scoped_and_filtered_tree_keeps_visible_descendants(self):
        nodes = expose(frame(1), 4)["nodes"]
        self.assertEqual(nodes[0]["children"], ["u4.1", "u4.2"])
        self.assertNotIn("token", nodes[0])
        self.assertNotIn("key", nodes[0])
        self.assertEqual(len(find(nodes, {"role": "Tab", "contains": "win"})), 2)
        target = {"within": {"within": "u4.0", "selected": False}, "name": "Close"}
        self.assertEqual(find(nodes, target), [nodes[4]])
        with self.assertRaisesRegex(ValueError, "stale_ref"):
            find(nodes, "u3.4")
        with self.assertRaisesRegex(ValueError, "one ancestor"):
            find(nodes, {"within": {"role": "Tab"}, "name": "Close"})

    def test_ref_never_rebinds_and_ambiguous_click_never_dispatches(self):
        initial = self.ui.observe()
        self.ui.observe()
        other = Review(FakeClient(), self.out)
        other.observe()
        with self.assertRaisesRegex(ValueError, "stale_ref"):
            other.action("click", {"target": initial["nodes"][1]["ref"]})
        for target in (initial["nodes"][1]["ref"], {"name": "Twin"}, {"typo": "Close"}):
            result = self.ui.request({"op": "ui.click", "target": target})
            self.assertFalse(result["ok"])
            self.assertTrue((self.out / result["screenshot"]).is_file())
        self.assertFalse(self.client.writes)

    def test_one_write_then_read_even_on_stale_backend_guard(self):
        for fail in (False, True):
            self.client.fail = fail
            current = self.ui.observe()
            result = self.ui.request({"op": "click", "target": current["nodes"][4]["ref"]})
            self.assertEqual(result["ok"], not fail)
            self.assertGreater(self.ui.frame["frame"], current["frame"])
            self.assertEqual(self.client.writes[-1], {
                "op": "click", "guard": {"surface": 1, "token": "token-5"},
            })
        self.assertEqual(len(self.client.writes), 2)
        self.assertEqual(self.ui.last_diff, {})

    def test_effect_requires_independent_assertion(self):
        self.ui.observe()
        self.assertTrue(self.ui.request({"op": "click", "target": {"id": "Button-4"}})["ok"])
        result = self.ui.request({"op": "expect", "state": {"tab_count": 1}, "timeout": 0.01})
        self.assertFalse(result["ok"])
        self.assertEqual(len(self.client.writes), 1)
        self.assertIn("断言通过 0/1", (self.out / "report.md").read_text())

    def test_assertions_distinguish_absence_duplicates_and_invalid_selectors(self):
        view = expose(frame(1), 1)
        self.assertTrue(matches(view, {"target": {"name": "Twin"}, "count": 2, "focus": "page"}))
        self.assertTrue(matches(view, {"target": {"name": "X", "within": {"id": "gone"}}, "count": 0}))
        self.assertFalse(matches(view, {"target": {"selected": True}, "count": 2}))
        for invalid in ({}, {"state": {}}, {"count": 2}, {"target": "u1.1"}, {"state": {"bad": None}}):
            with self.assertRaises(ValueError):
                matches(view, invalid)

    def test_diff_distinguishes_overlays_from_changes_on_one_surface(self):
        before, after = frame(1), frame(2)
        self.assertFalse(diff(before, after)["changed"])
        after["nodes"][1]["bounds"][0] = 35
        change = diff(before, after)
        self.assertEqual(change["changed"], ["Tab-2"])
        self.assertEqual(change["changes"][0]["fields"]["bounds"][1][0], 35)
        after.update(surface=2, layer="command_bar")
        change = diff(before, after)
        self.assertEqual(change["added"], change["removed"])
        self.assertEqual(change["layer"], ["browser", "command_bar"])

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
        self.assertIn("断言通过 1/1", report)

    def test_wait_for_states_and_validation(self):
        self.assertEqual(
            wait_for_condition({"id": "address"}, "visible"),
            ({"target": {"id": "address"}}, {"id": "address"}),
        )
        self.assertEqual(
            wait_for_condition({"id": "address"}, "hidden"),
            ({"target": {"id": "address"}, "count": 0}, {"id": "address"}),
        )
        self.assertEqual(
            wait_for_condition({"role": "TextInput"}, "focused"),
            ({"target": {"role": "TextInput", "focused": True}}, {"role": "TextInput", "focused": True}),
        )
        self.assertEqual(
            wait_for_condition({"role": "Button"}, "enabled"),
            ({"target": {"role": "Button", "disabled": False}}, {"role": "Button", "disabled": False}),
        )
        self.assertEqual(
            wait_for_condition({"role": "Button"}, "disabled"),
            ({"target": {"role": "Button", "disabled": True}}, {"role": "Button", "disabled": True}),
        )
        self.assertEqual(
            wait_for_condition({"role": "MenuItem"}, "hit"),
            ({"target": {"role": "MenuItem", "hit": True}}, {"role": "MenuItem", "hit": True}),
        )
        for target, state in (
            ("u1.1", "visible"),
            ({"within": "u1.0", "name": "Close"}, "visible"),
            ({}, "visible"),
            ({"typo": 1}, "visible"),
            ({"id": "x"}, "bogus"),
            ({"id": "x"}, 123),
            ({"id": "x", "focused": False}, "focused"),
            ({"id": "x", "disabled": True}, "enabled"),
            ({"id": "x", "disabled": False}, "disabled"),
            ({"id": "x", "hit": False}, "hit"),
        ):
            with self.assertRaises(ValueError):
                wait_for_condition(target, state)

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

        ui = Review(DynamicClient([node_hidden, node_ready]), self.out)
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

        ui_hide = Review(DynamicClient([node_ready, node_hidden]), self.out)
        r_hide = ui_hide.request({"op": "wait_for", "target": {"id": "input-6"}, "state": "hidden", "timeout": 1})
        self.assertTrue(r_hide["ok"])
        self.assertEqual(r_hide["matches"], [])

    def test_wait_for_timeout_captures_screenshot_and_report_counts_only_expect(self):
        fail = self.ui.request({"op": "wait_for", "target": {"id": "missing"}, "state": "visible", "timeout": 0.01})
        self.assertFalse(fail["ok"])
        self.assertTrue((self.out / fail["screenshot"]).is_file())
        self.assertTrue(self.ui.request({"op": "wait_for", "target": {"id": "Button-4"}, "state": "visible"})["ok"])
        self.assertTrue(self.ui.request({"op": "expect", "state": {"tab_count": 2}})["ok"])
        report = (self.out / "report.md").read_text()
        self.assertIn("断言通过 1/1", report)
        self.assertIn("等待完成", report)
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

        ui = Review(ChangingStateClient([f1, f2, f3, f3]), self.out)
        ui.settle()
        self.assertEqual(ui.client.frame, 4)
        self.assertEqual(ui.frame["state"]["tab_count"], 3)
        self.assertEqual(ui.frame["nodes"][1]["token"], "token-2-updated")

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
        ui = Review(client, self.out)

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
        self.assertIn("Unknown window id", bad["error"])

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
            def __init__(self, exc):
                self.exc = exc

            def call(self, method, params):
                raise self.exc

        for exc in (BrokenPipeError("broken pipe"), ConnectionResetError("reset"), EOFError("eof")):
            with self.subTest(exc=type(exc).__name__):
                ui = Review(DeadClient(exc), self.out)
                res = ui.request({"op": "snapshot"})
                self.assertFalse(res["ok"])
                self.assertEqual(res.get("code"), "disconnected")
                self.assertIn(str(exc), res["error"])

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

        ui = Review(ClosingWindowClient(), self.out)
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

            lock_res = subprocess.run(
                ["cargo", "generate-lockfile", "--offline"],
                cwd=target,
                capture_output=True,
                text=True,
            )
            self.assertEqual(lock_res.returncode, 0, lock_res.stderr)
            self.assertTrue((target / "Cargo.lock").is_file())
