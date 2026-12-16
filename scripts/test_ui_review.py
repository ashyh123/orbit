"""Portable contracts for the native JSONL session. Real windows use --check."""

import base64
import contextlib
import io
import json
from pathlib import Path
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
