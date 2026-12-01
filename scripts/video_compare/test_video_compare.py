#!/usr/bin/env python3
"""Unit and synthetic end-to-end tests for scripts/video_compare."""

from __future__ import annotations

import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

try:
    import compose_video  # noqa: E402
except ImportError:
    compose_video = None  # type: ignore[assignment]
import record_helper  # noqa: E402
import window_prep  # noqa: E402

TASKS_FILE = SCRIPT_DIR / "tasks.json"

REQUIRED_TASK_KEYS = {
    "id",
    "round",
    "title",
    "source_benchmark",
    "start_url",
    "probe_url",
    "short_goal",
    "prompt",
    "acceptance_criteria",
    "highlight_caption",
    "est_seconds",
    "human_takeover",
}

REQUIRED_FALLBACK_KEYS = {"replaces", "title", "start_url", "probe_url", "prompt"}


class TestTasksSchema(unittest.TestCase):
    def test_tasks_json_schema(self) -> None:
        if not TASKS_FILE.is_file():
            self.skipTest(f"{TASKS_FILE} not present")

        data = json.loads(TASKS_FILE.read_text(encoding="utf-8"))
        self.assertIsInstance(data, dict)
        self.assertIn("meta", data)
        self.assertIn("tasks", data)
        self.assertIn("fallbacks", data)

        meta = data["meta"]
        self.assertEqual(meta.get("video_width"), 1920)
        self.assertEqual(meta.get("video_height"), 1080)
        self.assertIn("orbit", meta.get("browsers", {}))
        self.assertIn("egolite", meta.get("browsers", {}))

        tasks = data["tasks"]
        self.assertEqual(len(tasks), 6)
        self.assertEqual([t["id"] for t in tasks], [f"T{i}" for i in range(1, 7)])

        for idx, task in enumerate(tasks, start=1):
            missing = REQUIRED_TASK_KEYS - set(task.keys())
            self.assertFalse(missing, f"Task {task.get('id')} missing keys: {missing}")
            self.assertEqual(task["round"], idx)
            self.assertTrue(str(task["start_url"]).startswith("https://"), f"Invalid start_url in {task['id']}")
            self.assertTrue(str(task["probe_url"]).startswith("https://"), f"Invalid probe_url in {task['id']}")
            self.assertIsInstance(task["acceptance_criteria"], list)
            self.assertGreater(len(task["acceptance_criteria"]), 0)
            self.assertIsInstance(task["est_seconds"], int)
            self.assertIsInstance(task["human_takeover"], bool)

        fallbacks = data["fallbacks"]
        self.assertEqual(len(fallbacks), 2)
        for fb in fallbacks:
            missing = REQUIRED_FALLBACK_KEYS - set(fb.keys())
            self.assertFalse(missing, f"Fallback missing keys: {missing}")
            self.assertTrue(str(fb["start_url"]).startswith("https://"))
            self.assertTrue(str(fb["probe_url"]).startswith("https://"))


class TestWindowPrep(unittest.TestCase):
    def test_process_map_exact_names(self) -> None:
        self.assertEqual(window_prep.PROCESS_MAP["orbit"], "orbit-browser")
        self.assertEqual(window_prep.PROCESS_MAP["egolite"], "ego lite")

    def test_parse_rect_valid(self) -> None:
        self.assertEqual(
            window_prep.parse_rect("0,40,960,920"),
            {"x": 0, "y": 40, "w": 960, "h": 920},
        )
        self.assertEqual(
            window_prep.parse_rect(" 960 , 40 , 960 , 920 "),
            {"x": 960, "y": 40, "w": 960, "h": 920},
        )

    def test_parse_rect_invalid(self) -> None:
        for bad in ("0,40,960", "0,40,0,920", "0,40,960,-10", "a,b,c,d"):
            with self.assertRaises(ValueError):
                window_prep.parse_rect(bad)

    def test_parse_window_list(self) -> None:
        raw = "\n".join(
            [
                "1\tOrbit Browser — GitHub\t0,40\t960,920",
                "2\tAgent\tWindow\t960,40\t960,920",
                "",
                "malformed_line",
            ]
        )
        parsed = window_prep.parse_window_list(raw)
        self.assertEqual(len(parsed), 2)
        self.assertEqual(
            parsed[0],
            {"index": 1, "title": "Orbit Browser — GitHub", "x": 0, "y": 40, "w": 960, "h": 920},
        )
        self.assertEqual(
            parsed[1],
            {"index": 2, "title": "Agent\tWindow", "x": 960, "y": 40, "w": 960, "h": 920},
        )


