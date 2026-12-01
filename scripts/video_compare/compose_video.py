#!/usr/bin/env python3
"""Split-screen 1920x1080 video compositor for Orbit Browser vs Ego-Lite.

Uses Pillow (PIL) for all typography, UI chrome, live 10fps timer capsules,
intro/outro cards, and FFmpeg (without drawtext) for video scaling, freeze-frame
padding (tpad), overlay compositing, and concatenation.
"""

from __future__ import annotations

import argparse
import json
import math
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

from PIL import Image, ImageDraw, ImageFont

# Canvas geometry
WIDTH = 1920
HEIGHT = 1080
TOP_BAR_H = 100
BOTTOM_BAR_H = 60
PANE_W = 960
PANE_H = 920  # 100 + 920 + 60 = 1080

TIMER_W = 240
TIMER_H = 52
TIMER_FPS = 10
LEFT_TIMER_POS = (700, 952)
RIGHT_TIMER_POS = (1660, 952)

END_HOLD_SEC = 1.5
INTRO_DUR_SEC = 4.0
OUTRO_DUR_SEC = 8.0

# Dark studio palette
BG_HEX = "#0B1020"
BG_RGB = (11, 16, 32)
BAR_BG_RGBA = (17, 24, 39, 255)
BAR_BG_RGB = (17, 24, 39)
CARD_BG_RGB = (17, 24, 39)
DIVIDER_RGBA = (31, 41, 55, 255)
DIVIDER_RGB = (31, 41, 55)
BORDER_SUBTLE_RGB = (51, 65, 85)

ORBIT_ACCENT_HEX = "#3B82F6"
EGOLITE_ACCENT_HEX = "#F59E0B"
DONE_GREEN_RGBA = (16, 185, 129, 235)
DONE_GREEN_RGB = (16, 185, 129)
FAIL_RED_RGBA = (239, 68, 68, 235)
FAIL_RED_RGB = (239, 68, 68)
TIMER_DARK_RGBA = (15, 23, 42, 220)
PILL_DARK_RGBA = (15, 23, 42, 220)

TEXT_PRIMARY = (248, 250, 252)
TEXT_SECONDARY = (203, 213, 225)
TEXT_MUTED = (148, 163, 184)

CJK_FONT_CANDIDATES = [
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/Library/Fonts/Arial Unicode.ttf",
]

MONO_FONT_CANDIDATES = [
    "/System/Library/Fonts/Menlo.ttc",
    "/System/Library/Fonts/SFNS.ttf",
]

DEFAULT_BENCH_PATH = Path("docs/benchmarks/agent/phase6-vs-egolite.json")

_FONT_CACHE: dict[tuple[str, int, bool], ImageFont.ImageFont] = {}


def hex_to_rgb(hex_color: str, default: tuple[int, int, int] = (59, 130, 246)) -> tuple[int, int, int]:
    """Convert '#RRGGBB' hex color string to (r, g, b)."""
    s = (hex_color or "").strip().lstrip("#")
    if len(s) != 6:
        return default
    try:
        return (int(s[0:2], 16), int(s[2:4], 16), int(s[4:6], 16))
    except ValueError:
        return default


def resolve_font(candidates: list[str]) -> str | None:
    """Return the first existing font path from candidates, or None."""
    for path in candidates:
        if Path(path).is_file():
            return path
    return None


def load_font(kind: str, size: int, bold: bool = False) -> ImageFont.ImageFont:
    """Load and cache a Pillow TrueType font with safe fallbacks."""
    key = (kind, size, bold)
    if key in _FONT_CACHE:
        return _FONT_CACHE[key]

    candidates = MONO_FONT_CANDIDATES if kind == "mono" else CJK_FONT_CANDIDATES
    font_path = resolve_font(candidates)
    font: ImageFont.ImageFont | None = None

    if font_path:
        # For .ttc collections, index 1/2 is often Bold (e.g., Menlo Bold=1, Hiragino W6=2).
        indices = [2, 1, 0] if (bold and font_path.endswith(".ttc")) else [0]
        if kind == "mono" and bold and font_path.endswith(".ttc"):
            indices = [1, 0]
        for idx in indices:
            try:
                font = ImageFont.truetype(font_path, size=size, index=idx)
                break
            except OSError:
                continue

    if font is None:
        font = ImageFont.load_default()

    _FONT_CACHE[key] = font
    return font


def text_size(draw: ImageDraw.ImageDraw, text: str, font: ImageFont.ImageFont) -> tuple[int, int]:
    """Measure rendered text width and height using textbbox."""
    bbox = draw.textbbox((0, 0), text, font=font)
    return int(bbox[2] - bbox[0]), int(bbox[3] - bbox[1])


def draw_centered_text(
    draw: ImageDraw.ImageDraw,
    box: tuple[int, int, int, int],
    text: str,
    font: ImageFont.ImageFont,
    fill: tuple[int, ...],
) -> None:
    """Draw text centered horizontally and vertically inside box (x0, y0, x1, y1)."""
    x0, y0, x1, y1 = box
    bbox = draw.textbbox((0, 0), text, font=font)
    tw = bbox[2] - bbox[0]
    th = bbox[3] - bbox[1]
    tx = x0 + (x1 - x0 - tw) / 2 - bbox[0]
    ty = y0 + (y1 - y0 - th) / 2 - bbox[1]
    draw.text((tx, ty), text, font=font, fill=fill)


def truncate_text(
    draw: ImageDraw.ImageDraw,
    text: str,
    font: ImageFont.ImageFont,
    max_width: int,
) -> str:
    """Truncate text with ellipsis if wider than max_width."""
    if not text:
        return ""
    w, _ = text_size(draw, text, font)
    if w <= max_width:
        return text
    ellipsis = "…"
    lo, hi = 0, len(text)
    while lo < hi:
        mid = (lo + hi + 1) // 2
        mw, _ = text_size(draw, text[:mid] + ellipsis, font)
        if mw <= max_width:
            lo = mid
        else:
            hi = mid - 1
    return text[:lo] + ellipsis


