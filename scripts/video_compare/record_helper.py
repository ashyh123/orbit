#!/usr/bin/env python3
"""Screen recording helper with metadata generation for Orbit vs Ego-Lite comparisons."""

from __future__ import annotations

import argparse
import json
import select
import shutil
import signal
import subprocess
import sys
import time
from datetime import datetime
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
DEFAULT_TASKS_FILE = SCRIPT_DIR / "tasks.json"
DEFAULT_OUT_DIR = REPO_ROOT / "target" / "video_compare"
DEFAULT_RECT: dict[str, int] = {"x": 0, "y": 40, "w": 960, "h": 920}

if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import window_prep  # noqa: E402


def format_rect_arg(rect: dict[str, int]) -> str:
    """Format {'x', 'y', 'w', 'h'} into 'x,y,w,h' for screencapture -R."""
    return f"{int(rect['x'])},{int(rect['y'])},{int(rect['w'])},{int(rect['h'])}"


def build_metadata(
    task_id: str,
    browser: str,
    video_file: str,
    started_at: str,
    ended_at: str,
    elapsed_sec: float,
    status: str,
    crop_rect: dict[str, int],
    notes: str = "",
    client: str = "Antigravity",
    model: str = "hygo",
) -> dict[str, Any]:
    """Build recording metadata dictionary matching the shared contract."""
    return {
        "task_id": task_id,
        "browser": browser,
        "client": client,
        "model": model,
        "video_file": video_file,
        "started_at": started_at,
        "ended_at": ended_at,
        "elapsed_sec": round(float(elapsed_sec), 1),
        "status": status,
        "crop_rect": {
            "x": int(crop_rect["x"]),
            "y": int(crop_rect["y"]),
            "w": int(crop_rect["w"]),
            "h": int(crop_rect["h"]),
        },
        "notes": notes,
    }