class TestRecordHelper(unittest.TestCase):
    def test_format_rect_arg(self) -> None:
        self.assertEqual(
            record_helper.format_rect_arg({"x": 0, "y": 40, "w": 960, "h": 920}),
            "0,40,960,920",
        )

    def test_build_and_write_metadata_roundtrip(self) -> None:
        rect = {"x": 0, "y": 40, "w": 960, "h": 920}
        meta = record_helper.build_metadata(
            task_id="T1",
            browser="orbit",
            video_file="orbit.mov",
            started_at="2026-12-01T15:40:00+08:00",
            ended_at="2026-12-01T15:40:28+08:00",
            elapsed_sec=28.43,
            status="done",
            crop_rect=rect,
            notes="clean run",
        )
        self.assertEqual(meta["task_id"], "T1")
        self.assertEqual(meta["browser"], "orbit")
        self.assertEqual(meta["elapsed_sec"], 28.4)
        self.assertEqual(meta["status"], "done")
        self.assertEqual(meta["crop_rect"], rect)

        with tempfile.TemporaryDirectory(prefix="vc_meta_test_") as td:
            out_path = Path(td) / "T1" / "orbit.json"
            written = record_helper.write_metadata(out_path, meta)
            self.assertEqual(written, out_path)
            self.assertTrue(out_path.is_file())
            reloaded = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(reloaded, meta)


@unittest.skipIf(compose_video is None, "Pillow not installed")
class TestComposeVideo(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "darwin", "macOS font paths only")
    def test_font_resolution(self) -> None:
        cjk = compose_video.resolve_font(compose_video.CJK_FONT_CANDIDATES)
        mono = compose_video.resolve_font(compose_video.MONO_FONT_CANDIDATES)
        self.assertIsNotNone(cjk, "Expected at least one CJK font on macOS")
        self.assertIsNotNone(mono, "Expected at least one monospace font on macOS")
        self.assertIsNotNone(compose_video.load_font("cjk", 24, bold=True))
        self.assertIsNotNone(compose_video.load_font("mono", 22, bold=True))

    @unittest.skipUnless(sys.platform == "darwin", "macOS font paths only")
    def test_dry_run(self) -> None:
        if not TASKS_FILE.is_file():
            self.skipTest(f"{TASKS_FILE} not present")
        with tempfile.TemporaryDirectory(prefix="vc_dryrun_") as td:
            rc = compose_video.main(
                [
                    "--tasks-file",
                    str(TASKS_FILE),
                    "--runs-dir",
                    str(Path(td) / "runs"),
                    "--out-dir",
                    str(Path(td) / "out"),
                    "--dry-run",
                ]
            )
            self.assertEqual(rc, 0)
            self.assertFalse((Path(td) / "out").exists())

    @unittest.skipUnless(
        sys.platform == "darwin" and shutil.which("ffmpeg") is not None,
        "requires macOS fonts and ffmpeg",
    )
    def test_self_test_end_to_end(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vc_e2e_preview_") as td:
            preview = Path(td) / "preview.png"
            result = compose_video.run_self_test(fps=30, preview_frame=preview)
            self.assertEqual(result["width"], 1920)
            self.assertEqual(result["height"], 1080)
            self.assertGreater(result["duration"], 0.0)
            self.assertTrue(preview.is_file())
            self.assertGreater(preview.stat().st_size, 1000)


if __name__ == "__main__":
    unittest.main()
