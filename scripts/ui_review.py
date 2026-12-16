#!/usr/bin/env python3
"""Element-level Sedna UI review. JSONL in/out, no model or desktop access."""

from __future__ import annotations

import argparse
import base64
import datetime
import json
from pathlib import Path
import secrets
import signal
import sys
import time

from _harness_common import poll_until, screen_is_locked
from agent_fixtures import FixtureServer
from agent_harness_pkg import (
    DEFAULT_BUNDLE, ROOT, CliClient, CliError, HarnessError, OrbitAppRunner, default_seed_files,
)

ACTIONS = {"hover", "click", "type", "press", "drag", "resize", "scroll"}
WAIT_STATES = {"visible", "hidden", "focused", "enabled", "disabled", "hit"}
FILTERS = {"id", "role", "name", "selected", "focused", "disabled", "expanded",
           "value", "toggled", "clickable", "hit", "within", "contains", "bounds"}


def dump(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def expose(frame, revision, session=""):
    """Keep backend guard tokens private. References describe one observation only."""
    refs = {n["key"]: f"u{session}{revision}.{i}" for i, n in enumerate(frame["nodes"])}
    nodes = []
    for n in frame["nodes"]:
        item = {k: v for k, v in n.items() if k not in ("token", "key", "children", "focus_key")}
        item["ref"] = refs[n["key"]]
        children = [refs[c] for c in n["children"] if c in refs]
        if children:
            item["children"] = children
        nodes.append(item)
    return {**frame, "nodes": nodes, "revision": revision}


def has_ref(target):
    return isinstance(target, str) or (isinstance(target, dict) and has_ref(target.get("within")))


def find(nodes, target):
    if isinstance(target, str):
        found = [n for n in nodes if n["ref"] == target]
        if not found:
            raise ValueError("stale_ref: observe again")
        return found
    if not isinstance(target, dict) or not target or target.keys() - FILTERS:
        raise ValueError("Expected a ref or a nonempty selector with known fields")
    pool = nodes
    if "within" in target:
        parent = find(nodes, target["within"])
        if not parent:
            return []
        if len(parent) != 1:
            raise ValueError("Expected one ancestor")
        by_ref = {n["ref"]: n for n in nodes}
        pending = list(parent[0].get("children", []))
        seen = set()
        while pending:
            ref = pending.pop()
            if ref not in seen:
                seen.add(ref)
                pending.extend(by_ref[ref].get("children", []))
        pool = [n for n in nodes if n["ref"] in seen]

    def match(n, key, value):
        if key == "contains":
            return bool(value) and value in n["name"]
        if key == "disabled":
            return n.get("disabled", False) == value
        return key in n and n[key] == value

    return [n for n in pool if all(match(n, k, v) for k, v in target.items() if k != "within")]


def diff(before, after):
    def indexed(frame):
        return {(frame["surface"], n["key"]): n for n in frame["nodes"]}
    old, new = indexed(before), indexed(after)
    details = []
    for key in sorted(new.keys() & old.keys()):
        a, b = old[key], new[key]
        fields = {k: [a.get(k), b.get(k)] for k in sorted(a.keys() | b.keys())
                  if k not in {"children", "token", "focus_key"} and a.get(k) != b.get(k)}
        if fields:
            details.append({"id": b["id"], "fields": fields})
    return {
        "added": [n["id"] for k, n in new.items() if k not in old],
        "removed": [n["id"] for k, n in old.items() if k not in new],
        "changed": [n["id"] for k, n in new.items() if k in old and n != old[k]],
        "changes": details,
        "state": {k: [before["state"].get(k), v] for k, v in after["state"].items()
                  if before["state"].get(k) != v},
        **{k: [before[k], after[k]] for k in ("layer", "focus") if before[k] != after[k]},
    }


def wait_for_condition(target, state="visible"):
    if has_ref(target):
        raise ValueError("Use a selector for wait_for, not a snapshot ref")
    if not isinstance(target, dict) or not target or target.keys() - FILTERS:
        raise ValueError("Expected a nonempty selector with known fields")
    if not isinstance(state, str) or state not in WAIT_STATES:
        raise ValueError(f"Unsupported wait_for state: {state!r}")
    effective = dict(target)
    if state == "visible":
        return {"target": effective}, effective
    if state == "hidden":
        return {"target": effective, "count": 0}, effective
    if state == "focused":
        if "focused" in effective and effective["focused"] is not True:
            raise ValueError("wait_for state 'focused' conflicts with target.focused")
        effective["focused"] = True
        return {"target": effective}, effective
    if state == "enabled":
        if "disabled" in effective and effective["disabled"] is not False:
            raise ValueError("wait_for state 'enabled' conflicts with target.disabled")
        effective["disabled"] = False
        return {"target": effective}, effective
    if state == "disabled":
        if "disabled" in effective and effective["disabled"] is not True:
            raise ValueError("wait_for state 'disabled' conflicts with target.disabled")
        effective["disabled"] = True
        return {"target": effective}, effective
    if "hit" in effective and effective["hit"] is not True:
        raise ValueError("wait_for state 'hit' conflicts with target.hit")
    effective["hit"] = True
    return {"target": effective}, effective


def matches(frame, condition):
    if not condition or condition.keys() - {"state", "layer", "focus", "target", "count"}:
        raise ValueError("Expected state, layer, focus or target")
    if "count" in condition and "target" not in condition:
        raise ValueError("count needs a target")
    for key, expected in condition.items():
        if key == "state":
            if not isinstance(expected, dict) or not expected or expected.keys() - frame["state"].keys():
                raise ValueError("Unknown or empty state assertion")
            if any(frame["state"][k] != v for k, v in expected.items()):
                return False
        elif key == "target":
            if has_ref(expected):
                raise ValueError("Use a selector for expect, not a snapshot ref")
            found = find(frame["nodes"], expected)
            if "count" in condition:
                if len(found) != condition["count"]:
                    return False
            elif not found:
                return False
        elif key != "count" and frame[key] != expected:
            return False
    return True


class Review:
    def __init__(self, client, out):
        self.client, self.out = client, out
        self.frame = None
        self.revision = 0
        self.session = secrets.token_hex(4) + "."
        self.trace = []
        self.notes = []
        self.last_diff = {}
        self.selected_window = None

    def _with_window(self, params):
        if self.selected_window is not None:
            return {**params, "window": self.selected_window}
        return params

    def observe(self, capture=False, *, after=None, timeout=5):
        def read():
            result = self.client.call(
                "dev_verify_ui",
                self._with_window({"op": "observe", "capture": capture}),
            )
            if not result["ready"]:
                return None
            if after and result["surface"] == after[0] and result["frame"] <= after[1]:
                return None
            return result

        result = poll_until(read, lambda r: r is not None, timeout=timeout, label="new GPUI frame")
        png = result.pop("png", None)
        if capture:
            data = base64.b64decode(png or "", validate=True)
            if not data.startswith(b"\x89PNG\r\n\x1a\n"):
                raise HarnessError("Missing or invalid screenshot")
            path = self.out / f"{len(self.trace)+1:03d}.png"
            path.write_bytes(data)
            result["screenshot"] = path.name
        self.frame = result
        self.revision += 1
        return expose(result, self.revision, self.session)

    def settle(self):
        previous = None

        def stable():
            nonlocal previous
            self.observe()
            geometry = (
                self.frame.get("window"),
                self.frame["surface"],
                self.frame.get("layer"),
                self.frame.get("focus"),
                self.frame.get("state"),
                [(n["key"], n.get("token"), n["bounds"], n["focused"]) for n in self.frame["nodes"]],
            )
            same, previous = geometry == previous, geometry
            return same

        poll_until(stable, bool, timeout=3, label="stable UI layout")

    def windows(self):
        result = self.client.call("dev_verify_ui", {"op": "list_windows"})
        return {**result, "selected_window": self.selected_window}

    def select_window(self, args):
        if args.keys() - {"window"}:
            raise ValueError("Expected optional window id or null")
        window = args.get("window")
        if window is not None:
            if isinstance(window, bool) or not isinstance(window, int):
                raise ValueError("window must be an integer id or null")
            listed = self.client.call("dev_verify_ui", {"op": "list_windows"})
            if not any(isinstance(w, dict) and w.get("window") == window for w in listed.get("windows", [])):
                raise ValueError(f"Unknown window id: {window}")
        self.selected_window = window
        self.frame = None
        return {**self.observe(), "selected_window": self.selected_window}

    def expect(self, args):
        timeout = float(args.pop("timeout", 5))
        if not 0 < timeout <= 60:
            raise ValueError("timeout must be in (0, 60]")

        def check():
            return matches(self.observe(), args)

        poll_until(check, bool, timeout=timeout, label=dump(args), error_cls=AssertionError)
        return {"verified": args, **self.summary()}

    def wait_for(self, args):
        if args.keys() - {"target", "state", "timeout"} or "target" not in args:
            raise ValueError("Expected target and optional state/timeout")
        timeout = float(args.pop("timeout", 5))
        if not 0 < timeout <= 60:
            raise ValueError("timeout must be in (0, 60]")
        state = args.pop("state", "visible")
        if not isinstance(state, str):
            raise ValueError("state must be a string")
        target = args.pop("target")
        condition, effective_target = wait_for_condition(target, state)

        def check():
            return matches(self.observe(), condition)

        poll_until(check, bool, timeout=timeout, label=dump(condition), error_cls=AssertionError)
        found = find(expose(self.frame, self.revision, self.session)["nodes"], effective_target)
        return {"waited": {"target": target, "state": state}, "matches": found, **self.summary()}

    def summary(self):
        return {k: self.frame[k] for k in ("layer", "focus", "state", "screenshot") if k in self.frame}

    def action(self, op, args):
        self.last_diff = {}
        if self.frame is None:
            raise ValueError("Observe before acting")
        target = args.pop("target", None)
        if target is None and op in ("press", "resize"):
            target = {"role": "Window"}
        if target is None and op == "type":
            target = {"role": "TextInput", "focused": True}
        # Resolve semantic selectors against a settled live frame. Never
        # rebind a snapshot reference, even if a similar-looking tab appears.
        if not has_ref(target):
            self.settle()
        before = self.frame
        nodes = expose(before, self.revision, self.session)["nodes"]
        found = find(nodes, target)
        if len(found) != 1:
            raise ValueError(f"Expected one visible target, found {len(found)}")
        index = nodes.index(found[0])
        raw = before["nodes"][index]
        guard = {"surface": before["surface"], "token": raw["token"]}
        if "guard" in args:
            raise ValueError("Guard is internal")
        # Never retry an action. Only the read side is polled.
        ack = self.client.call(
            "dev_verify_ui",
            self._with_window({"op": op, "guard": guard, **args}),
        )
        if ack.get("dispatched") is not True:
            raise HarnessError("Missing dispatch acknowledgement")
        closed_window = None
        try:
            self.observe(after=(before["surface"], ack["frame"]))
            self.settle()
        except CliError as exc:
            is_stale = getattr(exc, "code", None) == "stale_ref" or str(exc).startswith("stale_ref")
            if self.selected_window is not None and is_stale:
                listed = self.client.call("dev_verify_ui", {"op": "list_windows"})
                still_open = any(
                    isinstance(w, dict) and w.get("window") == self.selected_window
                    for w in listed.get("windows", [])
                )
                if not still_open:
                    closed_window = self.selected_window
                    self.selected_window = None
                    self.frame = None
                    self.observe()
                    self.settle()
                else:
                    raise
            else:
                raise
        self.last_diff = diff(before, self.frame)
        result = {"dispatched": found[0]["id"], **self.summary(), "diff": self.last_diff}
        if closed_window is not None:
            result["window_closed"] = closed_window
            result["selected_window"] = None
        return result

    def execute(self, op, args):
        if op in ACTIONS:
            return self.action(op, args)
        if op == "expect":
            return self.expect(args)
        if op == "wait_for":
            return self.wait_for(args)
        if op == "find" and set(args) == {"target"}:
            if not has_ref(args["target"]):
                self.settle()
            return {"matches": find(expose(self.frame, self.revision, self.session)["nodes"], args["target"])}
        if op == "diff" and not args:
            return self.last_diff
        if op == "windows" and not args:
            return self.windows()
        if op == "select_window":
            return self.select_window(args)
        if op in ("snapshot", "screenshot") and not args:
            self.settle()
            return self.observe(capture=op == "screenshot")
        if op == "note" and not args.keys() - {"kind", "text", "priority"}:
            if args.get("kind") not in ("defect", "friction", "unverified", "task"):
                raise ValueError("kind must be defect, friction, unverified or task")
            if not isinstance(args.get("text"), str) or not args["text"].strip():
                raise ValueError("Missing note text")
            priority = args.get("priority", "P2")
            if priority not in ("P0", "P1", "P2", "P3"):
                raise ValueError("priority must be P0..P3")
            self.notes.append({**args, "priority": priority, "step": len(self.trace)+1})
            return {"recorded": len(self.notes)}
        raise ValueError(f"Unknown operation or unexpected arguments: {op}")

    def request(self, command):
        op = str(command.get("op", "")).removeprefix("ui.")
        args = {k: v for k, v in command.items() if k != "op"}
        record = {"step": len(self.trace)+1, "op": op, "args": dict(args)}
        start = time.monotonic()
        try:
            result = {"ok": True, **self.execute(op, args)}
        except (BrokenPipeError, ConnectionResetError, EOFError) as exc:
            result = {"ok": False, "code": "disconnected", "error": str(exc)}
        except (AssertionError, ValueError, TypeError, CliError, TimeoutError, HarnessError) as exc:
            result = {"ok": False, "error": str(exc)}
            if op in ACTIONS | {"expect", "wait_for"}:
                try:
                    self.observe(capture=True)
                    result.update(self.summary())
                except (OSError, CliError, HarnessError, ValueError) as evidence_error:
                    result["evidence_error"] = str(evidence_error)
        record.update(result, elapsed_ms=round(1000*(time.monotonic()-start), 1))
        if self.frame and op in ACTIONS | {"expect", "wait_for"}:
            record["after"] = expose(self.frame, self.revision, self.session)["nodes"]
        self.trace.append(record)
        self.save()
        return {"step": record["step"], **result}

    def save(self):
        (self.out / "steps.json").write_text(json.dumps(self.trace, ensure_ascii=False, indent=2))
        actions = [s for s in self.trace if s["op"] in ACTIONS]
        checks = [s for s in self.trace if s["op"] == "expect"]
        lines = ["# Sedna 界面体验评审", "",
                 f"已分发 {sum(s['ok'] for s in actions)} 次操作，"
                 f"断言通过 {sum(s['ok'] for s in checks)}/{len(checks)}，"
                 f"失败请求 {sum(not s['ok'] for s in self.trace)} 次。", "",
                 "耗时只统计工具执行，不代表人的操作速度。分发后需要独立断言确认任务结果。", "",
                 "[测试环境](run.json) · [逐步观察与断言](steps.json)", ""]
        if not self.notes:
            lines += ["本轮没有记录体验评语。", ""]
        if not checks:
            lines += ["本轮尚未校验任务结果。", ""]
        for kind, title in [("defect", "已复现缺陷"), ("friction", "体验建议"),
                            ("unverified", "待核实"), ("task", "任务与路径对照")]:
            group = [n for n in self.notes if n["kind"] == kind]
            if group:
                lines += [f"## {title}", ""]
                for n in sorted(group, key=lambda n: n["priority"]):
                    tag = "" if kind == "task" else f"{n['priority']} · "
                    lines += [f"- {tag}步骤 {n['step']} · {n['text']}"]
                lines.append("")
        lines += ["## 操作记录", ""]
        for step in self.trace:
            if step["op"] == "note":
                continue
            effect = (
                step.get("error")
                or step.get("dispatched")
                or ("已验证" if step["op"] == "expect" else "等待完成" if step["op"] == "wait_for" else "观察")
            )
            lines += [f"- {step['step']} · `{step['op']} {dump(step['args'])}` · {effect}"]
            changes = step.get("diff", {}).get("state")
            if changes:
                lines.append(f"  - 状态变化 `{dump(changes)}`")
            if "screenshot" in step:
                lines += ["", f"![步骤 {step['step']}]({step['screenshot']})", ""]
        (self.out / "report.md").write_text("\n".join(lines)+"\n")


def emit(value):
    print(dump(value), flush=True)


def interact(ui, pages, mode):
    first = ui.request({"op": "screenshot"})
    if not first["ok"]:
        raise HarnessError(str(first["error"]))
    emit({"run": str(ui.out), "pages": pages, "mode": mode, **first})
    for line in sys.stdin:
        try:
            command = json.loads(line)
            dump(command)  # Reject non-finite numbers before dispatch or journaling.
            if not isinstance(command, dict):
                raise ValueError("Expected a JSON object")
            if command == {"op": "quit"}:
                break
            emit(ui.request(command))
        except ValueError as exc:
            emit({"ok": False, "error": str(exc)})
    emit({"report": str(ui.out / "report.md")})


def run(args):
    if sys.platform != "darwin" or screen_is_locked():
        raise HarnessError("An unlocked Mac is required")
    run_id = datetime.datetime.now().strftime("%Y%m%d-%H%M%S-%f")
    out = ROOT / "target/ui-review" / run_id
    out.mkdir(mode=0o700, parents=True)
    with FixtureServer() as fixtures:
        pages = [fixtures.url("/basic"), fixtures.url("/basic?twin" if args.same_title else "/page2")]
        seeds = default_seed_files()
        seeds["settings.json"] = dump({
            "onboarded": True, "agents": True, "usage_counts": False, "suggestions": False,
            "tab_bar_layout": args.layout, "ui_language": args.language,
        })
        env = {"ORBIT_DEV_VERIFY": "1", "ORBIT_DEV_UI_REVIEW": "1", "ORBIT_DEV_HOME": pages[0]}
        app = OrbitAppRunner(args.bundle, out, seed_files=seeds, extra_env=env)
        # Never inherit another run's startup actions, external URLs or debug port.
        for key in list(app.env):
            if (key.startswith("ORBIT_DEV_") and key not in {
                *env, "ORBIT_DEV_BACKGROUND", "ORBIT_DEV_AGENT_SOCKET", "ORBIT_DEV_CLI_SOCKET",
            }) or key in ("ORBIT_OSR", "ORBIT_DEBUG_PORT", "ORBIT_CPU_FRAMES", "ORBIT_SKILLS_DIR"):
                del app.env[key]
        if not args.native:
            app.env["ORBIT_OSR"] = "1"
        with app:
            poll_until(app.cli_sock_path.exists, bool, label="private cli.sock")
            with CliClient(app.cli_sock_path) as cli:
                cli.hello()
                state = cli.call("dev_verify_state")
                if state["pid"] != app.proc.pid:
                    raise HarnessError("Unexpected browser PID")
                ui = Review(cli, out)
                # Only prepare the fixture here. All review interactions use GPUI input.
                ui.expect({"state": {"active_tab_url": pages[0]}, "target": {"role": "Tab"}})
                cli.call("dev_verify_open_in_normal", {"url": pages[1]})
                ui.expect({"state": {"active_tab_url": pages[1], "tab_count": 2},
                           "target": {"role": "Tab"}, "count": 2})
                ui.expect({"target": {"role": "Tab", "contains": "Orbit"}, "count": 2})
                mode = "native (GPUI only)" if args.native else "OSR"
                (out / "run.json").write_text(dump({
                    "bundle": str(app.bundle), "mode": mode, "layout": args.layout,
                    "language": args.language, "pages": pages,
                }))
                if args.check:
                    from ui_review_checks import check
                    emit({"run": str(out), "mode": mode, "pages": pages})
                    try:
                        check(ui, pages, args)
                    finally:
                        emit({"report": str(out / "report.md")})
                else:
                    interact(ui, pages, mode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, default=DEFAULT_BUNDLE)
    parser.add_argument("--layout", choices=("sidebar", "top"), default="sidebar")
    parser.add_argument("--language", choices=("zh-CN", "en"), default="zh-CN")
    parser.add_argument("--native", action="store_true", help="Use native CEF (screenshots omit native subviews)")
    parser.add_argument("--check", action="store_true", help="Run the native UI contract suite and exit")
    parser.add_argument("--same-title", action="store_true", help="Two different URLs with matching titles")
    args = parser.parse_args()

    def stop(*_):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, stop)
    try:
        run(args)
    except KeyboardInterrupt:
        return 130
    except (OSError, CliError, HarnessError, AssertionError, TimeoutError) as exc:
        emit({"ok": False, "error": str(exc)})
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
