#!/usr/bin/env python3
"""Element-level Sedna UI review. JSONL in/out, no model or desktop access."""

from __future__ import annotations

import argparse
from contextlib import contextmanager, nullcontext
import datetime
import json
from pathlib import Path
import signal
import subprocess
import sys

from _harness_common import poll_until, screen_is_locked
from agent_fixtures import FixtureServer
from agent_harness_pkg import (
    DEFAULT_BUNDLE, ROOT, CliClient, CliError, HarnessError, OrbitAppRunner, default_seed_files,
)


def dump(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def build_pilot():
    # Resolve the actual Cargo artifact, including custom profiles and target directories.
    build = subprocess.run(
        ["cargo", "build", "--locked", "--quiet", "-p", "gpui-pilot",
         "--no-default-features", "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True,
    )
    for line in build.stdout.splitlines():
        event = json.loads(line)
        if event.get("executable") and event["target"]["name"] == "gpui-pilot":
            return Path(event["executable"])
    raise HarnessError("Cargo did not produce the gpui-pilot binary")


class Review:
    """Own one native Pilot session. Never restart a failed action."""

    def __init__(self, binary, socket, out):
        self.out = out
        self.proc = subprocess.Popen(
            [binary, "--socket", socket, "--out", out],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
        )

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        try:
            self.proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.communicate()
            if exc[0] is None:
                raise HarnessError("Pilot did not shut down")
        if self.proc.returncode and exc[0] is None:
            raise HarnessError(f"Pilot exited with status {self.proc.returncode}")

    def request(self, command):
        self.proc.stdin.write(dump(command) + "\n")
        self.proc.stdin.flush()
        response = self.proc.stdout.readline()
        if not response:
            raise HarnessError("Pilot closed its output. Check the report before repeating input.")
        return json.loads(response)

    def expect(self, **conditions):
        result = self.request({"op": "expect", **conditions})
        if not result["ok"]:
            raise HarnessError(f"Preparing the review failed: {result['error']}")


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


@contextmanager
def timeline(binary, socket, out, *, stream=False):
    """A dedicated read-only connection. Do not mix unsolicited events with action replies."""
    path = out / "timeline.jsonl"
    proc = subprocess.Popen([binary, "--socket", socket, "--out", out, "--follow"],
                            stdin=subprocess.DEVNULL, stdout=None if stream else subprocess.DEVNULL)

    def started():
        if proc.poll() is not None:
            raise HarnessError(f"Timeline exited before subscription ({proc.returncode})")
        return path.is_file() and path.stat().st_size > 0

    try:
        poll_until(started, bool, label="Pilot timeline subscription")
        yield proc
        if proc.poll() is not None and (not stream or proc.returncode):
            raise HarnessError(f"Timeline stopped ({proc.returncode}). Inspect {path}")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def run(args):
    if sys.platform != "darwin" or screen_is_locked():
        raise HarnessError("An unlocked Mac is required")
    watch = getattr(args, "watch", False)
    record = getattr(args, "record", False)
    binary = build_pilot()
    run_id = datetime.datetime.now().strftime("%Y%m%d-%H%M%S-%f")
    out = ROOT / "target/ui-review" / run_id
    out.mkdir(mode=0o700, parents=True)
    with (nullcontext() if args.live else FixtureServer()) as fixtures:
        pages = [] if args.live else [
            fixtures.url("/basic"), fixtures.url("/basic?twin" if args.same_title else "/page2")
        ]
        seeds = default_seed_files()
        seeds["settings.json"] = dump({
            "onboarded": True, "agents": True, "usage_counts": False, "suggestions": False,
            "tab_bar_layout": args.layout, "ui_language": args.language,
        })
        env = {"ORBIT_DEV_VERIFY": "1", "ORBIT_DEV_UI_REVIEW": "1", "ORBIT_DEV_HOME": "about:blank" if args.live else pages[0]}
        app = OrbitAppRunner(args.bundle, out, seed_files=seeds, extra_env=env)
        # Never inherit another run's startup actions, external URLs or debug port.
        for key in list(app.env):
            if (key.startswith("ORBIT_DEV_") and key not in {
                *env, "ORBIT_DEV_BACKGROUND", "ORBIT_DEV_AGENT_SOCKET", "ORBIT_DEV_CLI_SOCKET",
            }) or key in ("ORBIT_OSR", "ORBIT_DEBUG_PORT", "ORBIT_CPU_FRAMES", "ORBIT_SKILLS_DIR"):
                del app.env[key]
        if watch:
            app.env.pop("ORBIT_DEV_BACKGROUND", None)
            app.env["ORBIT_DEV_UI_VISIBLE"] = "1"
        if not args.native:
            app.env["ORBIT_OSR"] = "1"
        with app:
            poll_until(app.cli_sock_path.exists, bool, label="private cli.sock")
            with CliClient(app.cli_sock_path) as cli:
                cli.hello()
                state = cli.call("dev_verify_state")
                if state["pid"] != app.proc.pid:
                    raise HarnessError("Unexpected browser PID")
                with Review(binary, app.cli_sock_path, out) as ui:
                    if args.live:
                        ui.expect(target={"role": "Window"})
                    else:
                        ui.expect(state={"active_tab_url": pages[0]}, target={"role": "Tab"})
                        cli.call("dev_verify_open_in_normal", {"url": pages[1]})
                        ui.expect(state={"active_tab_url": pages[1], "tab_count": 2},
                                  target={"role": "Tab", "contains": "Orbit"}, count=2)
                    mode = "native (GPUI only)" if args.native else "OSR"
                    (out / "run.json").write_text(dump({
                        "bundle": str(app.bundle), "mode": mode, "layout": args.layout,
                        "language": args.language, "pages": pages, "live": args.live,
                    }))
                    if watch:
                        emit({"run": str(out), "mode": mode, "timeline": str(out / "timeline.jsonl")})
                        with timeline(binary, app.cli_sock_path, out, stream=True) as reader:
                            reader.wait()
                        return
                    recording = timeline(binary, app.cli_sock_path, out) if record else nullcontext()
                    with recording:
                        if args.check:
                            from ui_review_checks import check
                            emit({"run": str(out), "mode": mode, "pages": pages})
                            try:
                                check(ui, pages, args, cli)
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
    parser.add_argument("--live", action="store_true", help="Isolated blank session without local fixtures")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--watch", action="store_true", help="Open a visible, isolated live browser and stream timeline JSONL until Ctrl-C")
    group.add_argument("--record", action="store_true", help="Record an independent timeline alongside the JSONL review or --check")
    args = parser.parse_args()
    if args.watch:
        args.live = True
    if args.live and (args.check or args.same_title):
        parser.error("--live cannot be combined with --check or --same-title")

    def stop(*_):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, stop)
    try:
        run(args)
    except KeyboardInterrupt:
        return 130
    except (OSError, subprocess.CalledProcessError, CliError, HarnessError, AssertionError, TimeoutError) as exc:
        emit({"ok": False, "error": str(exc)})
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