def probe_video(path: Path) -> dict[str, Any] | None:
    """Inspect video stream width, height, and duration via ffprobe."""
    if not path.is_file():
        return None
    cmd = [
        "ffprobe",
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height,r_frame_rate,codec_name",
        "-show_entries",
        "format=duration",
        "-of",
        "json",
        str(path),
    ]
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        return None
    try:
        data = json.loads(res.stdout)
    except json.JSONDecodeError:
        return None
    streams = data.get("streams") or []
    fmt = data.get("format") or {}
    stream = streams[0] if streams else {}
    duration = None
    if fmt.get("duration") is not None:
        try:
            duration = float(fmt["duration"])
        except (TypeError, ValueError):
            duration = None
    return {
        "width": int(stream.get("width", 0)),
        "height": int(stream.get("height", 0)),
        "codec": stream.get("codec_name", ""),
        "fps": stream.get("r_frame_rate", ""),
        "duration": duration,
        "raw": data,
    }


def load_tasks_config(tasks_file: Path) -> dict[str, Any]:
    """Load and validate tasks.json."""
    with tasks_file.open("r", encoding="utf-8") as f:
        data = json.load(f)
    if not isinstance(data, dict) or not isinstance(data.get("tasks"), list):
        raise ValueError(f"Invalid tasks file schema: {tasks_file}")
    return data


def _browser_info(meta: dict[str, Any], key: str) -> tuple[str, tuple[int, int, int]]:
    browsers = meta.get("browsers") or {}
    info = browsers.get(key) or {}
    if key == "orbit":
        label = str(info.get("label") or "Orbit Browser")
        color = hex_to_rgb(str(info.get("accent_hex") or ORBIT_ACCENT_HEX), (59, 130, 246))
    else:
        label = str(info.get("label") or "Ego-Lite")
        color = hex_to_rgb(str(info.get("accent_hex") or EGOLITE_ACCENT_HEX), (245, 158, 11))
    return label, color