def write_metadata(path: Path, meta: dict[str, Any]) -> Path:
    """Write metadata JSON to path, creating parent directories if needed."""
    out_path = Path(path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(
        json.dumps(meta, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return out_path


def probe_video(path: Path) -> dict[str, Any] | None:
    """Inspect recorded video via ffprobe; returns {'width', 'height', 'duration'} or None."""
    video_path = Path(path)
    ffprobe = shutil.which("ffprobe")
    if not ffprobe or not video_path.is_file():
        return None
    try:
        proc = subprocess.run(
            [
                ffprobe,
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height",
                "-show_entries",
                "format=duration",
                "-of",
                "json",
                str(video_path),
            ],
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (subprocess.TimeoutExpired, OSError):
        return None

    if proc.returncode != 0:
        return None

    try:
        data = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return None

    streams = data.get("streams") or []
    fmt = data.get("format") or {}
    if not streams and not fmt:
        return None

    result: dict[str, Any] = {}
    if streams:
        stream0 = streams[0]
        if "width" in stream0:
            result["width"] = int(stream0["width"])
        if "height" in stream0:
            result["height"] = int(stream0["height"])
    if "duration" in fmt:
        try:
            result["duration"] = round(float(fmt["duration"]), 2)
        except (TypeError, ValueError):
            pass
    return result or None


def _validate_task_id(task_id: str, tasks_file: Path) -> None:
    if not tasks_file.is_file():
        return
    try:
        data = json.loads(tasks_file.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        print(f"[WARN] Could not parse {tasks_file}: {exc}", file=sys.stderr)
        return
    tasks = data.get("tasks", [])
    valid_ids = [t.get("id") for t in tasks if isinstance(t, dict) and t.get("id")]
    if valid_ids and task_id not in valid_ids:
        raise ValueError(f"Unknown task '{task_id}'. Valid tasks in {tasks_file}: {', '.join(valid_ids)}")


def _resolve_crop_rect(
    browser: str,
    rect_arg: str | None,
    auto_window: bool,
    window_title: str | None,
) -> dict[str, int]:
    if rect_arg:
        return window_prep.parse_rect(rect_arg)

    if auto_window:
        try:
            windows = window_prep.list_windows(browser)
            chosen: dict[str, Any] | None = None
            if window_title:
                needle = window_title.lower()
                chosen = next((w for w in windows if needle in w["title"].lower()), None)
            elif windows:
                chosen = windows[0]
            if chosen is not None and chosen["w"] > 0 and chosen["h"] > 0:
                return {
                    "x": int(chosen["x"]),
                    "y": int(chosen["y"]),
                    "w": int(chosen["w"]),
                    "h": int(chosen["h"]),
                }
            print(
                f"[WARN] No matching window found for {browser}; "
                f"falling back to default rect {format_rect_arg(DEFAULT_RECT)}",
                file=sys.stderr,
            )
        except Exception as exc:
            print(
                f"[WARN] --auto-window failed ({exc}); "
                f"falling back to default rect {format_rect_arg(DEFAULT_RECT)}",
                file=sys.stderr,
            )
    return dict(DEFAULT_RECT)


def _format_timer(elapsed: float) -> str:
    mins = int(elapsed // 60)
    secs = elapsed % 60
    return f"{mins:02d}:{secs:04.1f}"


def _stop_screencapture(proc: subprocess.Popen[Any]) -> None:
    if proc.poll() is not None:
        return
    try:
        proc.send_signal(signal.SIGINT)
    except OSError:
        return
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        print(
            "\n[WARN] screencapture did not finish within 10s after SIGINT; "
            "sending SIGTERM (never SIGKILL).",
            file=sys.stderr,
        )
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            pass


def _prompt_status() -> str:
    if not sys.stdin.isatty():
        return "done"
    while True:
        try:
            ans = input("录制状态 [done/failed/timeout] (默认 done): ").strip().lower()
        except EOFError:
            return "done"
        if not ans:
            return "done"
        if ans in ("done", "failed", "timeout"):
            return ans
        print("请输入 done、failed 或 timeout。")


def _now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Record a browser region via macOS screencapture and write comparison metadata."
    )
    parser.add_argument(
        "--task",
        required=True,
        help="Task ID (e.g. T1..T6), validated against tasks.json if present.",
    )
    parser.add_argument(
        "--browser",
        required=True,
        choices=("orbit", "egolite"),
        help="Browser being recorded.",
    )
    parser.add_argument(
        "--rect",
        type=str,
        default=None,
        help="Capture rect as 'x,y,w,h' (default: 0,40,960,920 unless --auto-window).",
    )
    parser.add_argument(
        "--auto-window",
        action="store_true",
        help="Detect capture rect from the browser's current macOS window bounds.",
    )
    parser.add_argument(
        "--window-title",
        type=str,
        default=None,
        help="Window title substring filter when --auto-window is set.",
    )
    parser.add_argument(
        "--duration",
        type=float,
        default=None,
        help="Optional non-interactive recording duration in seconds.",
    )
    parser.add_argument(
        "--status",
        choices=("done", "failed", "timeout"),
        default=None,
        help="Task outcome status (skips interactive prompt when provided).",
    )
    parser.add_argument(
        "--elapsed",
        type=float,
        default=None,
        help="Optional manual elapsed_sec override.",
    )
    parser.add_argument(
        "--notes",
        type=str,
        default="",
        help="Optional notes to store in metadata JSON.",
    )
    parser.add_argument(
        "--client",
        type=str,
        default="Antigravity",
        help="Client name in metadata (default: Antigravity).",
    )
    parser.add_argument(
        "--model",
        type=str,
        default="hygo",
        help="Model name in metadata (default: hygo).",
    )
    parser.add_argument(
        "--tasks-file",
        type=Path,
        default=DEFAULT_TASKS_FILE,
        help=f"Path to tasks.json (default: {DEFAULT_TASKS_FILE}).",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=DEFAULT_OUT_DIR,
        help=f"Output root directory (default: {DEFAULT_OUT_DIR}).",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)

    try:
        _validate_task_id(args.task, args.tasks_file)
        crop_rect = _resolve_crop_rect(
            args.browser, args.rect, args.auto_window, args.window_title
        )
    except ValueError as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 1

    if args.duration is not None and args.duration <= 0:
        print("[ERROR] --duration must be > 0", file=sys.stderr)
        return 1

    screencapture_bin = shutil.which("screencapture") or "/usr/sbin/screencapture"
    if not Path(screencapture_bin).is_file():
        print("[ERROR] screencapture not found.", file=sys.stderr)
        return 1

    task_dir = args.out_dir / args.task
    task_dir.mkdir(parents=True, exist_ok=True)
    video_file = f"{args.browser}.mov"
    video_path = task_dir / video_file
    meta_path = task_dir / f"{args.browser}.json"

    rect_str = format_rect_arg(crop_rect)
    cmd = [screencapture_bin, "-v", "-R", rect_str, "-x", str(video_path)]

    started_at = _now_iso()
    started_mono = time.monotonic()

    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )

    try:
        if args.duration is not None:
            while proc.poll() is None:
                elapsed = time.monotonic() - started_mono
                if elapsed >= args.duration:
                    break
                sys.stdout.write(
                    f"\r[REC] {args.task} {args.browser} {_format_timer(elapsed)} / "
                    f"{_format_timer(args.duration)}  "
                )
                sys.stdout.flush()
                time.sleep(min(0.1, max(0.0, args.duration - elapsed)))
        else:
            can_select = True
            while proc.poll() is None:
                elapsed = time.monotonic() - started_mono
                sys.stdout.write(
                    f"\r[REC] {args.task} {args.browser} {_format_timer(elapsed)}  "
                    "(按 Enter 停止录制...)"
                )
                sys.stdout.flush()
                if can_select:
                    try:
                        ready, _, _ = select.select([sys.stdin], [], [], 0.1)
                        if ready:
                            sys.stdin.readline()
                            break
                    except (OSError, ValueError):
                        can_select = False
                        time.sleep(0.1)
                else:
                    time.sleep(0.1)
    except KeyboardInterrupt:
        pass
    finally:
        _stop_screencapture(proc)
        sys.stdout.write("\n")
        sys.stdout.flush()

    ended_mono = time.monotonic()
    ended_at = _now_iso()
    measured_elapsed = round(ended_mono - started_mono, 1)
    final_elapsed = round(args.elapsed, 1) if args.elapsed is not None else measured_elapsed

    status = args.status if args.status is not None else _prompt_status()

    meta = build_metadata(
        task_id=args.task,
        browser=args.browser,
        video_file=video_file,
        started_at=started_at,
        ended_at=ended_at,
        elapsed_sec=final_elapsed,
        status=status,
        crop_rect=crop_rect,
        notes=args.notes,
        client=args.client,
        model=args.model,
    )
    write_metadata(meta_path, meta)

    probe = probe_video(video_path)
    print("\n=== Recording Summary ===")
    print(f"Task     : {args.task}")
    print(f"Browser  : {args.browser}")
    print(f"Status   : {status}")
    print(f"Elapsed  : {final_elapsed:.1f}s")
    print(f"Rect     : {rect_str}")
    print(f"Video    : {video_path}")
    print(f"Metadata : {meta_path}")
    if probe:
        w = probe.get("width", "?")
        h = probe.get("height", "?")
        dur = probe.get("duration", "?")
        print(f"Probed   : {w}x{h}, duration={dur}s")
    else:
        print("Probed   : (unavailable or empty recording)")
    print(f"Next     : python3 scripts/video_compare/compose.py --task {args.task}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