def render_chrome_overlay(task: dict[str, Any], meta: dict[str, Any]) -> Image.Image:
    """Render 1920x1080 RGBA static chrome overlay (transparent over video panes)."""
    img = Image.new("RGBA", (WIDTH, HEIGHT), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    # Top bar (0..100)
    draw.rectangle([0, 0, WIDTH, TOP_BAR_H - 1], fill=BAR_BG_RGBA)
    draw.line([(0, TOP_BAR_H - 1), (WIDTH, TOP_BAR_H - 1)], fill=DIVIDER_RGBA, width=1)

    # Bottom bar (1020..1080)
    bottom_y = HEIGHT - BOTTOM_BAR_H
    draw.rectangle([0, bottom_y, WIDTH, HEIGHT], fill=BAR_BG_RGBA)
    draw.line([(0, bottom_y), (WIDTH, bottom_y)], fill=DIVIDER_RGBA, width=1)

    # Center 2px vertical divider between left and right panes
    draw.rectangle([PANE_W - 1, TOP_BAR_H, PANE_W, bottom_y], fill=DIVIDER_RGBA)

    # Fonts
    font_pill = load_font("mono", 15, bold=True)
    font_title = load_font("cjk", 28, bold=True)
    font_tag = load_font("cjk", 15, bold=False)
    font_sub = load_font("cjk", 18, bold=False)
    font_caption = load_font("cjk", 22, bold=False)
    font_browser = load_font("cjk", 17, bold=True)

    # Top bar Row 1: Round pill + Title + Benchmark tag pill
    round_num = task.get("round", 1)
    round_text = f"ROUND {round_num}"
    rw, _ = text_size(draw, round_text, font_pill)
    pill_x0, pill_y0 = 28, 16
    pill_x1, pill_y1 = pill_x0 + rw + 26, 48
    draw.rounded_rectangle(
        [pill_x0, pill_y0, pill_x1, pill_y1],
        radius=10,
        fill=(30, 58, 138, 255),
        outline=(59, 130, 246, 255),
        width=1,
    )
    draw_centered_text(draw, (pill_x0, pill_y0, pill_x1, pill_y1), round_text, font_pill, (219, 234, 254, 255))

    title_text = str(task.get("title") or task.get("id") or "Untitled Task")
    title_x = pill_x1 + 18
    title_text = truncate_text(draw, title_text, font_title, 1080)
    draw.text((title_x, 15), title_text, font=font_title, fill=(*TEXT_PRIMARY, 255))
    tw, _ = text_size(draw, title_text, font_title)

    bench_tag = str(task.get("source_benchmark") or "").strip()
    if bench_tag:
        bw, _ = text_size(draw, bench_tag, font_tag)
        tag_x0 = title_x + tw + 16
        tag_y0, tag_y1 = 19, 46
        tag_x1 = tag_x0 + bw + 22
        draw.rounded_rectangle(
            [tag_x0, tag_y0, tag_x1, tag_y1],
            radius=9,
            fill=(30, 41, 59, 255),
            outline=(71, 85, 105, 255),
            width=1,
        )
        draw_centered_text(draw, (tag_x0, tag_y0, tag_x1, tag_y1), bench_tag, font_tag, (*TEXT_SECONDARY, 255))

    # Top bar Row 2: concise short_goal subtitle
    short_goal = str(task.get("short_goal") or "").strip()
    if short_goal:
        short_goal = truncate_text(draw, short_goal, font_sub, 1400)
        draw.text((28, 60), short_goal, font=font_sub, fill=(*TEXT_MUTED, 255))

    # Top-right environment tag (client · model)
    client = str(meta.get("client") or "Antigravity")
    model = str(meta.get("model") or "hygo")
    env_text = f"{client} · {model}"
    ew, _ = text_size(draw, env_text, font_tag)
    env_x1 = WIDTH - 28
    env_x0 = env_x1 - ew - 24
    draw.rounded_rectangle(
        [env_x0, 32, env_x1, 66],
        radius=12,
        fill=(15, 23, 42, 255),
        outline=(51, 65, 85, 255),
        width=1,
    )
    draw_centered_text(draw, (env_x0, 32, env_x1, 66), env_text, font_tag, (*TEXT_SECONDARY, 255))

    # Top-left browser name pills over transparent video panes
    orbit_label, orbit_rgb = _browser_info(meta, "orbit")
    ego_label, ego_rgb = _browser_info(meta, "egolite")
    for pane_x, label, accent_rgb in [
        (0, orbit_label, orbit_rgb),
        (PANE_W, ego_label, ego_rgb),
    ]:
        lw, _ = text_size(draw, label, font_browser)
        bx0 = pane_x + 20
        by0 = TOP_BAR_H + 16
        bx1 = bx0 + 34 + lw + 18
        by1 = by0 + 38
        draw.rounded_rectangle(
            [bx0, by0, bx1, by1],
            radius=12,
            fill=PILL_DARK_RGBA,
            outline=(*accent_rgb, 200),
            width=2,
        )
        # Colored indicator dot
        dot_cx = bx0 + 18
        dot_cy = (by0 + by1) // 2
        draw.ellipse([dot_cx - 5, dot_cy - 5, dot_cx + 5, dot_cy + 5], fill=(*accent_rgb, 255))
        draw_centered_text(draw, (bx0 + 28, by0, bx1 - 10, by1), label, font_browser, (*TEXT_PRIMARY, 255))

    # Bottom bar centered Chinese highlight_caption
    caption = str(task.get("highlight_caption") or "").strip()
    if caption:
        caption = truncate_text(draw, caption, font_caption, WIDTH - 80)
        draw_centered_text(draw, (0, bottom_y, WIDTH, HEIGHT), caption, font_caption, (*TEXT_PRIMARY, 255))

    return img


def _format_timer(seconds: float) -> str:
    s = max(0.0, seconds)
    mins = int(s // 60)
    rem = s - mins * 60
    return f"{mins:02d}:{rem:04.1f}"


def render_timer_frame(
    t: float,
    elapsed_sec: float,
    status: str,
) -> bytes:
    """Render a single 240x52 RGBA timer capsule frame and return raw RGBA bytes."""
    img = Image.new("RGBA", (TIMER_W, TIMER_H), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    font_mono = load_font("mono", 22, bold=True)
    font_badge = load_font("mono", 18, bold=True)

    finished = t >= elapsed_sec
    if not finished:
        draw.rounded_rectangle(
            [1, 1, TIMER_W - 2, TIMER_H - 2],
            radius=14,
            fill=TIMER_DARK_RGBA,
            outline=(71, 85, 105, 220),
            width=2,
        )
        # Subtle live recording/running indicator dot
        draw.ellipse([18, TIMER_H // 2 - 5, 28, TIMER_H // 2 + 5], fill=(96, 165, 250, 255))
        label = _format_timer(t)
        draw_centered_text(draw, (32, 0, TIMER_W - 10, TIMER_H), label, font_mono, (*TEXT_PRIMARY, 255))
    elif status == "done":
        draw.rounded_rectangle(
            [1, 1, TIMER_W - 2, TIMER_H - 2],
            radius=14,
            fill=DONE_GREEN_RGBA,
            outline=(167, 243, 208, 245),
            width=2,
        )
        label = f"DONE  {elapsed_sec:.1f}s"
        draw_centered_text(draw, (8, 0, TIMER_W - 8, TIMER_H), label, font_badge, (255, 255, 255, 255))
    else:
        draw.rounded_rectangle(
            [1, 1, TIMER_W - 2, TIMER_H - 2],
            radius=14,
            fill=FAIL_RED_RGBA,
            outline=(254, 202, 202, 245),
            width=2,
        )
        tag = "TIMEOUT" if status == "timeout" else "FAILED"
        label = f"{tag} {elapsed_sec:.1f}s"
        if text_size(draw, label, font_badge)[0] > TIMER_W - 20:
            label = tag
        draw_centered_text(draw, (8, 0, TIMER_W - 8, TIMER_H), label, font_badge, (255, 255, 255, 255))

    return img.tobytes("raw", "RGBA")


def write_timer_rawvideo(
    out_path: Path,
    elapsed_sec: float,
    total_dur: float,
    status: str = "done",
) -> int:
    """Pre-render 10fps RGBA rawvideo frames for one side's timer capsule."""
    total_frames = max(1, math.ceil(total_dur * TIMER_FPS) + 1)
    cached_done: bytes | None = None

    with out_path.open("wb") as f:
        for i in range(total_frames):
            t = i / TIMER_FPS
            if t >= elapsed_sec:
                if cached_done is None:
                    cached_done = render_timer_frame(t, elapsed_sec, status)
                f.write(cached_done)
            else:
                f.write(render_timer_frame(t, elapsed_sec, status))

    return total_frames


def render_intro_card(tasks: list[dict[str, Any]], meta: dict[str, Any]) -> Image.Image:
    """Render 1920x1080 RGB intro card with title, subtitle, and 2-column round grid."""
    img = Image.new("RGB", (WIDTH, HEIGHT), BG_RGB)
    draw = ImageDraw.Draw(img)

    orbit_label, orbit_rgb = _browser_info(meta, "orbit")
    ego_label, ego_rgb = _browser_info(meta, "egolite")

    # Top accent split bar
    draw.rectangle([0, 0, WIDTH // 2, 6], fill=orbit_rgb)
    draw.rectangle([WIDTH // 2, 0, WIDTH, 6], fill=ego_rgb)

    font_h1 = load_font("cjk", 64, bold=True)
    font_sub = load_font("cjk", 28, bold=False)
    font_pill = load_font("mono", 16, bold=True)
    font_card_title = load_font("cjk", 26, bold=True)
    font_card_tag = load_font("cjk", 15, bold=False)
    font_card_goal = load_font("cjk", 18, bold=False)

    # Title line
    title = f"{orbit_label} vs {ego_label}"
    draw_centered_text(draw, (0, 72, WIDTH, 164), title, font_h1, TEXT_PRIMARY)

    client = str(meta.get("client") or "Antigravity")
    model = str(meta.get("model") or "hygo")
    subtitle = f"公开真实网站 · 产品体验实测对比（{client} · {model} 模型）"
    draw_centered_text(draw, (0, 174, WIDTH, 224), subtitle, font_sub, TEXT_SECONDARY)

    # Subtle divider
    draw.line([(120, 256), (WIDTH - 120, 256)], fill=DIVIDER_RGB, width=2)

    # 2-column grid of rounds (up to 6)
    shown = tasks[:6]
    grid_x0 = 120
    grid_y0 = 292
    col_gap = 40
    row_gap = 28
    card_w = (WIDTH - 2 * grid_x0 - col_gap) // 2
    card_h = 212

    for idx, task in enumerate(shown):
        col = idx % 2
        row = idx // 2
        cx0 = grid_x0 + col * (card_w + col_gap)
        cy0 = grid_y0 + row * (card_h + row_gap)
        cx1 = cx0 + card_w
        cy1 = cy0 + card_h

        draw.rounded_rectangle(
            [cx0, cy0, cx1, cy1],
            radius=18,
            fill=CARD_BG_RGB,
            outline=DIVIDER_RGB,
            width=2,
        )

        # Round pill
        rnum = task.get("round", idx + 1)
        rtext = f"ROUND {rnum}"
        rw, _ = text_size(draw, rtext, font_pill)
        px0, py0 = cx0 + 28, cy0 + 26
        px1, py1 = px0 + rw + 24, py0 + 32
        draw.rounded_rectangle(
            [px0, py0, px1, py1],
            radius=9,
            fill=(30, 58, 138),
            outline=orbit_rgb,
            width=1,
        )
        draw_centered_text(draw, (px0, py0, px1, py1), rtext, font_pill, (219, 234, 254))

        # Benchmark tag pill
        btag = str(task.get("source_benchmark") or "").strip()
        if btag:
            bw, _ = text_size(draw, btag, font_card_tag)
            tx0 = px1 + 14
            tx1 = tx0 + bw + 20
            draw.rounded_rectangle(
                [tx0, py0 + 2, tx1, py1 - 2],
                radius=8,
                fill=(30, 41, 59),
                outline=BORDER_SUBTLE_RGB,
                width=1,
            )
            draw_centered_text(draw, (tx0, py0 + 2, tx1, py1 - 2), btag, font_card_tag, TEXT_SECONDARY)

        # Task title
        ttitle = truncate_text(draw, str(task.get("title") or task.get("id") or ""), font_card_title, card_w - 56)
        draw.text((cx0 + 28, cy0 + 78), ttitle, font=font_card_title, fill=TEXT_PRIMARY)

        # Short goal
        goal = truncate_text(draw, str(task.get("short_goal") or ""), font_card_goal, card_w - 56)
        draw.text((cx0 + 28, cy0 + 132), goal, font=font_card_goal, fill=TEXT_MUTED)

    return img


def _load_bench_highlights(bench_path: Path) -> list[tuple[str, str, str, str]]:
    """Extract concise Orbit vs Ego-Lite p50 latency highlights if benchmark JSON exists."""
    if not bench_path or not bench_path.is_file():
        return []
    try:
        data = json.loads(bench_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return []

    orbit_m = data.get("metrics") or {}
    ego_m = data.get("egolite_metrics") or {}
    if not isinstance(orbit_m, dict) or not isinstance(ego_m, dict):
        return []

    picks = [
        ("snapshot_basic", "页面快照 p50"),
        ("click_only", "元素点击 p50"),
        ("script_parallel_4_tabs", "4 Tab 并发 p50"),
        ("cli_script_cold_start", "CLI 冷启动 p50"),
    ]
    out: list[tuple[str, str, str, str]] = []
    for key, label in picks:
        ov = (orbit_m.get(key) or {}).get("p50_ms")
        ev = (ego_m.get(key) or {}).get("p50_ms")
        if isinstance(ov, (int, float)) and isinstance(ev, (int, float)) and ov > 0:
            ratio = ev / ov
            out.append((label, f"{ov:.2f}ms" if ov < 10 else f"{ov:.1f}ms", f"{ev:.1f}ms", f"{ratio:.1f}x"))
    return out


def render_outro_card(
    results: list[dict[str, Any]],
    meta: dict[str, Any],
    bench_path: Path | None = DEFAULT_BENCH_PATH,
) -> Image.Image:
    """Render 1920x1080 RGB outro summary card with comparison table and optional micro-benchmark strip."""
    img = Image.new("RGB", (WIDTH, HEIGHT), BG_RGB)
    draw = ImageDraw.Draw(img)

    orbit_label, orbit_rgb = _browser_info(meta, "orbit")
    ego_label, ego_rgb = _browser_info(meta, "egolite")

    draw.rectangle([0, 0, WIDTH // 2, 6], fill=orbit_rgb)
    draw.rectangle([WIDTH // 2, 0, WIDTH, 6], fill=ego_rgb)

    font_h1 = load_font("cjk", 52, bold=True)
    font_sub = load_font("cjk", 22, bold=False)
    font_th = load_font("cjk", 22, bold=True)
    font_td = load_font("cjk", 22, bold=False)
    font_mono = load_font("mono", 22, bold=True)
    font_small = load_font("cjk", 17, bold=False)
    font_small_mono = load_font("mono", 20, bold=True)

    draw_centered_text(draw, (0, 52, WIDTH, 126), f"实测汇总 · {orbit_label} vs {ego_label}", font_h1, TEXT_PRIMARY)
    client = str(meta.get("client") or "Antigravity")
    model = str(meta.get("model") or "hygo")
    draw_centered_text(
        draw,
        (0, 128, WIDTH, 166),
        f"同一测试环境 · {client} + {model} 端到端真实网页任务对比",
        font_sub,
        TEXT_MUTED,
    )

    # Comparison table
    tbl_x0, tbl_x1 = 120, WIDTH - 120
    tbl_y0 = 196
    col_x = [tbl_x0, tbl_x0 + 780, tbl_x0 + 1080, tbl_x0 + 1380, tbl_x1]
    header_h = 58
    row_h = 68

    draw.rounded_rectangle([tbl_x0, tbl_y0, tbl_x1, tbl_y0 + header_h], radius=12, fill=(30, 41, 59))
    headers = ["任务", orbit_label, ego_label, "差值"]
    header_colors = [TEXT_PRIMARY, (147, 197, 253), (252, 211, 77), TEXT_PRIMARY]
    for i, htext in enumerate(headers):
        if i == 0:
            draw.text((col_x[i] + 24, tbl_y0 + 15), htext, font=font_th, fill=header_colors[i])
        else:
            draw_centered_text(draw, (col_x[i], tbl_y0, col_x[i + 1], tbl_y0 + header_h), htext, font_th, header_colors[i])

    y = tbl_y0 + header_h + 10
    total_orbit = 0.0
    total_ego = 0.0
    both_done_count = 0

    for idx, r in enumerate(results[:6]):
        row_bg = CARD_BG_RGB if idx % 2 == 0 else (15, 23, 42)
        draw.rounded_rectangle([tbl_x0, y, tbl_x1, y + row_h - 6], radius=10, fill=row_bg, outline=DIVIDER_RGB, width=1)

        task_label = f"{r['task_id']} · {r['title']}"
        task_label = truncate_text(draw, task_label, font_td, col_x[1] - col_x[0] - 40)
        draw.text((col_x[0] + 24, y + 17), task_label, font=font_td, fill=TEXT_PRIMARY)

        o_status = r.get("orbit_status", "done")
        e_status = r.get("egolite_status", "done")
        o_sec = float(r.get("orbit_sec", 0.0))
        e_sec = float(r.get("egolite_sec", 0.0))

        o_text = f"{o_sec:.1f}s" if o_status == "done" else o_status.upper()
        e_text = f"{e_sec:.1f}s" if e_status == "done" else e_status.upper()
        o_color = TEXT_PRIMARY if o_status == "done" else FAIL_RED_RGB
        e_color = TEXT_PRIMARY if e_status == "done" else FAIL_RED_RGB

        draw_centered_text(draw, (col_x[1], y, col_x[2], y + row_h - 6), o_text, font_mono, o_color)
        draw_centered_text(draw, (col_x[2], y, col_x[3], y + row_h - 6), e_text, font_mono, e_color)

        if o_status == "done" and e_status == "done":
            total_orbit += o_sec
            total_ego += e_sec
            both_done_count += 1
            diff = o_sec - e_sec
            if diff < -0.05:
                delta_text = f"{diff:.1f}s"
                delta_color = DONE_GREEN_RGB
            elif diff > 0.05:
                delta_text = f"+{diff:.1f}s"
                delta_color = (251, 191, 36)
            else:
                delta_text = "0.0s"
                delta_color = TEXT_MUTED
        else:
            delta_text = "—"
            delta_color = TEXT_MUTED

        draw_centered_text(draw, (col_x[3], y, col_x[4], y + row_h - 6), delta_text, font_mono, delta_color)
        y += row_h

    # Total summary row if at least one completed pair
    if both_done_count > 0:
        draw.rounded_rectangle(
            [tbl_x0, y + 4, tbl_x1, y + row_h],
            radius=10,
            fill=(23, 37, 84),
            outline=orbit_rgb,
            width=1,
        )
        draw.text((col_x[0] + 24, y + 20), f"合计（{both_done_count} 项均完成）", font=font_th, fill=TEXT_PRIMARY)
        draw_centered_text(draw, (col_x[1], y + 4, col_x[2], y + row_h), f"{total_orbit:.1f}s", font_mono, (147, 197, 253))
        draw_centered_text(draw, (col_x[2], y + 4, col_x[3], y + row_h), f"{total_ego:.1f}s", font_mono, (252, 211, 77))
        tdiff = total_orbit - total_ego
        ratio_str = f" ({total_ego / total_orbit:.2f}x)" if total_orbit > 0 and total_ego > total_orbit else ""
        tcolor = DONE_GREEN_RGB if tdiff < 0 else (251, 191, 36)
        sign = "+" if tdiff > 0 else ""
        draw_centered_text(
            draw,
            (col_x[3], y + 4, col_x[4], y + row_h),
            f"{sign}{tdiff:.1f}s{ratio_str}",
            font_mono,
            tcolor,
        )

    # Optional bottom callout strip from local micro-benchmark JSON
    highlights = _load_bench_highlights(bench_path) if bench_path else []
    if highlights:
        strip_y0 = 842
        strip_y1 = 1026
        draw.rounded_rectangle(
            [tbl_x0, strip_y0, tbl_x1, strip_y1],
            radius=16,
            fill=CARD_BG_RGB,
            outline=DIVIDER_RGB,
            width=2,
        )
        draw.text(
            (tbl_x0 + 28, strip_y0 + 18),
            "本地微基准参考（phase6-vs-egolite.json · Orbit vs Ego-Lite p50 延迟）",
            font=font_small,
            fill=TEXT_MUTED,
        )
        gap = 20
        inner_w = (tbl_x1 - tbl_x0 - 56 - gap * (len(highlights) - 1)) // len(highlights)
        for i, (mlabel, oval, eval_, ratio) in enumerate(highlights):
            mx0 = tbl_x0 + 28 + i * (inner_w + gap)
            my0 = strip_y0 + 54
            mx1 = mx0 + inner_w
            my1 = strip_y1 - 22
            draw.rounded_rectangle([mx0, my0, mx1, my1], radius=12, fill=(15, 23, 42), outline=BORDER_SUBTLE_RGB, width=1)
            draw.text((mx0 + 16, my0 + 14), mlabel, font=font_small, fill=TEXT_SECONDARY)
            draw.text((mx0 + 16, my0 + 48), f"{oval} vs {eval_}", font=font_small_mono, fill=TEXT_PRIMARY)
            # Speedup badge on top-right
            rw, _ = text_size(draw, ratio, font_small)
            bx1 = mx1 - 14
            bx0 = bx1 - rw - 16
            draw.rounded_rectangle([bx0, my0 + 12, bx1, my0 + 38], radius=8, fill=(6, 78, 59), outline=DONE_GREEN_RGB, width=1)
            draw_centered_text(draw, (bx0, my0 + 12, bx1, my0 + 38), ratio, font_small, (167, 243, 208))

    return img


def _run_ffmpeg(cmd: list[str]) -> None:
    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"ffmpeg failed (rc={res.returncode}):\nCMD: {' '.join(cmd)}\nSTDERR:\n{res.stderr}")


def encode_still_card(image: Image.Image, duration_sec: float, fps: int, out_mp4: Path) -> Path:
    """Encode a 1920x1080 Pillow RGB image to a fixed-duration H.264 MP4 clip."""
    out_mp4.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="vc_card_") as td:
        png_path = Path(td) / "card.png"
        image.convert("RGB").save(png_path, format="PNG")
        cmd = [
            "ffmpeg",
            "-y",
            "-loop",
            "1",
            "-t",
            f"{duration_sec:.3f}",
            "-i",
            str(png_path),
            "-r",
            str(fps),
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-an",
            "-movflags",
            "+faststart",
            str(out_mp4),
        ]
        _run_ffmpeg(cmd)
    return out_mp4


def _find_side_recording(task_dir: Path, browser: str) -> tuple[Path | None, dict[str, Any]]:
    """Locate <browser>.json and <browser>.(mov|mp4) in task_dir."""
    meta_path = task_dir / f"{browser}.json"
    meta: dict[str, Any] = {}
    if meta_path.is_file():
        with meta_path.open("r", encoding="utf-8") as f:
            meta = json.load(f)

    video_path: Path | None = None
    if meta.get("video_file"):
        cand = task_dir / str(meta["video_file"])
        if cand.is_file():
            video_path = cand
    if video_path is None:
        for ext in (".mov", ".mp4"):
            cand = task_dir / f"{browser}{ext}"
            if cand.is_file():
                video_path = cand
                break
    return video_path, meta


def compose_task(
    task: dict[str, Any],
    config_meta: dict[str, Any],
    task_dir: Path,
    out_mp4: Path,
    fps: int = 30,
) -> dict[str, Any]:
    """Compose a single task's Orbit vs Ego-Lite 1920x1080 split-screen MP4."""
    orbit_video, orbit_meta = _find_side_recording(task_dir, "orbit")
    ego_video, ego_meta = _find_side_recording(task_dir, "egolite")
    if orbit_video is None or ego_video is None:
        missing = [b for b, v in [("orbit", orbit_video), ("egolite", ego_video)] if v is None]
        raise FileNotFoundError(f"Missing recording(s) in {task_dir}: {', '.join(missing)}")

    orbit_probe = probe_video(orbit_video) or {}
    ego_probe = probe_video(ego_video) or {}

    orbit_dur = float(orbit_probe.get("duration") or orbit_meta.get("elapsed_sec") or 0.0)
    ego_dur = float(ego_probe.get("duration") or ego_meta.get("elapsed_sec") or 0.0)
    if orbit_dur <= 0 or ego_dur <= 0:
        raise ValueError(f"Invalid video durations for {task['id']}: orbit={orbit_dur}, egolite={ego_dur}")

    orbit_elapsed = float(orbit_meta.get("elapsed_sec") or orbit_dur)
    ego_elapsed = float(ego_meta.get("elapsed_sec") or ego_dur)
    orbit_status = str(orbit_meta.get("status") or "done").lower()
    ego_status = str(ego_meta.get("status") or "done").lower()

    max_dur = max(orbit_dur, ego_dur)
    total_dur = max_dur + END_HOLD_SEC
    orbit_pad = max(0.0, total_dur - orbit_dur)
    ego_pad = max(0.0, total_dur - ego_dur)

    out_mp4.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix=f"vc_{task['id']}_") as td:
        tmp = Path(td)
        chrome_png = tmp / "chrome.png"
        left_timer_raw = tmp / "timer_orbit.raw"
        right_timer_raw = tmp / "timer_egolite.raw"

        chrome_img = render_chrome_overlay(task, config_meta)
        chrome_img.save(chrome_png, format="PNG")

        write_timer_rawvideo(left_timer_raw, orbit_elapsed, total_dur, orbit_status)
        write_timer_rawvideo(right_timer_raw, ego_elapsed, total_dur, ego_status)

        filter_complex = (
            f"[0:v]scale={PANE_W}:{PANE_H}:force_original_aspect_ratio=decrease,"
            f"pad={PANE_W}:{PANE_H}:(ow-iw)/2:(oh-ih)/2:color={BG_HEX},"
            f"fps={fps},setsar=1,"
            f"tpad=stop_mode=clone:stop_duration={orbit_pad:.3f}[left];"
            f"[1:v]scale={PANE_W}:{PANE_H}:force_original_aspect_ratio=decrease,"
            f"pad={PANE_W}:{PANE_H}:(ow-iw)/2:(oh-ih)/2:color={BG_HEX},"
            f"fps={fps},setsar=1,"
            f"tpad=stop_mode=clone:stop_duration={ego_pad:.3f}[right];"
            f"[left][right]hstack=inputs=2,"
            f"pad={WIDTH}:{HEIGHT}:0:{TOP_BAR_H}:color={BG_HEX}[base];"
            f"[base][2:v]overlay=0:0[with_chrome];"
            f"[with_chrome][3:v]overlay={LEFT_TIMER_POS[0]}:{LEFT_TIMER_POS[1]}:eof_action=pass[with_left_timer];"
            f"[with_left_timer][4:v]overlay={RIGHT_TIMER_POS[0]}:{RIGHT_TIMER_POS[1]}:eof_action=pass,"
            f"format=yuv420p[out]"
        )

        cmd = [
            "ffmpeg",
            "-y",
            "-i",
            str(orbit_video),
            "-i",
            str(ego_video),
            "-loop",
            "1",
            "-i",
            str(chrome_png),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            f"{TIMER_W}x{TIMER_H}",
            "-r",
            str(TIMER_FPS),
            "-i",
            str(left_timer_raw),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            f"{TIMER_W}x{TIMER_H}",
            "-r",
            str(TIMER_FPS),
            "-i",
            str(right_timer_raw),
            "-filter_complex",
            filter_complex,
            "-map",
            "[out]",
            "-t",
            f"{total_dur:.3f}",
            "-r",
            str(fps),
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-an",
            "-movflags",
            "+faststart",
            str(out_mp4),
        ]
        _run_ffmpeg(cmd)

    return {
        "task_id": task["id"],
        "title": task.get("title", task["id"]),
        "orbit_sec": orbit_elapsed,
        "egolite_sec": ego_elapsed,
        "orbit_status": orbit_status,
        "egolite_status": ego_status,
        "total_dur": total_dur,
        "output": str(out_mp4),
    }


def concat_videos(clips: list[Path], out_mp4: Path) -> Path:
    """Concatenate uniformly encoded MP4 segments via ffmpeg concat demuxer."""
    if not clips:
        raise ValueError("No clips to concatenate")
    out_mp4.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="vc_concat_") as td:
        list_file = Path(td) / "concat.txt"
        lines = []
        for clip in clips:
            escaped = str(clip.resolve()).replace("'", "'\\''")
            lines.append(f"file '{escaped}'")
        list_file.write_text("\n".join(lines) + "\n", encoding="utf-8")
        cmd = [
            "ffmpeg",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            str(list_file),
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            str(out_mp4),
        ]
        _run_ffmpeg(cmd)
    return out_mp4


def extract_frame(video_path: Path, timestamp_sec: float, out_png: Path) -> Path:
    """Extract a single PNG frame from video_path at timestamp_sec."""
    out_png.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        "ffmpeg",
        "-y",
        "-ss",
        f"{timestamp_sec:.3f}",
        "-i",
        str(video_path),
        "-frames:v",
        "1",
        str(out_png),
    ]
    _run_ffmpeg(cmd)
    return out_png


def run_dry_run(tasks_file: Path, runs_dir: Path, out_dir: Path, task_id: str | None, fps: int) -> int:
    """Validate tasks.json, fonts, chrome overlay rendering in memory, and print planned pipeline."""
    cjk_font = resolve_font(CJK_FONT_CANDIDATES)
    mono_font = resolve_font(MONO_FONT_CANDIDATES)
    print(f"[DRY-RUN] CJK font : {cjk_font or 'PIL default fallback'}")
    print(f"[DRY-RUN] Mono font: {mono_font or 'PIL default fallback'}")

    if not tasks_file.is_file():
        print(f"[DRY-RUN] ERROR: tasks file not found: {tasks_file}", file=sys.stderr)
        return 1

    config = load_tasks_config(tasks_file)
    meta = config.get("meta") or {}
    tasks = config.get("tasks") or []
    print(f"[DRY-RUN] Loaded {len(tasks)} tasks from {tasks_file} (fps={fps})")

    selected = tasks
    if task_id:
        selected = [t for t in tasks if t.get("id") == task_id]
        if not selected:
            print(f"[DRY-RUN] ERROR: task id '{task_id}' not found in {tasks_file}", file=sys.stderr)
            return 1

    for t in selected:
        chrome = render_chrome_overlay(t, meta)
        assert chrome.size == (WIDTH, HEIGHT) and chrome.mode == "RGBA"
        tdir = runs_dir / str(t["id"])
        ov, _ = _find_side_recording(tdir, "orbit")
        ev, _ = _find_side_recording(tdir, "egolite")
        ready = "READY" if (ov and ev) else "MISSING_CLIPS"
        tid = t["id"]
        print(
            f"[DRY-RUN] {tid} (Round {t.get('round')}): {t.get('title')} "
            f"-> {out_dir / f'{tid}_orbit_vs_egolite.mp4'} [{ready}]"
        )

    intro = render_intro_card(tasks, meta)
    assert intro.size == (WIDTH, HEIGHT)
    outro = render_outro_card([], meta, DEFAULT_BENCH_PATH)
    assert outro.size == (WIDTH, HEIGHT)
    print("[DRY-RUN] Intro/Outro/Chrome Pillow renders verified in memory. Pipeline OK (no video written).")
    return 0


def run_self_test(fps: int = 30, preview_frame: Path | None = None) -> dict[str, Any]:
    """Generate synthetic clips, run full compose + intro + outro + concat, and verify via ffprobe."""
    if not shutil.which("ffmpeg") or not shutil.which("ffprobe"):
        raise RuntimeError("ffmpeg and ffprobe must be installed in PATH")

    synthetic_meta = {
        "client": "Antigravity",
        "model": "hygo",
        "mode": "A_agent_e2e",
        "video_width": WIDTH,
        "video_height": HEIGHT,
        "fps": fps,
        "browsers": {
            "orbit": {"label": "Orbit Browser", "accent_hex": ORBIT_ACCENT_HEX},
            "egolite": {"label": "Ego-Lite", "accent_hex": EGOLITE_ACCENT_HEX},
        },
    }
    synthetic_tasks = [
        {
            "id": "T1",
            "round": 1,
            "title": "GitHub 开源项目速查",
            "source_benchmark": "WebVoyager",
            "short_goal": "检索 zed-industries/zed 最新版本与热门 Issue",
            "highlight_caption": "Orbit 先完成并定格展示 DONE 徽章，Ego-Lite 继续计时直至结束",
        },
        {
            "id": "T2",
            "round": 2,
            "title": "Apple 官网选配 MacBook",
            "source_benchmark": "Online-Mind2Web",
            "short_goal": "选配 14 英寸 MacBook Pro 深空黑并读取总价",
            "highlight_caption": "多步骤表单交互与动态价格汇总",
        },
    ]

    with tempfile.TemporaryDirectory(prefix="vc_selftest_") as td:
        root = Path(td)
        t1_dir = root / "runs" / "T1"
        t1_dir.mkdir(parents=True)
        out_dir = root / "out"
        out_dir.mkdir(parents=True)

        orbit_clip = t1_dir / "orbit.mp4"
        ego_clip = t1_dir / "egolite.mp4"

        # Synthetic 2.5s Orbit + 4.0s Ego-Lite clips via testsrc2 (no drawtext)
        _run_ffmpeg(
            [
                "ffmpeg",
                "-y",
                "-f",
                "lavfi",
                "-i",
                f"testsrc2=size={PANE_W}x{PANE_H}:rate={fps}:duration=2.5",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                str(orbit_clip),
            ]
        )
        _run_ffmpeg(
            [
                "ffmpeg",
                "-y",
                "-f",
                "lavfi",
                "-i",
                f"testsrc2=size={PANE_W}x{PANE_H}:rate={fps}:duration=4.0",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                str(ego_clip),
            ]
        )

        (t1_dir / "orbit.json").write_text(
            json.dumps(
                {
                    "task_id": "T1",
                    "browser": "orbit",
                    "client": "Antigravity",
                    "model": "hygo",
                    "video_file": "orbit.mp4",
                    "elapsed_sec": 2.5,
                    "status": "done",
                }
            ),
            encoding="utf-8",
        )
        (t1_dir / "egolite.json").write_text(
            json.dumps(
                {
                    "task_id": "T1",
                    "browser": "egolite",
                    "client": "Antigravity",
                    "model": "hygo",
                    "video_file": "egolite.mp4",
                    "elapsed_sec": 4.0,
                    "status": "done",
                }
            ),
            encoding="utf-8",
        )

        task_mp4 = out_dir / "T1_orbit_vs_egolite.mp4"
        task_res = compose_task(synthetic_tasks[0], synthetic_meta, t1_dir, task_mp4, fps=fps)

        if preview_frame is not None:
            extract_frame(task_mp4, 3.2, preview_frame)

        intro_mp4 = encode_still_card(render_intro_card(synthetic_tasks, synthetic_meta), INTRO_DUR_SEC, fps, out_dir / "intro.mp4")
        outro_mp4 = encode_still_card(
            render_outro_card([task_res], synthetic_meta, DEFAULT_BENCH_PATH),
            OUTRO_DUR_SEC,
            fps,
            out_dir / "outro.mp4",
        )
        full_mp4 = concat_videos([intro_mp4, task_mp4, outro_mp4], out_dir / "orbit_vs_egolite_full.mp4")

        info = probe_video(full_mp4)
        if not info or info["width"] != WIDTH or info["height"] != HEIGHT or (info["duration"] or 0.0) <= 0:
            raise AssertionError(f"Self-test ffprobe validation failed: {info}")

        return {
            "width": info["width"],
            "height": info["height"],
            "codec": info["codec"],
            "fps": info["fps"],
            "duration": info["duration"],
            "task_clip_duration": task_res["total_dur"],
            "preview_frame": str(preview_frame) if preview_frame else None,
            "ffprobe": info["raw"],
        }


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Compose 1920x1080 Orbit Browser vs Ego-Lite split-screen comparison videos (Pillow + FFmpeg, no drawtext)."
    )
    parser.add_argument("--tasks-file", type=Path, default=Path("scripts/video_compare/tasks.json"))
    parser.add_argument("--runs-dir", type=Path, default=Path("target/video_compare"))
    parser.add_argument("--out-dir", type=Path, default=Path("target/video_compare/out"))
    parser.add_argument("--task", type=str, default=None, help="Compose a single task id (e.g. T1)")
    parser.add_argument("--all", action="store_true", help="Compose all available task pairs + intro + outro + full concat")
    parser.add_argument("--fps", type=int, default=30, help="Output framerate (default: 30)")
    parser.add_argument("--dry-run", action="store_true", help="Validate config, fonts, and Pillow chrome without writing video")
    parser.add_argument("--self-test", action="store_true", help="Run synthetic end-to-end composition self-test")
    parser.add_argument("--preview-frame", type=Path, default=None, help="With --self-test, extract t=3.2s frame PNG to this path")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        result = run_self_test(fps=args.fps, preview_frame=args.preview_frame)
        print(
            f"[SELF-TEST PASS] {result['width']}x{result['height']} "
            f"codec={result['codec']} fps={result['fps']} duration={result['duration']:.2f}s"
        )
        print(json.dumps(result["ffprobe"], indent=2))
        if result["preview_frame"]:
            print(f"[SELF-TEST] Preview frame saved to: {result['preview_frame']}")
        return 0

    if args.dry_run:
        return run_dry_run(args.tasks_file, args.runs_dir, args.out_dir, args.task, args.fps)

    if not args.task and not args.all:
        parser.error("Specify one of --task <id>, --all, --dry-run, or --self-test")

    config = load_tasks_config(args.tasks_file)
    meta = config.get("meta") or {}
    tasks = config.get("tasks") or []

    if args.task:
        matches = [t for t in tasks if t.get("id") == args.task]
        if not matches:
            print(f"ERROR: task '{args.task}' not found in {args.tasks_file}", file=sys.stderr)
            return 1
        task = matches[0]
        out_mp4 = args.out_dir / f"{task['id']}_orbit_vs_egolite.mp4"
        res = compose_task(task, meta, args.runs_dir / task["id"], out_mp4, fps=args.fps)
        print(f"[OK] {task['id']} -> {out_mp4} ({res['total_dur']:.2f}s)")
        return 0

    # --all: compose every task with both orbit & egolite clips present
    results: list[dict[str, Any]] = []
    task_clips: list[Path] = []
    for task in tasks:
        tdir = args.runs_dir / str(task["id"])
        ov, _ = _find_side_recording(tdir, "orbit")
        ev, _ = _find_side_recording(tdir, "egolite")
        if ov is None or ev is None:
            print(f"[SKIP] {task['id']}: missing orbit/egolite recording in {tdir}")
            continue
        out_mp4 = args.out_dir / f"{task['id']}_orbit_vs_egolite.mp4"
        res = compose_task(task, meta, tdir, out_mp4, fps=args.fps)
        results.append(res)
        task_clips.append(out_mp4)
        print(f"[OK] {task['id']} -> {out_mp4} ({res['total_dur']:.2f}s)")

    if not task_clips:
        print(f"ERROR: no complete task recording pairs found in {args.runs_dir}", file=sys.stderr)
        return 1

    intro_mp4 = encode_still_card(render_intro_card(tasks, meta), INTRO_DUR_SEC, args.fps, args.out_dir / "intro.mp4")
    outro_mp4 = encode_still_card(
        render_outro_card(results, meta, DEFAULT_BENCH_PATH),
        OUTRO_DUR_SEC,
        args.fps,
        args.out_dir / "outro.mp4",
    )
    full_mp4 = concat_videos([intro_mp4, *task_clips, outro_mp4], args.out_dir / "orbit_vs_egolite_full.mp4")
    info = probe_video(full_mp4)
    dur = info["duration"] if info and info.get("duration") else 0.0
    print(f"[OK] Full video -> {full_mp4} ({WIDTH}x{HEIGHT}, {dur:.2f}s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
