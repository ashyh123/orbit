"""Lightweight Space-style verification suite (`--mode verify`) for Orbit.

Standard library only. Supports both isolated seeded-profile runs (default,
with `ORBIT_DEV_VERIFY=1` and 3 pre-seeded Spaces) and non-destructive `--live`
runs against an already-running Orbit instance.
"""

from __future__ import annotations

import argparse
import base64
import datetime
import json
import os
import pathlib
import re
import shutil
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import zlib
from dataclasses import dataclass, field
from typing import Any, Callable

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from _harness_common import screen_is_locked  # noqa: E402
from agent_fixtures import FixtureServer

from .client import (
    ROOT,
    SUPPORT_DIR,
    CheckFailed,
    HarnessError,
    McpClient,
    OrbitAppRunner,
    ensure_tab,
    find_ref,
    parse_tab_id,
    require_ok,
    result_image_b64,
    result_text,
)
from .stats import compare_benchmarks, format_compare_table, summarize_samples

PROTOCOL = 1
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
JPEG_SOI = b"\xff\xd8"

OK = "ok"
FAILED = "FAIL"
SKIPPED = "skip"

COOKIE_PATH = "/cookie"
COOKIE_NONE_MARKER = "COOKIE_VAL=NONE"
LOCATOR_OUT_EXPR = "document.getElementById('locator-out').textContent"
API_ECHO_PATH = "/api/echo"
SUBMIT_FORM_LABEL = "Submit Form"
TAKE_OVER_TOOL = "take_over"
BOGUS_TAKEOVER_TAB_ID = "t999999"
NONEXISTENT_TAKEOVER_SPACE_ID = "999999"

ALL_SUITES = ("agent", "space", "defect")

_RUST_TOOL_NAME_RE = re.compile(r'Tool\s*\{\s*name:\s*"([^"]+)"')


def _parse_rust_tool_names() -> set[str]:
    tools_rs = ROOT / "crates" / "orbit-agent" / "src" / "tools.rs"
    text = tools_rs.read_text(encoding="utf-8")
    return set(_RUST_TOOL_NAME_RE.findall(text))

PERF_METRIC_KEYS = (
    "snapshot_cached",
    "snapshot_uncached",
    "click",
    "screenshot_png",
    "script_parallel_4",
    "space_switch",
    "overview_toggle",
)


class SkipCheck(Exception):
    """Raised when a verify check is intentionally skipped (e.g. in --live mode)."""


class CliError(Exception):
    """Error returned by Orbit's `cli.sock` control protocol."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class CliClient:
    """Newline-delimited JSON client for Orbit's `cli.sock` (`AF_UNIX`)."""

    def __init__(self, sock_path: pathlib.Path | str, timeout: float = 10.0) -> None:
        self._sock_path = str(sock_path)
        self._timeout = timeout
        self._sock: socket.socket | None = None
        self._rfile: Any = None
        self._next_id = 1
        self._lock = threading.Lock()

    def connect(self) -> "CliClient":
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self._timeout)
        try:
            sock.connect(self._sock_path)
        except Exception:
            sock.close()
            raise
        self._sock = sock
        self._rfile = sock.makefile("rb")
        return self

    def close(self) -> None:
        if self._rfile is not None:
            try:
                self._rfile.close()
            except OSError:
                pass
            self._rfile = None
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None

    def __enter__(self) -> "CliClient":
        return self.connect()

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()

    def call(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        timeout: float | None = None,
    ) -> Any:
        with self._lock:
            if self._sock is None or self._rfile is None:
                raise HarnessError("CliClient not connected")
            req_id = self._next_id
            self._next_id += 1
            payload = {
                "id": req_id,
                "method": method,
                "params": params if params is not None else {},
            }
            wire = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
            prev_timeout = self._sock.gettimeout()
            if timeout is not None:
                self._sock.settimeout(timeout)
            try:
                self._sock.sendall(wire)
                raw = self._rfile.readline()
            finally:
                if timeout is not None:
                    self._sock.settimeout(prev_timeout)

        if not raw:
            raise HarnessError(f"cli.sock closed before answering {method}")
        reply = json.loads(raw.decode("utf-8"))
        if "error" in reply and reply["error"] is not None:
            err = reply["error"]
            raise CliError(
                str(err.get("code", "failed")),
                str(err.get("message", "unknown error")),
            )
        return reply.get("result")

    def hello(self, client_name: str = "orbit-verify", client_version: str = "0.1.0") -> Any:
        return self.call(
            "hello",
            {
                "protocol": PROTOCOL,
                "client": {"name": client_name, "version": client_version},
            },
        )

    def supports_dev_verify(self) -> bool:
        try:
            res = self.call("dev_verify_state", {})
            return isinstance(res, dict) and "pid" in res
        except CliError as exc:
            if exc.code == "unknown_method":
                return False
            return False
        except OSError:
            return False


def _paeth_predictor(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def analyze_png_rgb(raw: bytes) -> dict[str, Any]:
    """Pure-stdlib PNG decoder & RGB stats analyzer (8-bit RGB/RGBA, filters 0-4)."""
    if len(raw) < 8 or raw[:8] != PNG_MAGIC:
        raise ValueError("Invalid PNG signature")

    pos = 8
    width = 0
    height = 0
    bit_depth = 0
    color_type = -1
    interlace = 0
    idat_chunks: list[bytes] = []

    while pos + 8 <= len(raw):
        chunk_len, chunk_type = struct.unpack(">I4s", raw[pos : pos + 8])
        data_start = pos + 8
        data_end = data_start + chunk_len
        if data_end + 4 > len(raw):
            raise ValueError(f"Truncated PNG chunk {chunk_type!r}")
        chunk_data = raw[data_start:data_end]
        pos = data_end + 4

        if chunk_type == b"IHDR":
            if chunk_len != 13:
                raise ValueError(f"Invalid IHDR length: {chunk_len}")
            width, height, bit_depth, color_type, _comp, _filt, interlace = struct.unpack(
                ">IIBBBBB", chunk_data
            )
        elif chunk_type == b"IDAT":
            idat_chunks.append(chunk_data)
        elif chunk_type == b"IEND":
            break

    if width <= 0 or height <= 0:
        raise ValueError("Missing or empty IHDR")
    if bit_depth != 8:
        raise ValueError(f"Unsupported PNG bit depth: {bit_depth}")
    if color_type == 2:
        bpp = 3
    elif color_type == 6:
        bpp = 4
    else:
        raise ValueError(f"Unsupported PNG color type: {color_type}")
    if interlace != 0:
        raise ValueError(f"Unsupported interlaced PNG: {interlace}")

    inflated = zlib.decompress(b"".join(idat_chunks))
    stride = width * bpp
    expected_len = height * (1 + stride)
    if len(inflated) < expected_len:
        raise ValueError(f"Decompressed PNG too short: {len(inflated)} < {expected_len}")

    # Subsample rows/cols for stats if image is very large while keeping full unfilter accuracy.
    total_pixels = width * height
    step_y = 1 if total_pixels <= 250_000 else 2
    step_x = 1 if total_pixels <= 250_000 else 2

    sum_r = 0.0
    sum_g = 0.0
    sum_b = 0.0
    sum_r2 = 0.0
    sum_g2 = 0.0
    sum_b2 = 0.0
    count = 0

    prev_row = bytearray(stride)
    offset = 0
    for y in range(height):
        filt = inflated[offset]
        offset += 1
        scan = inflated[offset : offset + stride]
        offset += stride

        if filt == 0:
            cur_row = bytearray(scan)
        elif filt == 1:
            cur_row = bytearray(stride)
            for i in range(stride):
                a = cur_row[i - bpp] if i >= bpp else 0
                cur_row[i] = (scan[i] + a) & 0xFF
        elif filt == 2:
            cur_row = bytearray(stride)
            for i in range(stride):
                cur_row[i] = (scan[i] + prev_row[i]) & 0xFF
        elif filt == 3:
            cur_row = bytearray(stride)
            for i in range(stride):
                a = cur_row[i - bpp] if i >= bpp else 0
                b = prev_row[i]
                cur_row[i] = (scan[i] + ((a + b) >> 1)) & 0xFF
        elif filt == 4:
            cur_row = bytearray(stride)
            for i in range(stride):
                a = cur_row[i - bpp] if i >= bpp else 0
                b = prev_row[i]
                c = prev_row[i - bpp] if i >= bpp else 0
                cur_row[i] = (scan[i] + _paeth_predictor(a, b, c)) & 0xFF
        else:
            raise ValueError(f"Unknown PNG filter type: {filt}")

        if y % step_y == 0:
            for x in range(0, width, step_x):
                idx = x * bpp
                r = cur_row[idx]
                g = cur_row[idx + 1]
                b = cur_row[idx + 2]
                sum_r += r
                sum_g += g
                sum_b += b
                sum_r2 += r * r
                sum_g2 += g * g
                sum_b2 += b * b
                count += 1

        prev_row = cur_row

    if count == 0:
        raise ValueError("No pixels sampled from PNG")

    mean_r = sum_r / count
    mean_g = sum_g / count
    mean_b = sum_b / count
    var_r = max(0.0, (sum_r2 / count) - (mean_r * mean_r))
    var_g = max(0.0, (sum_g2 / count) - (mean_g * mean_g))
    var_b = max(0.0, (sum_b2 / count) - (mean_b * mean_b))
    variance = (var_r + var_g + var_b) / 3.0
    is_blank = variance < 1.0

    return {
        "width": width,
        "height": height,
        "mean_r": round(mean_r, 2),
        "mean_g": round(mean_g, 2),
        "mean_b": round(mean_b, 2),
        "variance": round(variance, 2),
        "is_blank": is_blank,
    }


def analyze_jpeg_header(raw: bytes) -> dict[str, Any]:
    """Pure-stdlib JPEG header validator and SOF0/SOF2 dimension parser."""
    if len(raw) < 4 or raw[:2] != JPEG_SOI:
        raise ValueError("Invalid JPEG SOI marker")

    pos = 2
    n = len(raw)
    while pos < n:
        if raw[pos] != 0xFF:
            raise ValueError(f"Expected JPEG marker prefix 0xFF at offset {pos}")
        while pos < n and raw[pos] == 0xFF:
            pos += 1
        if pos >= n:
            break
        marker = raw[pos]
        pos += 1

        # Standalone markers without length field
        if marker in (0xD8, 0xD9, 0x01) or (0xD0 <= marker <= 0xD7):
            if marker == 0xD9:
                break
            continue

        if pos + 2 > n:
            raise ValueError("Truncated JPEG segment length")
        seg_len = struct.unpack(">H", raw[pos : pos + 2])[0]
        if seg_len < 2 or pos + seg_len > n:
            raise ValueError(f"Invalid JPEG segment length {seg_len} for marker 0x{marker:02x}")

        if marker in (0xC0, 0xC2):
            if seg_len < 7:
                raise ValueError("Truncated JPEG SOF segment")
            height, width = struct.unpack(">HH", raw[pos + 3 : pos + 7])
            if width <= 0 or height <= 0:
                raise ValueError(f"Invalid JPEG dimensions: {width}x{height}")
            return {
                "width": width,
                "height": height,
                "aspect": round(width / height, 4),
                "bytes": len(raw),
            }

        if marker == 0xDA:
            # Start of Scan; SOF must precede SOS in valid JPEGs.
            break
        pos += seg_len

    raise ValueError("No SOF0/SOF2 frame header found in JPEG")


def sample_orbit_resources(root_pid: int | None) -> dict[str, Any]:
    """Sample process-tree RSS and orphan `orbit __session-host` count via `ps`."""
    try:
        out = subprocess.check_output(
            ["ps", "-axo", "pid=,ppid=,rss=,command="],
            text=True,
            timeout=5,
        )
    except Exception:
        return {
            "root_pid": root_pid,
            "total_rss_mb": 0.0,
            "proc_count": 0,
            "orphan_session_hosts": 0,
        }

    procs: dict[int, tuple[int, int, str]] = {}
    children: dict[int, list[int]] = {}
    orphan_session_hosts = 0

    for line in out.splitlines():
        parts = line.strip().split(None, 3)
        if len(parts) < 4:
            continue
        try:
            pid = int(parts[0])
            ppid = int(parts[1])
            rss_kb = int(parts[2])
        except ValueError:
            continue
        cmd = parts[3]
        procs[pid] = (ppid, rss_kb, cmd)
        children.setdefault(ppid, []).append(pid)
        if "__session-host" in cmd and "orbit" in cmd:
            orphan_session_hosts += 1

    if root_pid is None:
        return {
            "root_pid": None,
            "total_rss_mb": 0.0,
            "proc_count": 0,
            "orphan_session_hosts": orphan_session_hosts,
        }

    visited: set[int] = set()
    stack = [root_pid]
    total_rss_kb = 0
    while stack:
        cur = stack.pop()
        if cur in visited or cur not in procs:
            continue
        visited.add(cur)
        total_rss_kb += procs[cur][1]
        for child in children.get(cur, ()):
            if child not in visited:
                stack.append(child)

    return {
        "root_pid": root_pid,
        "total_rss_mb": round(total_rss_kb / 1024.0, 2),
        "proc_count": len(visited),
        "orphan_session_hosts": orphan_session_hosts,
    }


def default_seed_files() -> dict[str, str]:
    """Build deterministic `ui-preferences.json` for 3 seeded Spaces."""
    ui_prefs = {
        "version": 1,
        "current_space": 0,
        "spaces": [
            {"id": 1, "name": "Personal"},
            {"id": 2, "name": "Work", "profile": "work-profile"},
            {"id": 3, "name": "Private", "profile": "private-profile"},
        ],
    }
    return {
        "ui-preferences.json": json.dumps(ui_prefs, indent=2),
    }


def _locate_cli(bundle: pathlib.Path) -> pathlib.Path:
    candidates = [
        bundle.resolve() / "Contents/MacOS/orbit",
        ROOT / "target/debug/orbit",
    ]
    for path in candidates:
        if path.exists():
            return path
    which = shutil.which("orbit")
    if which:
        return pathlib.Path(which)
    raise HarnessError(
        f"Orbit CLI not found in {candidates[0]} or {candidates[1]}. Run `just bundle` first."
    )


def _default_cli_socket_path() -> pathlib.Path | None:
    override = os.environ.get("ORBIT_DEV_CLI_SOCKET")
    if override:
        return pathlib.Path(override)
    home = os.environ.get("HOME")
    if not home:
        return None
    return pathlib.Path(home) / SUPPORT_DIR / "cli.sock"


@dataclass
class VerifyContext:
    mcp: McpClient
    srv: FixtureServer
    cli: CliClient | None
    app: OrbitAppRunner | None
    cli_bin: pathlib.Path
    live: bool
    profile: str
    max_rss_growth_mb: float
    root_pid: int | None = None
    metrics: dict[str, list[float]] = field(default_factory=dict)
    metric_bytes: dict[str, list[int]] = field(default_factory=dict)
    resources: dict[str, Any] = field(default_factory=dict)

    def record_metric(self, name: str, elapsed_ms: float, raw_bytes: int | None = None) -> None:
        self.metrics.setdefault(name, []).append(elapsed_ms)
        if raw_bytes is not None:
            self.metric_bytes.setdefault(name, []).append(raw_bytes)


def _poll_until(
    fn: Callable[[], Any],
    predicate: Callable[[Any], bool],
    timeout: float = 10.0,
    interval: float = 0.1,
    label: str = "condition",
) -> Any:
    deadline = time.monotonic() + timeout
    last_val: Any = None
    while time.monotonic() < deadline:
        last_val = fn()
        if predicate(last_val):
            return last_val
        time.sleep(interval)
    raise CheckFailed(f"Timed out waiting for {label} (last={last_val!r})")


def _close_tab_quietly(mcp: McpClient, tab_id: str) -> None:
    try:
        mcp.call_tool("close_tab", {"tab": tab_id})
    except Exception:
        pass


# ---------------------------------------------------------------------------
# Suite: agent
# ---------------------------------------------------------------------------


def check_agent_tools_list_parity(ctx: VerifyContext) -> None:
    expected = _parse_rust_tool_names()
    tools = ctx.mcp.list_tools()
    actual = {t["name"] for t in tools if isinstance(t, dict) and "name" in t}
    if actual != expected:
        missing = sorted(expected - actual)
        extra = sorted(actual - expected)
        raise CheckFailed(f"MCP tools/list parity mismatch: missing={missing} extra={extra}")

    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    with McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env) as slim_mcp:
        slim_mcp.initialize(client_name="orbit-verify-slim")
        slim_tools = slim_mcp.list_tools()
        slim_names = {t["name"] for t in slim_tools if isinstance(t, dict) and "name" in t}
        expected_slim = {"script", "open", "snapshot", "read", "hand_off", "wait_for_control", "release"}
        if slim_names != expected_slim:
            raise CheckFailed(f"MCP --slim tools/list mismatch: got {sorted(slim_names)}")
        slim_bytes = len(json.dumps({"tools": slim_tools}).encode("utf-8"))
        if slim_bytes >= 15000:
            raise CheckFailed(f"MCP --slim tools/list payload too large: {slim_bytes}B")
        res = slim_mcp.call_tool("script", {"code": "1 + 2"})[0]
        if "3" not in require_ok(res, "slim script"):
            raise CheckFailed(f"Unexpected slim script output: {res!r}")


def check_agent_core_interaction(ctx: VerifyContext) -> None:
    ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    snap_res, _, _ = ctx.mcp.call_tool("snapshot")
    snap = require_ok(snap_res, "snapshot /basic")
    ref_name = find_ref(snap, "Name")
    ref_email = find_ref(snap, "Email")
    ref_role = find_ref(snap, "Role")
    ref_submit = find_ref(snap, SUBMIT_FORM_LABEL)

    require_ok(ctx.mcp.call_tool("type", {"ref": ref_name, "text": "Ada", "clear": True})[0], "type name")
    require_ok(
        ctx.mcp.call_tool("type", {"ref": ref_email, "text": "ada@orbit.dev", "clear": True})[0],
        "type email",
    )
    require_ok(ctx.mcp.call_tool("select", {"ref": ref_role, "values": ["admin"]})[0], "select role")
    click_res, click_ms, _ = ctx.mcp.call_tool("click", {"ref": ref_submit})
    require_ok(click_res, "click submit")
    ctx.record_metric("click", click_ms)

    read_txt = require_ok(ctx.mcp.call_tool("read")[0], "read /basic")
    if "Submitted: Ada | ada@orbit.dev | admin" not in read_txt:
        raise CheckFailed(f"Expected form submission text in read output:\n{read_txt}")

    # Batch + SPA async wait
    ensure_tab(ctx.mcp, ctx.srv.url("/spa"))
    spa_snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /spa")
    load_ref = find_ref(spa_snap, "Load Async")
    batch_res, _, _ = ctx.mcp.call_tool(
        "batch",
        {
            "steps": [
                {"tool": "click", "args": {"ref": load_ref}},
                {"tool": "wait", "args": {"for": "text", "value": "Ready Now", "timeout_ms": 5000}},
            ],
            "then_snapshot": True,
        },
    )
    batch_txt = require_ok(batch_res, "batch /spa")
    if "Ready Now" not in batch_txt:
        raise CheckFailed(f"Expected 'Ready Now' in batch then_snapshot:\n{batch_txt[:600]}")


def check_agent_snapshot_refs_and_names(ctx: VerifyContext) -> None:
    """Scoped snapshots keep earlier refs; image-only links are named from img alt."""
    ensure_tab(ctx.mcp, ctx.srv.url("/snapshot-refs"))
    full = require_ok(ctx.mcp.call_tool("snapshot", {"scope": "full"})[0], "full snapshot /snapshot-refs")
    # Name from content: decorative (alt="", aria-hidden) images are skipped.
    find_ref(full, '"Orbit Wordmark Fixture Tagline"', role="link")
    find_ref(full, '"Figure Caption Image"', role="link")
    deep_ref = find_ref(full, "Deep Action")
    remove_ref = find_ref(full, "Remove Doomed")
    doomed_ref = find_ref(full, "Doomed Action")

    # Neither a viewport nor a selector snapshot may invalidate refs it did not see.
    require_ok(ctx.mcp.call_tool("snapshot")[0], "viewport snapshot /snapshot-refs")
    header = require_ok(
        ctx.mcp.call_tool("snapshot", {"selector": "#site-header"})[0],
        "selector snapshot /snapshot-refs",
    )
    if "Deep Action" in header:
        raise CheckFailed(f"Selector snapshot leaked content outside #site-header:\n{header}")
    require_ok(ctx.mcp.call_tool("click", {"ref": deep_ref})[0], "click ref from earlier full snapshot")
    _poll_until(
        lambda: result_text(ctx.mcp.call_tool("read")[0]),
        lambda txt: "Deep Clicked" in txt,
        timeout=5.0,
        label="Deep Clicked after click",
    )

    # A ref whose element left the page still answers stale_ref.
    require_ok(ctx.mcp.call_tool("click", {"ref": remove_ref})[0], "click Remove Doomed")
    require_ok(ctx.mcp.call_tool("snapshot", {"selector": "#site-header"})[0], "snapshot after removal")
    gone_res = ctx.mcp.call_tool("click", {"ref": doomed_ref})[0]
    if not gone_res.get("isError") or "stale_ref" not in result_text(gone_res):
        raise CheckFailed(f"Expected stale_ref clicking a removed element, got: {gone_res!r}")


def check_agent_script_and_parallel(ctx: VerifyContext) -> None:
    urls = [
        ctx.srv.url("/basic"),
        ctx.srv.url("/page2"),
        ctx.srv.url("/spa"),
        ctx.srv.url("/long"),
    ]
    code = f"""
const urls = {json.dumps(urls)};
const pages = await Promise.all(urls.map(u => orbit.open(u)));
try {{
  const snaps = await Promise.all(pages.map(p => p.snapshot()));
  return JSON.stringify(snaps.map(s => s.length));
}} finally {{
  await Promise.all(pages.map(p => p.close().catch(() => null)));
}}
"""
    res, elapsed_ms, raw_bytes = ctx.mcp.call_tool("script", {"code": code}, timeout=30.0)
    txt = require_ok(res, "script parallel 4 tabs")
    ctx.record_metric("script_parallel_4", elapsed_ms, raw_bytes)
    try:
        lengths = json.loads(txt)
    except Exception as exc:
        raise CheckFailed(f"script_parallel_4 returned invalid JSON: {txt!r}") from exc
    if not isinstance(lengths, list) or len(lengths) != 4 or any(n <= 0 for n in lengths):
        raise CheckFailed(f"Expected 4 non-empty snapshots from parallel script, got: {lengths!r}")


def check_agent_safety_and_edge_flows(ctx: VerifyContext) -> None:
    # 1. Secret fields must never leak into snapshots.
    ensure_tab(ctx.mcp, ctx.srv.url("/secrets"))
    secret_snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /secrets")
    for secret in ("s3cr3t-pass", "987654", "4111222233334444"):
        if secret in secret_snap:
            raise CheckFailed(f"Secret value {secret!r} leaked into snapshot:\n{secret_snap}")

    # 2. TOCTOU click must re-read live geometry after hover-triggered 150ms shift.
    ensure_tab(ctx.mcp, ctx.srv.url("/toctou"))
    toctou_snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /toctou")
    real_ref = find_ref(toctou_snap, "Real Target")
    require_ok(ctx.mcp.call_tool("hover", {"ref": real_ref})[0], "hover /toctou")
    # Fixture shifts #moving-btn 150ms after mouseenter; wait past shift to test TOCTOU protection.
    time.sleep(0.22)
    require_ok(ctx.mcp.call_tool("click", {"ref": real_ref})[0], "click /toctou")
    toctou_txt = require_ok(ctx.mcp.call_tool("read")[0], "read /toctou")
    if "HIT_REAL" not in toctou_txt or "HIT_DECOY" in toctou_txt:
        raise CheckFailed(f"TOCTOU click failed (expected HIT_REAL only): {toctou_txt!r}")

    # 3. <input type="file"> role/non-blocking guard (dialog alert tested in phase7b/scale-and-unicode).
    ensure_tab(ctx.mcp, ctx.srv.url("/traps"))
    require_ok(
        ctx.mcp.call_tool(
            "eval",
            {
                "expression": (
                    "const f = document.getElementById('trap-file');"
                    "f.style.display = 'inline-block';"
                    "f.setAttribute('aria-label', 'Direct File Input');"
                    "true"
                )
            },
        )[0],
        "reveal trap-file input",
    )
    traps_snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /traps")
    file_line = next((line for line in traps_snap.splitlines() if "Direct File Input" in line), "")
    if not file_line or "textbox" in file_line:
        raise CheckFailed(f"Expected <input type='file'> as button (not textbox): {file_line!r}")
    find_ref(traps_snap, "Direct File Input", role="button")
    pick_ref = find_ref(traps_snap, "Pick File")
    require_ok(ctx.mcp.call_tool("click", {"ref": pick_ref}, timeout=10.0)[0], "click Pick File")
    eval_txt = require_ok(ctx.mcp.call_tool("eval", {"expression": "1 + 1"}, timeout=10.0)[0], "eval after file chooser")
    if "2" not in eval_txt:
        raise CheckFailed(f"eval(1+1) after file chooser click failed: {eval_txt!r}")

    # 4. Shadow DOM, same-origin iframe, and cross-origin OOPIF must all surface in snapshot.
    ensure_tab(ctx.mcp, ctx.srv.url("/iframe-shadow"))
    frame_snap = require_ok(
        ctx.mcp.call_tool("snapshot", {"interactive": False})[0],
        "snapshot /iframe-shadow",
    )
    for label in ("Shadow Action", "Same Origin Iframe", "Cross Origin OOPIF"):
        if label not in frame_snap:
            raise CheckFailed(f"Missing {label!r} in /iframe-shadow snapshot:\n{frame_snap}")


def _resolve_takeover_target(mcp_take: McpClient) -> tuple[str, str]:
    """Query `spaces` and validate the target `(space_id, window_id)` pair."""
    spaces_res, _, _ = mcp_take.call_tool("spaces")
    spaces_txt = require_ok(spaces_res, "take_over spaces")
    m_space_win = re.search(r"\(id (\d+);[^)]*window (w\d+)\)", spaces_txt)
    if not m_space_win:
        raise CheckFailed(
            f"Expected spaces output to include space id and window_id (e.g. 'window w1'):\n{spaces_txt}"
        )
    target_space_id, target_window_id = m_space_win.group(1), m_space_win.group(2)
    structured = spaces_res.get("structuredContent")
    if not isinstance(structured, dict):
        return target_space_id, target_window_id
    if not structured.get("windows"):
        raise CheckFailed(f"Expected non-empty 'windows' in spaces structuredContent: {structured!r}")
    if not any(s.get("window_id") == target_window_id for s in structured.get("spaces", [])):
        raise CheckFailed(f"Expected window_id={target_window_id!r} in spaces entries: {structured!r}")
    return target_space_id, target_window_id


def _verify_taken_over_session(
    ctx: VerifyContext,
    mcp_take: McpClient,
) -> None:
    """Exercise snapshot/click/screenshot, close_tab, and clean switch_space detach while taken over."""
    open_txt = require_ok(
        mcp_take.call_tool("open", {"url": ctx.srv.url("/basic"), "new_tab": True})[0],
        "take_over open /basic",
    )
    agent_tab = parse_tab_id(open_txt)
    snap = require_ok(
        mcp_take.call_tool("snapshot", {"tab": agent_tab})[0],
        "take_over snapshot /basic",
    )
    if SUBMIT_FORM_LABEL not in snap:
        raise CheckFailed(f"take_over snapshot missing expected content:\n{snap}")

    submit_ref = find_ref(snap, SUBMIT_FORM_LABEL)
    require_ok(
        mcp_take.call_tool("click", {"tab": agent_tab, "ref": submit_ref})[0],
        "take_over click Submit Form (TakeOverOverlay)",
    )

    ss_res, _, _ = mcp_take.call_tool("screenshot", {"tab": agent_tab})
    require_ok(ss_res, "take_over screenshot")
    b64, mime = result_image_b64(ss_res)
    raw = base64.b64decode(b64) if b64 else b""
    if not raw.startswith((PNG_MAGIC, JPEG_SOI)):
        raise CheckFailed(f"take_over screenshot invalid bytes (mime={mime}, len={len(raw)})")

    require_ok(
        mcp_take.call_tool("close_tab", {"tab": agent_tab})[0],
        "take_over close agent-opened tab",
    )

    require_ok(
        mcp_take.call_tool(
            "switch_space", {"space": "Agents", "reason": "clean detach from taken-over space"}
        )[0],
        "switch_space detaches cleanly from taken-over window",
    )


def _verify_takeover_bogus_tab_id_fails(
    mcp_take: McpClient,
    space_id: str,
    window_id: str,
) -> None:
    """Verify `take_over` with a bogus `tab_id` on an unclaimed space fails with `isError=True`."""
    res, _, _ = mcp_take.call_tool(
        TAKE_OVER_TOOL,
        {
            "reason": "Verify bogus tab_id rejected",
            "window_id": window_id,
            "space_id": space_id,
            "tab_id": BOGUS_TAKEOVER_TAB_ID,
        },
    )
    if not res.get("isError"):
        raise CheckFailed(
            f"Expected {TAKE_OVER_TOOL} with bogus tab_id={BOGUS_TAKEOVER_TAB_ID!r} to fail, got: {res!r}"
        )


def _assert_takeover_tab_showing(take_res: dict[str, Any], take_txt: str, tab_id: str) -> None:
    """Assert `take_over` output reports `tab_id` as showing in text and structuredContent."""
    if not re.search(rf"^\s*-\s+{re.escape(tab_id)}\b[^:\n]*\bshowing\b", take_txt, re.MULTILINE):
        raise CheckFailed(
            f"Expected {TAKE_OVER_TOOL} text to report {tab_id!r} as showing:\n{take_txt}"
        )
    structured = take_res.get("structuredContent")
    if not isinstance(structured, dict):
        return
    tabs = structured.get("tabs")
    if not isinstance(tabs, list):
        return
    if not any(
        isinstance(t, dict) and t.get("id") == tab_id and t.get("showing") is True for t in tabs
    ):
        raise CheckFailed(
            f"Expected {TAKE_OVER_TOOL} structuredContent to report {tab_id!r} showing: {structured!r}"
        )


def _verify_takeover_explicit_tab_id(
    mcp_take: McpClient,
    space_id: str,
    window_id: str,
) -> str:
    """Verify `take_over` with a valid explicit `tab_id` on an unclaimed space succeeds."""
    require_ok(
        mcp_take.call_tool(
            TAKE_OVER_TOOL,
            {
                "reason": "Discover existing tab_id before release",
                "window_id": window_id,
                "space_id": space_id,
            },
        )[0],
        "take_over initial probe for tab_id",
    )
    tabs_txt = require_ok(mcp_take.call_tool("tabs")[0], "tabs during takeover probe")
    existing_tab_id = parse_tab_id(tabs_txt)
    require_ok(
        mcp_take.call_tool("release", {"summary": "release before explicit tab_id takeover"})[0],
        "release after tab_id probe",
    )

    take_res, _, _ = mcp_take.call_tool(
        TAKE_OVER_TOOL,
        {
            "reason": "Verify explicit tab_id takeover",
            "window_id": window_id,
            "space_id": space_id,
            "tab_id": existing_tab_id,
        },
    )
    take_txt = require_ok(take_res, "take_over explicit tab_id on unclaimed space")
    _assert_takeover_tab_showing(take_res, take_txt, existing_tab_id)
    return existing_tab_id


def _verify_takeover_nonexistent_space_preserves_session(mcp_take: McpClient) -> None:
    """Verify invalid `take_over` space_id fails without detaching an active taken-over session."""
    res, _, _ = mcp_take.call_tool(
        TAKE_OVER_TOOL,
        {
            "reason": "Verify nonexistent space_id fails without detaching",
            "space_id": NONEXISTENT_TAKEOVER_SPACE_ID,
        },
    )
    if not res.get("isError"):
        raise CheckFailed(
            f"Expected {TAKE_OVER_TOOL} with space_id={NONEXISTENT_TAKEOVER_SPACE_ID!r} to fail, got: {res!r}"
        )
    require_ok(
        mcp_take.call_tool("tabs")[0],
        "tabs still succeeds after failed nonexistent space_id take_over",
    )


def check_agent_takeover_lifecycle(ctx: VerifyContext) -> None:
    if ctx.live or ctx.app is None or ctx.cli is None:
        raise SkipCheck("requires isolated mode with dev_verify")

    # Human Space validates `tab_id` targeting, preserves active takeover on bad `space_id`,
    # supports native NSView snapshot/screenshot/click (exercising TakeOverOverlay),
    # allows `close_tab` on the agent-opened tab, and detaches cleanly on `switch_space` / `release`.
    with ctx.app.mcp_client() as mcp_take:
        mcp_take.initialize(client_name="orbit-verify-takeover")
        target_space_id, target_window_id = _resolve_takeover_target(mcp_take)

        _verify_takeover_bogus_tab_id_fails(mcp_take, target_space_id, target_window_id)
        try:
            _verify_takeover_explicit_tab_id(mcp_take, target_space_id, target_window_id)
            _verify_takeover_nonexistent_space_preserves_session(mcp_take)
            _verify_taken_over_session(ctx, mcp_take)
        finally:
            try:
                mcp_take.call_tool("release", {"summary": "done verifying takeover"})
            except Exception:
                pass


def check_agent_phase7a_primitives(ctx: VerifyContext) -> None:
    with tempfile.TemporaryDirectory(prefix="orbit-p7a-") as tmp_dir:
        tmp_path = pathlib.Path(tmp_dir)
        sample_path = tmp_path / "sample.txt"
        sample_path.write_text("ORBIT_UPLOAD_PAYLOAD", encoding="utf-8")
        dl_path = tmp_path / "report.txt"
        blob_path = tmp_path / "blob.txt"

        # 1. File upload: direct <input type="file"> and intercepted file chooser
        ensure_tab(ctx.mcp, ctx.srv.url("/upload"))
        upload_snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /upload")
        direct_ref = find_ref(upload_snap, "Direct Upload")
        require_ok(
            ctx.mcp.call_tool("upload", {"ref": direct_ref, "files": [str(sample_path)]})[0],
            "upload direct file input",
        )
        upload_read = require_ok(ctx.mcp.call_tool("read")[0], "read /upload direct")
        if "uploaded:sample.txt:20" not in upload_read:
            raise CheckFailed(f"Direct upload status missing 'uploaded:sample.txt:20':\n{upload_read}")

        require_ok(
            ctx.mcp.call_tool(
                "eval",
                {"expression": "document.getElementById('upload-status').textContent = 'none'; true"},
            )[0],
            "reset /upload status",
        )
        btn_ref = find_ref(upload_snap, "Choose Via Button")
        require_ok(ctx.mcp.call_tool("click", {"ref": btn_ref})[0], "click Choose Via Button")
        require_ok(
            ctx.mcp.call_tool("upload", {"files": [str(sample_path)]})[0],
            "upload via intercepted file chooser",
        )
        chooser_read = require_ok(ctx.mcp.call_tool("read")[0], "read /upload chooser")
        if "uploaded:sample.txt:20" not in chooser_read:
            raise CheckFailed(
                f"Intercepted chooser upload status missing 'uploaded:sample.txt:20':\n{chooser_read}"
            )

        # 2. Download tracking & wait_for_download (HTTP attachment + blob: download via script Promise.all)
        download_url = ctx.srv.url("/download")
        dl_code = f"""
const p = await orbit.open({json.dumps(download_url)});
try {{
  const snap = await p.snapshot();
  const linkRef = findRef(snap, "Download File");
  const [dlRes] = await Promise.all([
    p.waitForDownload({{ save_as: {json.dumps(str(dl_path))}, timeout_ms: 15000 }}),
    p.click(linkRef),
  ]);
  const listRes = await orbit.downloads({{ limit: 20 }});
  const blobRef = findRef(snap, "Download Blob");
  const [blobRes] = await Promise.all([
    p.waitForDownload({{ save_as: {json.dumps(str(blob_path))}, timeout_ms: 15000 }}),
    p.click(blobRef),
  ]);
  return JSON.stringify({{ dlRes, listRes, blobRes }});
}} finally {{
  await p.close().catch(() => null);
}}
"""
        dl_script_res, _, _ = ctx.mcp.call_tool("script", {"code": dl_code}, timeout=35.0)
        dl_script_txt = require_ok(dl_script_res, "script /download")
        try:
            dl_payload = json.loads(dl_script_txt)
        except Exception as exc:
            raise CheckFailed(f"script /download returned invalid JSON: {dl_script_txt!r}") from exc

        if not dl_path.exists():
            raise CheckFailed(f"Expected downloaded file at {dl_path}, payload={dl_payload!r}")
        dl_content = dl_path.read_text(encoding="utf-8").strip()
        if dl_content != "ORBIT_DOWNLOAD_OK":
            raise CheckFailed(f"Unexpected report.txt content: {dl_content!r}")
        if "report.txt" not in str(dl_payload.get("listRes", "")):
            raise CheckFailed(f"downloads() output missing 'report.txt': {dl_payload.get('listRes')!r}")

        downloads_txt = require_ok(ctx.mcp.call_tool("downloads", {"limit": 20})[0], "downloads list")
        if "report.txt" not in downloads_txt:
            raise CheckFailed(f"MCP downloads tool output missing 'report.txt':\n{downloads_txt}")

        if not blob_path.exists():
            raise CheckFailed(f"Expected blob download at {blob_path}, payload={dl_payload!r}")
        blob_content = blob_path.read_text(encoding="utf-8").strip()
        if blob_content != "ORBIT_BLOB_OK":
            raise CheckFailed(f"Unexpected blob.txt content: {blob_content!r}")

        # 3. Coordinate mouse, drag_and_drop, container scroll, and key hold/combo
        ensure_tab(ctx.mcp, ctx.srv.url("/canvas-drag"))
        cd_snap = require_ok(
            ctx.mcp.call_tool("snapshot", {"interactive": False})[0],
            "snapshot /canvas-drag",
        )

        # 3a. mouse click + wheel on canvas
        pad_txt = require_ok(
            ctx.mcp.call_tool(
                "eval",
                {
                    "expression": (
                        "(() => { const r = document.getElementById('pad').getBoundingClientRect();"
                        " return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()"
                    )
                },
            )[0],
            "eval #pad bounding rect",
        )
        pad_pt = json.loads(pad_txt)
        require_ok(
            ctx.mcp.call_tool("mouse", {"action": "click", "x": pad_pt["x"], "y": pad_pt["y"]})[0],
            "mouse click #pad",
        )
        require_ok(
            ctx.mcp.call_tool(
                "mouse",
                {"action": "wheel", "x": pad_pt["x"], "y": pad_pt["y"], "delta_x": 0, "delta_y": 120},
            )[0],
            "mouse wheel #pad",
        )
        mouse_log = require_ok(
            ctx.mcp.call_tool("eval", {"expression": "document.getElementById('mouse-log').textContent"})[0],
            "eval #mouse-log",
        )
        if "click:" not in mouse_log or "wheel:" not in mouse_log:
            raise CheckFailed(f"Expected click: and wheel: in #mouse-log, got: {mouse_log!r}")

        # 3b. drag_and_drop
        src_ref = find_ref(cd_snap, "Drag Source")
        dst_ref = find_ref(cd_snap, "Drop Target")
        require_ok(
            ctx.mcp.call_tool("drag_and_drop", {"source_ref": src_ref, "target_ref": dst_ref})[0],
            "drag_and_drop source to target",
        )
        drag_status = require_ok(
            ctx.mcp.call_tool("eval", {"expression": "document.getElementById('drag-status').textContent"})[0],
            "eval #drag-status",
        )
        if "DROPPED" not in drag_status:
            raise CheckFailed(f"Expected #drag-status == DROPPED, got: {drag_status!r}")

        # 3c. Container scroll
        scroll_box_ref = find_ref(cd_snap, "Inner Scroll Box")
        require_ok(
            ctx.mcp.call_tool(
                "scroll",
                {"ref": scroll_box_ref, "direction": "down", "amount": 240},
            )[0],
            "container scroll #scroll-box",
        )

        def _read_scroll_top() -> float:
            raw = require_ok(
                ctx.mcp.call_tool(
                    "eval",
                    {"expression": "Number(document.getElementById('scroll-box').scrollTop)"},
                )[0],
                "eval #scroll-box.scrollTop",
            )
            return float(json.loads(raw))

        scroll_top = _poll_until(
            _read_scroll_top,
            lambda v: v > 0,
            timeout=2.0,
            interval=0.05,
        )
        if not scroll_top or scroll_top <= 0:
            raise CheckFailed(f"Expected #scroll-box.scrollTop > 0 after container scroll, got: {scroll_top!r}")

        # 3d. Key hold (down/press/up) and combo string
        require_ok(ctx.mcp.call_tool("press", {"key": "Shift", "action": "down"})[0], "press Shift down")
        require_ok(ctx.mcp.call_tool("press", {"key": "ArrowDown", "action": "press"})[0], "press ArrowDown")
        require_ok(ctx.mcp.call_tool("press", {"key": "Shift", "action": "up"})[0], "press Shift up")
        require_ok(ctx.mcp.call_tool("press", {"key": "Shift+ArrowDown"})[0], "press Shift+ArrowDown combo")
        key_log = require_ok(
            ctx.mcp.call_tool("eval", {"expression": "document.getElementById('key-log').textContent"})[0],
            "eval #key-log",
        )
        for expected_tok in ("down:Shift", "down:ArrowDown:true", "up:Shift"):
            if expected_tok not in key_log:
                raise CheckFailed(f"Expected {expected_tok!r} in #key-log, got: {key_log!r}")


def _try_parse_json(text: str) -> Any | None:
    try:
        return json.loads(text)
    except Exception:
        return None


def _popup_tab_id(item: Any) -> str | None:
    if isinstance(item, str):
        return item
    if isinstance(item, dict):
        tid = item.get("tab") or item.get("id") or item.get("tab_id")
        if isinstance(tid, str):
            return tid
    return None


def _extract_popup_tabs(click_txt: str) -> list[str]:
    parsed = _try_parse_json(click_txt)
    receipt = parsed.get("receipt") if isinstance(parsed, dict) else None
    popups = receipt.get("popups") if isinstance(receipt, dict) else None
    if isinstance(popups, list):
        return [tid for item in popups if (tid := _popup_tab_id(item)) is not None]
    if "popup" in click_txt.lower():
        return list(dict.fromkeys(re.findall(r"\b((?:w\d+-)?t\d+)\b", click_txt)))
    return []


def _has_dialog_receipt(alert_click_txt: str) -> bool:
    alert_parsed = _try_parse_json(alert_click_txt)
    if isinstance(alert_parsed, dict) and isinstance(alert_parsed.get("receipt"), dict):
        dlg = alert_parsed["receipt"].get("dialog")
        return dlg is not None and "inline-dialog-check" in json.dumps(dlg)
    return "inline-dialog-check" in alert_click_txt or "dialog" in alert_click_txt.lower()


def _verify_phase7b_popups_and_dialog(ctx: VerifyContext) -> None:
    opener_tab = ensure_tab(ctx.mcp, ctx.srv.url("/popup-opener"))
    opener_snap = require_ok(
        ctx.mcp.call_tool("snapshot", {"tab": opener_tab})[0],
        "snapshot /popup-opener",
    )
    open_popup_ref = find_ref(opener_snap, "Open OAuth Popup")
    alert_btn_ref = find_ref(opener_snap, "Trigger Inline Alert")

    popup_tabs: list[str] = []
    try:
        popup_click_res, _, _ = ctx.mcp.call_tool(
            "click", {"tab": opener_tab, "ref": open_popup_ref}
        )
        popup_click_txt = require_ok(popup_click_res, "click #open-popup")
        popup_tabs = _extract_popup_tabs(popup_click_txt)
        if not popup_tabs:
            raise CheckFailed(
                f"Expected receipt.popups to contain opened popup tab, got: {popup_click_txt!r}"
            )

        _poll_until(
            lambda: require_ok(
                ctx.mcp.call_tool(
                    "eval",
                    {
                        "tab": opener_tab,
                        "expression": "document.getElementById('msg').textContent",
                    },
                )[0],
                "eval #msg on /popup-opener",
            ),
            lambda txt: "hello-from-popup" in txt,
            timeout=10.0,
            interval=0.1,
            label="hello-from-popup via window.opener.postMessage",
        )
    finally:
        for ptab in popup_tabs:
            if ptab != opener_tab:
                _close_tab_quietly(ctx.mcp, ptab)

    alert_click_res, _, _ = ctx.mcp.call_tool("click", {"tab": opener_tab, "ref": alert_btn_ref})
    alert_click_txt = require_ok(alert_click_res, "click #alert-btn")
    if not _has_dialog_receipt(alert_click_txt):
        raise CheckFailed(
            f"Expected receipt.dialog with 'inline-dialog-check', got: {alert_click_txt!r}"
        )
    require_ok(
        ctx.mcp.call_tool("dialog", {"tab": opener_tab, "accept": True})[0],
        "dismiss inline alert dialog",
    )

    # A `target=_blank` link opens its tab without `window.open`; the click's
    # receipt must still name it.
    blank_ref = find_ref(
        require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": opener_tab})[0],
            "snapshot /popup-opener for blank link",
        ),
        "Open Blank Link",
    )
    blank_tabs: list[str] = []
    try:
        blank_click_txt = require_ok(
            ctx.mcp.call_tool("click", {"tab": opener_tab, "ref": blank_ref})[0],
            "click #blank-link",
        )
        blank_tabs = _extract_popup_tabs(blank_click_txt)
        if not blank_tabs:
            raise CheckFailed(
                f"Expected receipt.popups for a target=_blank link, got: {blank_click_txt!r}"
            )
    finally:
        for ptab in blank_tabs:
            if ptab != opener_tab:
                _close_tab_quietly(ctx.mcp, ptab)

    # A same-tab link must still report where the page went.
    same_ref = find_ref(
        require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": opener_tab})[0],
            "snapshot /popup-opener for same-tab link",
        ),
        "Go Same Tab",
    )
    same_click_txt = require_ok(
        ctx.mcp.call_tool("click", {"tab": opener_tab, "ref": same_ref})[0],
        "click #same-tab-link",
    )
    if "went to" not in same_click_txt or "/popup-child" not in same_click_txt:
        raise CheckFailed(
            f"Expected the click to report the page went to /popup-child, got: {same_click_txt!r}"
        )


def _verify_phase7b_wait_states(ctx: VerifyContext) -> None:
    wait_tab = ensure_tab(ctx.mcp, ctx.srv.url("/wait-states"))
    require_ok(
        ctx.mcp.call_tool(
            "wait",
            {
                "tab": wait_tab,
                "for": "selector",
                "value": "#delayed",
                "state": "visible",
                "timeout_ms": 5000,
            },
        )[0],
        "wait #delayed visible",
    )
    wait_snap = require_ok(
        ctx.mcp.call_tool("snapshot", {"tab": wait_tab})[0],
        "snapshot /wait-states",
    )
    hide_ref = find_ref(wait_snap, "Hide Target")
    require_ok(
        ctx.mcp.call_tool("click", {"tab": wait_tab, "ref": hide_ref})[0],
        "click #hide-me",
    )
    require_ok(
        ctx.mcp.call_tool(
            "wait",
            {
                "tab": wait_tab,
                "for": "selector",
                "value": "#vanish",
                "state": "detached",
                "timeout_ms": 5000,
            },
        )[0],
        "wait #vanish detached",
    )
    fn_wait_txt = require_ok(
        ctx.mcp.call_tool(
            "wait",
            {
                "tab": wait_tab,
                "for": "function",
                "value": "() => window.__readyVal === 42 ? window.__readyVal : false",
                "timeout_ms": 5000,
            },
        )[0],
        "wait function __readyVal",
    )
    fn_parsed = _try_parse_json(fn_wait_txt)
    if isinstance(fn_parsed, dict):
        if fn_parsed.get("happened") is not True or fn_parsed.get("value") != 42:
            raise CheckFailed(
                f"Expected wait(for=function) happened=true & value=42, got: {fn_parsed!r}"
            )
    elif "42" not in fn_wait_txt:
        raise CheckFailed(f"Expected value 42 in wait(for=function) output: {fn_wait_txt!r}")


def _verify_phase7b_contenteditable(ctx: VerifyContext) -> None:
    ce_tab = ensure_tab(ctx.mcp, ctx.srv.url("/contenteditable"))
    ce_snap = require_ok(
        ctx.mcp.call_tool("snapshot", {"tab": ce_tab})[0],
        "snapshot /contenteditable",
    )
    editor_ref = find_ref(ce_snap, "Rich Editor")
    require_ok(
        ctx.mcp.call_tool(
            "type",
            {
                "tab": ce_tab,
                "ref": editor_ref,
                "text": "orbit rich text",
                "clear": True,
            },
        )[0],
        "type into contenteditable Rich Editor",
    )
    _poll_until(
        lambda: require_ok(
            ctx.mcp.call_tool(
                "eval",
                {
                    "tab": ce_tab,
                    "expression": "document.getElementById('mirror').textContent",
                },
            )[0],
            "eval #mirror on /contenteditable",
        ),
        lambda txt: "orbit rich text" in txt and "initial text" not in txt,
        timeout=5.0,
        interval=0.1,
        label="#mirror updated with replacement text",
    )


def _release_quietly(mcp: McpClient, summary: str) -> None:
    try:
        mcp.call_tool("release", {"summary": summary})
    except Exception:
        pass


def check_agent_profile_isolation_matrix(ctx: VerifyContext) -> None:
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    # (a) `profile: "ephemeral"` is isolated from Main & sibling ephemeral sessions.
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_e1:
        mcp_e1.initialize(client_name="orbit-verify-eph-1")
        try:
            open_e1 = require_ok(
                mcp_e1.call_tool(
                    "open",
                    {"url": ctx.srv.url("/cookie?set=eph_session_1"), "profile": "ephemeral"},
                )[0],
                "eph-1 open /cookie?set",
            )
            tab_e1 = parse_tab_id(open_e1)
            require_ok(
                mcp_e1.call_tool(
                    "eval",
                    {
                        "tab": tab_e1,
                        "expression": "localStorage.setItem('iso_k', 'eph_v1'); localStorage.getItem('iso_k')",
                    },
                )[0],
                "eph-1 set localStorage",
            )
            _verify_isolated_second_session(ctx, cli_env, profile="ephemeral")
        finally:
            _release_quietly(mcp_e1, "cleanup eph-1")

    # (b) `profile: "isolated"` is also per-session ephemeral (zero cookie bleed across sessions).
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_i1:
        mcp_i1.initialize(client_name="orbit-verify-iso-1")
        try:
            open_i1 = require_ok(
                mcp_i1.call_tool(
                    "open",
                    {"url": ctx.srv.url("/cookie?set=iso_session_1"), "profile": "isolated"},
                )[0],
                "iso-1 open /cookie?set",
            )
            tab_i1 = parse_tab_id(open_i1)
            require_ok(
                mcp_i1.call_tool(
                    "eval",
                    {
                        "tab": tab_i1,
                        "expression": "localStorage.setItem('iso_k', 'iso_v1'); localStorage.getItem('iso_k')",
                    },
                )[0],
                "iso-1 set localStorage",
            )
            _verify_isolated_second_session(ctx, cli_env, profile="isolated")
        finally:
            _release_quietly(mcp_i1, "cleanup iso-1")

    # (c) `profile: "agents"` uses shared persistent `profiles::AGENTS` across sessions.
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_a1:
        mcp_a1.initialize(client_name="orbit-verify-agents-1")
        try:
            require_ok(
                mcp_a1.call_tool(
                    "open",
                    {"url": ctx.srv.url("/cookie?set=agents_shared_tok"), "profile": "agents"},
                )[0],
                "agents-1 open /cookie?set",
            )
        finally:
            _release_quietly(mcp_a1, "cleanup agents-1")
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_a2:
        mcp_a2.initialize(client_name="orbit-verify-agents-2")
        try:
            open_a2 = require_ok(
                mcp_a2.call_tool(
                    "open",
                    {"url": ctx.srv.url(COOKIE_PATH), "profile": "agents"},
                )[0],
                "agents-2 open /cookie",
            )
            tab_a2 = parse_tab_id(open_a2)
            read_a2 = require_ok(
                mcp_a2.call_tool("read", {"tab": tab_a2})[0],
                "agents-2 read /cookie",
            )
            if "COOKIE_VAL=agents_shared_tok" not in read_a2:
                raise CheckFailed(f"Persistent agents profile did not share cookie across sessions: {read_a2!r}")
            require_ok(
                mcp_a2.call_tool("cdp", {"tab": tab_a2, "method": "Network.clearBrowserCookies"})[0],
                "agents-2 clear cookies",
            )
        finally:
            _release_quietly(mcp_a2, "cleanup agents-2")


def _verify_isolated_second_session(
    ctx: VerifyContext, cli_env: dict[str, str], profile: str = "ephemeral"
) -> None:
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_s2:
        mcp_s2.initialize(client_name=f"orbit-verify-{profile}-2")
        try:
            open_s2 = require_ok(
                mcp_s2.call_tool(
                    "open",
                    {"url": ctx.srv.url(COOKIE_PATH), "profile": profile},
                )[0],
                f"{profile}-2 open /cookie",
            )
            tab_s2 = parse_tab_id(open_s2)
            read_s2 = require_ok(
                mcp_s2.call_tool("read", {"tab": tab_s2})[0],
                f"{profile}-2 read /cookie",
            )
            if COOKIE_NONE_MARKER not in read_s2:
                raise CheckFailed(f"Cookie leaked across {profile} sessions: {read_s2!r}")
            ls_s2 = require_ok(
                mcp_s2.call_tool(
                    "eval",
                    {"tab": tab_s2, "expression": "localStorage.getItem('iso_k')"},
                )[0],
                f"{profile}-2 read localStorage",
            )
            if "iso_v1" in ls_s2 or "eph_v1" in ls_s2:
                raise CheckFailed(f"localStorage leaked across {profile} sessions: {ls_s2!r}")
        finally:
            _release_quietly(mcp_s2, f"cleanup {profile}-2")


def check_agent_phase7b_reliability(ctx: VerifyContext) -> None:
    _verify_phase7b_popups_and_dialog(ctx)
    _verify_phase7b_wait_states(ctx)
    _verify_phase7b_contenteditable(ctx)
    check_agent_profile_isolation_matrix(ctx)


def _eval_text(mcp: McpClient, tab: str, expression: str, label: str) -> str:
    return require_ok(mcp.call_tool("eval", {"tab": tab, "expression": expression})[0], label)


def _verify_phase7c_locators(ctx: VerifyContext) -> str:
    loc_tab = ensure_tab(ctx.mcp, ctx.srv.url("/locators"))
    require_ok(
        ctx.mcp.call_tool("click", {"tab": loc_tab, "locator": "text=Shadow Action"})[0],
        "click locator text=Shadow Action without snapshot",
    )
    shadow_out = _eval_text(ctx.mcp, loc_tab, LOCATOR_OUT_EXPR, "eval #locator-out after Shadow Action")
    if "SHADOW_CLICKED" not in shadow_out:
        raise CheckFailed(f"Expected SHADOW_CLICKED after shadow locator click, got: {shadow_out!r}")

    # `strict` defaults to true, so omitting it must also report ambiguity.
    for strict_args in ({"strict": True}, {}):
        ambig_res, _, _ = ctx.mcp.call_tool(
            "click", {"tab": loc_tab, "locator": "text=Duplicate", **strict_args}
        )
        ambig_txt = result_text(ambig_res)
        if not ambig_res.get("isError") or (
            "ambiguous" not in ambig_txt.lower() and "multiple" not in ambig_txt.lower()
        ):
            raise CheckFailed(
                f"Expected ambiguity error for text=Duplicate {strict_args!r}, got isError={ambig_res.get('isError')!r} text={ambig_txt!r}"
            )

    require_ok(
        ctx.mcp.call_tool("click", {"tab": loc_tab, "locator": "text=Duplicate", "nth": 1})[0],
        "click locator text=Duplicate nth=1",
    )
    dup_out = _eval_text(ctx.mcp, loc_tab, LOCATOR_OUT_EXPR, "eval #locator-out after Duplicate nth=1")
    if "DUP_1" not in dup_out:
        raise CheckFailed(f"Expected DUP_1 after nth=1 click, got: {dup_out!r}")

    require_ok(
        ctx.mcp.call_tool(
            "click", {"tab": loc_tab, "locator": "role:button[name='Save Draft']"}
        )[0],
        "click locator role:button[name='Save Draft']",
    )
    save_out = _eval_text(ctx.mcp, loc_tab, LOCATOR_OUT_EXPR, "eval #locator-out after Save Draft")
    if "SAVE_DRAFT" not in save_out:
        raise CheckFailed(f"Expected SAVE_DRAFT after role locator click, got: {save_out!r}")

    require_ok(
        ctx.mcp.call_tool("click", {"tab": loc_tab, "locator": "href:/target-link"})[0],
        "click locator href:/target-link",
    )
    require_ok(
        ctx.mcp.call_tool(
            "wait", {"tab": loc_tab, "for": "url", "value": "/target-link", "timeout_ms": 5000}
        )[0],
        "wait navigation to /target-link",
    )
    return loc_tab


def _verify_phase7c_cdp(ctx: VerifyContext, loc_tab: str) -> None:
    # Do NOT call Browser.close here (it would terminate the browser under test);
    # verify non-page Browser.getVersion succeeds alongside Page.getNavigationHistory,
    # while malformed method names without a dot still fail.
    ver_cdp_txt = require_ok(
        ctx.mcp.call_tool("cdp", {"tab": loc_tab, "method": "Browser.getVersion"})[0],
        "cdp Browser.getVersion",
    )
    if "product" not in ver_cdp_txt and "protocolVersion" not in ver_cdp_txt:
        raise CheckFailed(f"Unexpected Browser.getVersion response: {ver_cdp_txt!r}")

    nav_cdp_txt = require_ok(
        ctx.mcp.call_tool("cdp", {"tab": loc_tab, "method": "Page.getNavigationHistory"})[0],
        "cdp Page.getNavigationHistory",
    )
    if "entries" not in nav_cdp_txt and "currentIndex" not in nav_cdp_txt:
        raise CheckFailed(f"Unexpected Page.getNavigationHistory response: {nav_cdp_txt!r}")

    bad_cdp, _, _ = ctx.mcp.call_tool("cdp", {"tab": loc_tab, "method": "InvalidNoDot"})
    if not bad_cdp.get("isError"):
        raise CheckFailed(
            f"Expected malformed cdp(InvalidNoDot) to fail, got: {result_text(bad_cdp)!r}"
        )


def _verify_secret_cookie_present(ck_get_txt: str) -> None:
    ck_parsed = _try_parse_json(ck_get_txt)
    if isinstance(ck_parsed, dict) and isinstance(ck_parsed.get("cookies"), list):
        secret_ck = next(
            (c for c in ck_parsed["cookies"] if isinstance(c, dict) and c.get("name") == "orbit_secret"),
            None,
        )
        if not secret_ck or secret_ck.get("value") != "httponly_val" or secret_ck.get("httpOnly") is not True:
            raise CheckFailed(f"Expected orbit_secret httpOnly=true cookie, got: {ck_parsed!r}")
    elif "orbit_secret" not in ck_get_txt or "httponly_val" not in ck_get_txt:
        raise CheckFailed(f"Missing orbit_secret in cookies get output: {ck_get_txt!r}")


def _verify_phase7c_cookies_and_state(ctx: VerifyContext) -> str:
    ck_tab = ensure_tab(ctx.mcp, ctx.srv.url("/cookies-state"))
    ck_get_txt = require_ok(
        ctx.mcp.call_tool("cookies", {"tab": ck_tab, "action": "get"})[0],
        "cookies get /cookies-state",
    )
    _verify_secret_cookie_present(ck_get_txt)

    _eval_text(
        ctx.mcp,
        ck_tab,
        "localStorage.setItem('orbit_state_k', 'state_v1'); true",
        "set localStorage before export_state",
    )
    exported_txt = require_ok(
        ctx.mcp.call_tool("cookies", {"tab": ck_tab, "action": "export_state"})[0],
        "cookies export_state",
    )
    exported_state = _try_parse_json(exported_txt)
    if not isinstance(exported_state, dict) or "cookies" not in exported_state:
        raise CheckFailed(f"export_state did not return JSON storage state: {exported_txt!r}")

    require_ok(ctx.mcp.call_tool("cookies", {"tab": ck_tab, "action": "clear"})[0], "cookies clear")
    _eval_text(ctx.mcp, ck_tab, "localStorage.clear(); true", "clear localStorage")
    require_ok(
        ctx.mcp.call_tool(
            "cookies", {"tab": ck_tab, "action": "import_state", "state": exported_state}
        )[0],
        "cookies import_state",
    )
    restored_ck_txt = require_ok(
        ctx.mcp.call_tool("cookies", {"tab": ck_tab, "action": "get"})[0],
        "cookies get after import_state",
    )
    if "orbit_secret" not in restored_ck_txt:
        raise CheckFailed(f"orbit_secret not restored by import_state: {restored_ck_txt!r}")
    restored_ls = _eval_text(
        ctx.mcp, ck_tab, "localStorage.getItem('orbit_state_k')", "verify localStorage restored by import_state"
    )
    if "state_v1" not in restored_ls:
        raise CheckFailed(f"localStorage not restored by import_state: {restored_ls!r}")
    return ck_tab


def _verify_phase7c_pdf(ctx: VerifyContext, tab: str) -> None:
    with tempfile.TemporaryDirectory(prefix="orbit-p7c-") as tmp_dir:
        pdf_path = pathlib.Path(os.path.realpath(tmp_dir)) / "export.pdf"
        require_ok(
            ctx.mcp.call_tool("pdf", {"tab": tab, "path": str(pdf_path)})[0],
            "pdf export",
        )
        if not pdf_path.exists():
            raise CheckFailed(f"PDF file was not created at {pdf_path}")
        pdf_bytes = pdf_path.read_bytes()
        if not pdf_bytes.startswith(b"%PDF"):
            raise CheckFailed(f"Exported PDF missing %PDF magic header: {pdf_bytes[:16]!r}")


def _assert_audio_muted_state(ctx: VerifyContext, tab: str, muted: bool) -> None:
    expected_str = "true" if muted else "false"
    txt = require_ok(
        ctx.mcp.call_tool("set_audio_muted", {"tab": tab, "muted": muted})[0],
        f"set_audio_muted {expected_str}",
    )
    parsed = _try_parse_json(txt)
    if isinstance(parsed, dict):
        if parsed.get("muted") is not muted:
            raise CheckFailed(f"Expected muted={expected_str}, got: {parsed!r}")
    elif expected_str not in txt.lower():
        raise CheckFailed(f"Expected muted={expected_str} in output: {txt!r}")


def _find_request_id_in_entries(entries: list[Any], url_needle: str) -> str | None:
    for entry in reversed(entries):
        if isinstance(entry, dict) and url_needle in str(entry.get("url", "")):
            req_id = str(entry.get("request_id") or entry.get("id") or "")
            if req_id:
                return req_id
    return None


def _find_network_request_id(net_list_txt: str, url_needle: str) -> str | None:
    parsed = _try_parse_json(net_list_txt)
    entries: list[Any] | None = None
    if isinstance(parsed, dict) and isinstance(parsed.get("requests"), list):
        entries = parsed["requests"]
    elif isinstance(parsed, list):
        entries = parsed
    if entries is not None:
        found = _find_request_id_in_entries(entries, url_needle)
        if found:
            return found
    for line in reversed(net_list_txt.splitlines()):
        if url_needle in line:
            match = re.search(r"(?:id=|request_id=)?([A-Za-z0-9._-]+)", line)
            if match:
                return match.group(1)
    return None


def _poll_element_contains(
    ctx: VerifyContext, tab: str, elem_id: str, needle: str, label: str
) -> str:
    expr = f"document.getElementById('{elem_id}').textContent"
    out = _poll_until(
        lambda: _eval_text(ctx.mcp, tab, expr, f"eval #{elem_id}"),
        lambda txt: needle in txt,
        timeout=5.0,
        interval=0.1,
        label=label,
    )
    if needle not in out:
        raise CheckFailed(f"Expected {needle!r} in #{elem_id}, got: {out!r}")
    return out


def _verify_phase7c_network(ctx: VerifyContext) -> None:
    net_tab = ensure_tab(ctx.mcp, ctx.srv.url("/network-mock"))
    try:
        require_ok(
            ctx.mcp.call_tool(
                "network",
                {
                    "tab": net_tab,
                    "action": "mock",
                    "rules": [
                        {
                            "url_pattern": "*/api/mocked*",
                            "status": 200,
                            "headers": {"Content-Type": "application/json"},
                            "body": json.dumps({"mocked": True, "via": "orbit-mock"}),
                        }
                    ],
                },
            )[0],
            "network mock /api/mocked",
        )
        require_ok(
            ctx.mcp.call_tool(
                "network",
                {"tab": net_tab, "action": "block", "urls": ["*/api/blocked*"]},
            )[0],
            "network block /api/blocked",
        )
        _eval_text(
            ctx.mcp,
            net_tab,
            "Promise.all([window.runEcho(), window.runMocked(), window.runBlocked()]).then(() => true)",
            "trigger echo, mocked, and blocked fetches",
        )

        _poll_element_contains(ctx, net_tab, "mock-out", "orbit-mock", "#mock-out fulfilled by mock rule")
        _poll_element_contains(ctx, net_tab, "block-out", "BLOCKED:", "#block-out blocked by block rule")
        _poll_element_contains(ctx, net_tab, "echo-out", "orbit", "#echo-out populated by POST /api/echo")

        net_list_txt = require_ok(
            ctx.mcp.call_tool("network", {"tab": net_tab, "action": "list", "limit": 50})[0],
            "network list /network-mock",
        )
        echo_req_id = _find_network_request_id(net_list_txt, API_ECHO_PATH)
        if not echo_req_id:
            raise CheckFailed(f"Could not find request_id for {API_ECHO_PATH} in network list:\n{net_list_txt}")

        body_txt = require_ok(
            ctx.mcp.call_tool(
                "network", {"tab": net_tab, "action": "body", "request_id": echo_req_id}
            )[0],
            "network body /api/echo",
        )
        if "orbit" not in body_txt or "echoed" not in body_txt:
            raise CheckFailed(f"Expected echoed POST body in network(body), got: {body_txt!r}")

        har_txt = require_ok(
            ctx.mcp.call_tool("network", {"tab": net_tab, "action": "har"})[0],
            "network har",
        )
        har_data = _try_parse_json(har_txt)
        har_log = har_data.get("log") if isinstance(har_data, dict) else None
        if (
            not isinstance(har_log, dict)
            or har_log.get("version") != "1.2"
            or not isinstance(har_log.get("entries"), list)
        ):
            raise CheckFailed(f"Expected valid HAR 1.2 JSON from network(har), got: {har_txt[:400]!r}")
    finally:
        require_ok(
            ctx.mcp.call_tool("network", {"tab": net_tab, "action": "clear_rules"})[0],
            "network clear_rules",
        )


def _assert_selective_release(rel_txt: str, tab1: str, tab2: str) -> None:
    rel_parsed = _try_parse_json(rel_txt)
    if isinstance(rel_parsed, dict):
        kept = rel_parsed.get("kept_tabs")
        closed = rel_parsed.get("closed_tabs")
        if kept is not None and tab1 not in kept:
            raise CheckFailed(f"Expected {tab1!r} in kept_tabs, got: {rel_parsed!r}")
        if closed is not None and tab2 not in closed:
            raise CheckFailed(f"Expected {tab2!r} in closed_tabs, got: {rel_parsed!r}")
    elif tab1 not in rel_txt and "kept" not in rel_txt.lower():
        raise CheckFailed(f"Unexpected release(keep=[tab1]) output: {rel_txt!r}")


def _verify_phase7c_persistent_task(ctx: VerifyContext) -> None:
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    task_id = "t-persist"
    try:
        with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_t1:
            mcp_t1.initialize(client_name="orbit-verify-task-1")
            require_ok(
                mcp_t1.call_tool(
                    "task", {"action": "create", "task_id": task_id, "label": "Persist Task"}
                )[0],
                "task create t-persist",
            )
            open1_txt = require_ok(
                mcp_t1.call_tool(
                    "open", {"url": ctx.srv.url("/basic"), "task_id": task_id}
                )[0],
                "task-1 open /basic",
            )
            tab1 = parse_tab_id(open1_txt)

        with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_t2:
            mcp_t2.initialize(client_name="orbit-verify-task-2")
            list_txt = require_ok(mcp_t2.call_tool("task", {"action": "list"})[0], "task list")
            if task_id not in list_txt:
                raise CheckFailed(f"Expected {task_id!r} in task list, got: {list_txt!r}")

            require_ok(
                mcp_t2.call_tool("task", {"action": "claim", "task_id": task_id})[0],
                "task claim t-persist",
            )
            tabs_after = require_ok(mcp_t2.call_tool("tabs")[0], "tabs after claim")
            if tab1 not in tabs_after and "/basic" not in tabs_after:
                raise CheckFailed(
                    f"Expected tab {tab1!r} (/basic) to survive across reconnect, got:\n{tabs_after}"
                )

            open2_txt = require_ok(
                mcp_t2.call_tool("open", {"url": ctx.srv.url("/page2")})[0],
                "task-2 open /page2",
            )
            tab2 = parse_tab_id(open2_txt)
            rel_txt = require_ok(
                mcp_t2.call_tool("release", {"summary": "keep tab1 only", "keep": [tab1]})[0],
                "release keep=[tab1]",
            )
            _assert_selective_release(rel_txt, tab1, tab2)
    finally:
        try:
            with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_clean:
                mcp_clean.initialize(client_name="orbit-verify-task-cleanup")
                mcp_clean.call_tool("task", {"action": "close", "task_id": task_id})
        except Exception:
            pass


def check_agent_phase7c_capabilities(ctx: VerifyContext) -> None:
    loc_tab = _verify_phase7c_locators(ctx)
    _verify_phase7c_cdp(ctx, loc_tab)
    ck_tab = _verify_phase7c_cookies_and_state(ctx)
    _verify_phase7c_pdf(ctx, ck_tab)
    _assert_audio_muted_state(ctx, ck_tab, True)
    _assert_audio_muted_state(ctx, ck_tab, False)
    _verify_phase7c_network(ctx)
    _verify_phase7c_persistent_task(ctx)


# ---------------------------------------------------------------------------
# Suite: space
# ---------------------------------------------------------------------------


def check_space_profile_cookie_isolation(ctx: VerifyContext) -> None:
    ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    spaces_txt = require_ok(ctx.mcp.call_tool("spaces")[0], "spaces")
    if "Agents" not in spaces_txt:
        raise CheckFailed(f"Expected 'Agents' in spaces output:\n{spaces_txt}")

    bad_sw, _, _ = ctx.mcp.call_tool(
        "switch_space", {"space": "nonexistent-verify-space", "reason": "verify unknown space"}
    )
    if not bad_sw.get("isError"):
        raise CheckFailed(f"Expected nonexistent space switch to fail, got: {result_text(bad_sw)!r}")

    if ctx.live:
        raise SkipCheck("remaining space & cookie isolation skipped in --live mode")

    for expected in ("Personal", "Work", "Private"):
        if expected not in spaces_txt:
            raise CheckFailed(f"Expected seeded space {expected!r} in spaces output:\n{spaces_txt}")

    try:
        # 0. Verify unrestricted switch into Private space
        require_ok(
            ctx.mcp.call_tool(
                "switch_space", {"space": "Private", "reason": "verify unrestricted space access"}
            )[0],
            "switch_space Private",
        )

        # 1. Enter Personal (main profile) and set cookie
        sw1, sw1_ms, _ = ctx.mcp.call_tool(
            "switch_space", {"space": "Personal", "reason": "verify cookie isolation"}
        )
        require_ok(sw1, "switch_space Personal")
        ctx.record_metric("space_switch", sw1_ms)

        ensure_tab(ctx.mcp, ctx.srv.url("/cookie?set=personal_tok"))
        txt_p = require_ok(ctx.mcp.call_tool("read")[0], "read Personal /cookie?set")
        if "COOKIE_VAL=personal_tok" not in txt_p:
            raise CheckFailed(f"Expected COOKIE_VAL=personal_tok in Personal:\n{txt_p}")

        # 2. Switch to Work (work-profile) -> must NOT see Personal's cookie
        sw2, sw2_ms, _ = ctx.mcp.call_tool(
            "switch_space", {"space": "Work", "reason": "verify work profile isolation"}
        )
        require_ok(sw2, "switch_space Work")
        ctx.record_metric("space_switch", sw2_ms)

        ensure_tab(ctx.mcp, ctx.srv.url(COOKIE_PATH))
        txt_w0 = require_ok(ctx.mcp.call_tool("read")[0], "read Work /cookie")
        if COOKIE_NONE_MARKER not in txt_w0:
            raise CheckFailed(f"Cookie leaked from Personal into Work profile:\n{txt_w0}")

        # Set a distinct cookie in Work
        ensure_tab(ctx.mcp, ctx.srv.url("/cookie?set=work_tok"))
        txt_w1 = require_ok(ctx.mcp.call_tool("read")[0], "read Work /cookie?set")
        if "COOKIE_VAL=work_tok" not in txt_w1:
            raise CheckFailed(f"Expected COOKIE_VAL=work_tok in Work:\n{txt_w1}")

        # 3. Return to Personal -> Personal's cookie must remain intact
        sw3, sw3_ms, _ = ctx.mcp.call_tool(
            "switch_space", {"space": "Personal", "reason": "verify personal cookie persisted"}
        )
        require_ok(sw3, "switch_space Personal again")
        ctx.record_metric("space_switch", sw3_ms)

        ensure_tab(ctx.mcp, ctx.srv.url(COOKIE_PATH))
        txt_p2 = require_ok(ctx.mcp.call_tool("read")[0], "read Personal /cookie after Work")
        if "COOKIE_VAL=personal_tok" not in txt_p2:
            raise CheckFailed(f"Personal cookie did not persist cleanly:\n{txt_p2}")

        # 4. Switch to Agents (isolated agents-profile): verify Main-profile tabs are
        # cleared/dropped on upgrade so reusing/opening lands cleanly in agents-profile.
        sw4, _, _ = ctx.mcp.call_tool(
            "switch_space", {"space": "Agents", "reason": "return to Agents space"}
        )
        require_ok(sw4, "switch_space Agents")
        agents_tabs_txt = require_ok(ctx.mcp.call_tool("tabs")[0], "tabs after switch_space Agents")
        if "/cookie" in agents_tabs_txt:
            raise CheckFailed(f"Stale Main-profile tab remained after switch_space('Agents'):\n{agents_tabs_txt}")
        agents_tab = ensure_tab(ctx.mcp, ctx.srv.url(COOKIE_PATH))
        try:
            txt_a = require_ok(
                ctx.mcp.call_tool("read", {"tab": agents_tab})[0], "read Agents /cookie"
            )
            if COOKIE_NONE_MARKER not in txt_a:
                raise CheckFailed(f"Cookie leaked into Agents space:\n{txt_a}")
        finally:
            _close_tab_quietly(ctx.mcp, agents_tab)
    finally:
        try:
            ctx.mcp.call_tool("switch_space", {"space": "Agents", "reason": "cleanup"})
        except Exception:
            pass


def check_space_overview_and_preview(ctx: VerifyContext) -> None:
    if ctx.live or ctx.cli is None or ctx.app is None:
        raise SkipCheck("requires isolated dev-verify mode")

    cli = ctx.cli
    app = ctx.app
    cli.call("dev_verify_open_in_normal", {"url": ctx.srv.url("/visual-red")})
    _poll_until(
        lambda: cli.call("dev_verify_state", {}),
        lambda st: any(
            w.get("normal_windows") for w in [st] if isinstance(w, dict)
        ),
        timeout=5.0,
        label="normal window open for overview",
    )

    try:
        t0 = time.perf_counter()
        tog = cli.call("dev_verify_toggle_overview", {"open": True})
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        ctx.record_metric("overview_toggle", elapsed_ms)
        if not (tog.get("spaces_overview") or tog.get("overview_opening")):
            raise CheckFailed(f"Expected overview opening/open, got: {tog!r}")

        state = _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: any(
                w.get("spaces_overview") and not w.get("overview_opening")
                for w in st.get("normal_windows", [])
            ),
            timeout=10.0,
            label="spaces_overview open and settled",
        )
        normal = state["normal_windows"][0]
        active_id = normal["active_space_id"]

        # Wait briefly for preview file to flush to disk if still encoding
        def _active_space_info() -> dict[str, Any]:
            st = cli.call("dev_verify_state", {})
            for s in st["normal_windows"][0].get("spaces", []):
                if s.get("id") == active_id:
                    return s
            return {}

        space_info = _poll_until(
            _active_space_info,
            lambda s: bool(s.get("preview_file_exists")) and int(s.get("preview_file_bytes", 0)) > 0,
            timeout=10.0,
            label=f"space {active_id} preview file on disk",
        )
        preview_path = app.profile / "space-previews" / f"{active_id}.jpg"
        if not preview_path.exists():
            raise CheckFailed(f"Expected preview file at {preview_path} (state={space_info!r})")
        jpg_info = analyze_jpeg_header(preview_path.read_bytes())
        if jpg_info["width"] <= 0 or jpg_info["height"] <= 0 or jpg_info["bytes"] <= 0:
            raise CheckFailed(f"Invalid space preview JPEG header: {jpg_info!r}")
    finally:
        try:
            cli.call("dev_verify_toggle_overview", {"open": False})
        except Exception:
            pass


def check_space_switch_open_preserves_target_space(ctx: VerifyContext) -> None:
    """Verify switch_space+open, one-shot disconnect, and `orbit call open` preserve target Space."""
    if ctx.live or ctx.cli is None or ctx.app is None:
        raise SkipCheck("requires isolated dev-verify mode")

    cli = ctx.cli
    cli_env = ctx.app.cli_env()

    def _normal_spaces(st: dict[str, Any]) -> list[dict[str, Any]]:
        normals = st.get("normal_windows", [])
        return list(normals[0].get("spaces", [])) if normals else []

    def _assert_same_spaces(label: str, base_ids: set[Any]) -> list[dict[str, Any]]:
        spaces = _normal_spaces(cli.call("dev_verify_state", {}))
        cur_ids = {s["id"] for s in spaces}
        if cur_ids != base_ids:
            raise CheckFailed(
                f"{label}: expected space IDs {sorted(base_ids)!r}, got {sorted(cur_ids)!r} ({spaces!r})"
            )
        if any("127.0.0.1" in str(s.get("name", "")) for s in spaces):
            raise CheckFailed(f"{label}: unexpected host-named space created: {spaces!r}")
        return spaces

    def _orbit_call(tool: str, params: dict[str, Any]) -> dict[str, Any]:
        proc = subprocess.run(
            [str(ctx.cli_bin), "call", tool, json.dumps(params)],
            env=cli_env,
            capture_output=True,
            text=True,
            check=True,
        )
        return json.loads(proc.stdout)

    def _list_tabs(space_id: str) -> dict[str, Any]:
        txt = require_ok(
            ctx.mcp.call_tool("space", {"action": "list_tabs", "space": space_id})[0],
            f"space list_tabs {space_id}",
        )
        lines = [line for line in txt.splitlines() if line.strip() and not line.endswith("has no tabs.")]
        return {"text": txt, "lines": lines, "count": len(lines)}

    sp_txt = require_ok(
        ctx.mcp.call_tool("space", {"action": "create", "name": "CS186"})[0],
        "space create CS186",
    )
    m_sp = re.search(r"Created space (\d+)", sp_txt)
    if not m_sp:
        raise CheckFailed(f"Expected Created space ID in: {sp_txt!r}")
    cs186_id = m_sp.group(1)

    try:
        info_json = _orbit_call("space", {"action": "info", "space": cs186_id})
        created_space = info_json.get("space")
        if not isinstance(created_space, dict) or created_space.get("persisted") is not True:
            raise CheckFailed(f"Expected persisted=True for created CS186 space, got: {info_json!r}")

        base_ids = {s["id"] for s in _normal_spaces(cli.call("dev_verify_state", {}))}

        # Step 2: switch_space + open + release(keep=[tab1]) on a fresh MCP session
        with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp:
            mcp.initialize(client_name="orbit-verify-space-switch-open")
            require_ok(
                mcp.call_tool(
                    "switch_space", {"space": cs186_id, "reason": "Open CS186 course website"}
                )[0],
                "switch_space CS186",
            )
            _assert_same_spaces("after switch_space", base_ids)

            open_txt = require_ok(
                mcp.call_tool("open", {"url": ctx.srv.url("/basic")})[0],
                "open /basic after switch_space",
            )
            tab1 = parse_tab_id(open_txt)

            spaces_after_open = _assert_same_spaces("after open /basic", base_ids)
            cs186_state = next((s for s in spaces_after_open if str(s.get("id")) == cs186_id), None)
            if (
                cs186_state is None
                or cs186_state.get("name") != "CS186"
                or cs186_state.get("tab_count") != 1
            ):
                raise CheckFailed(
                    f"Expected CS186 (id={cs186_id}) with name='CS186' and tab_count=1, got: {cs186_state!r}"
                )

            require_ok(
                mcp.call_tool("release", {"summary": "Done", "keep": [tab1]})[0],
                "release keep tab1",
            )

        # Step 3: space(action="list_tabs", space=cs186_id)
        lt3 = _list_tabs(cs186_id)
        if lt3["count"] != 1 or not any(
            tab1 in line and "/basic" in line for line in lt3["lines"]
        ):
            raise CheckFailed(f"Step 3 expected count=1 with {tab1} (/basic), got: {lt3!r}")

        # Step 4: spaces tool reflects CS186 with tabs == 1 and no duplicate host-named space
        spaces_txt = require_ok(ctx.mcp.call_tool("spaces")[0], "spaces after release")
        if "127.0.0.1" in spaces_txt or f"CS186 (id {cs186_id}" not in spaces_txt:
            raise CheckFailed(f"Step 4 unexpected spaces text: {spaces_txt!r}")
        spaces_json = _orbit_call("spaces", {})
        win_spaces = (spaces_json.get("windows") or [{}])[0].get("spaces", [])
        cs186_win = next((s for s in win_spaces if str(s.get("id")) == cs186_id), None)
        if cs186_win is None or cs186_win.get("name") != "CS186" or cs186_win.get("tabs") != 1:
            raise CheckFailed(
                f"Step 4 expected CS186 with tabs=1 in windows[0].spaces, got: {win_spaces!r}"
            )
        if any("127.0.0.1" in str(s.get("name", "")) for s in win_spaces):
            raise CheckFailed(f"Step 4 unexpected host-named space in spaces: {win_spaces!r}")

        # Step 5: one-shot MCP disconnect without calling release
        with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_oneshot:
            mcp_oneshot.initialize(client_name="orbit-verify-space-oneshot")
            require_ok(
                mcp_oneshot.call_tool("open", {"url": ctx.srv.url("/page2"), "space": cs186_id})[0],
                "oneshot open /page2",
            )
        _poll_until(
            lambda: _list_tabs(cs186_id),
            lambda lt: lt["count"] == 2 and any("/page2" in line for line in lt["lines"]),
            timeout=5.0,
            label="CS186 list_tabs count=2 with /page2 after one-shot disconnect",
        )
        _assert_same_spaces("after one-shot disconnect", base_ids)

        # Step 6: real `orbit call open` CLI subprocess
        _orbit_call("open", {"url": ctx.srv.url("/basic"), "space": cs186_id})
        _poll_until(
            lambda: _list_tabs(cs186_id),
            lambda lt: lt["count"] == 3,
            timeout=5.0,
            label="CS186 list_tabs count=3 after orbit call open",
        )
        _assert_same_spaces("after orbit call open", base_ids)
    finally:
        try:
            ctx.mcp.call_tool("space", {"action": "delete", "space": cs186_id})
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Suite: defect
# ---------------------------------------------------------------------------


def _require_refused(res: dict[str, Any], label: str, *needles: str) -> str:
    text = result_text(res) or str(res.get("rpcError", ""))
    if not res.get("isError") or not text.startswith("refused"):
        raise CheckFailed(f"{label}: expected a `refused` error, got isError={res.get('isError')!r} {text!r}")
    for needle in needles:
        if needle not in text:
            raise CheckFailed(f"{label}: expected {needle!r} in refusal: {text!r}")
    return text


def check_agent_guardrails(ctx: VerifyContext) -> None:
    """Opt-in `allowed_domains` / `read_only` on `open`, each on a fresh
    connection so the sticky guardrails never leak into other checks."""
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    # The fixture server listens on 127.0.0.1; `localhost` reaches the same
    # server under another host name, so it stands in for "elsewhere"
    # without any public network.
    elsewhere = ctx.srv.url("/page2").replace("127.0.0.1", "localhost", 1)

    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp:
        mcp.initialize(client_name="orbit-verify-allowed-domains")
        refused = mcp.call_tool(
            "open", {"url": elsewhere, "allowed_domains": ["127.0.0.1"]}
        )[0]
        _require_refused(refused, "open outside allowed_domains", "localhost", "127.0.0.1")
        # The guardrail stuck although that address was refused.
        opened = require_ok(
            mcp.call_tool("open", {"url": ctx.srv.url("/basic")})[0], "open inside allowed_domains"
        )
        tab = parse_tab_id(opened)
        _require_refused(
            mcp.call_tool("navigate", {"tab": tab, "url": elsewhere})[0],
            "navigate outside allowed_domains",
            "localhost",
        )
        _require_refused(
            mcp.call_tool(
                "open", {"url": ctx.srv.url("/basic"), "allowed_domains": ["example.com"]}
            )[0],
            "changing guardrails",
            "cannot change",
        )
        # A page script heading elsewhere is held back in the browser itself.
        require_ok(
            mcp.call_tool(
                "eval", {"tab": tab, "expression": f"location.href = {json.dumps(elsewhere)}; 1"}
            )[0],
            "eval location change",
        )
        # Bounded condition wait: it should time out, since the page stays put.
        mcp.call_tool("wait", {"tab": tab, "for": "url", "value": "localhost", "timeout_ms": 1500})
        held = require_ok(mcp.call_tool("read", {"tab": tab})[0], "read after held navigation")
        if "Orbit Basic Fixture" not in held:
            raise CheckFailed(f"Expected the tab to stay on /basic, read: {held[:300]!r}")
        require_ok(
            mcp.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/page2")})[0],
            "navigate inside allowed_domains",
        )
        require_ok(mcp.call_tool("release", {"summary": "allowed_domains check"})[0], "release")

    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp:
        mcp.initialize(client_name="orbit-verify-read-only")
        opened = require_ok(
            mcp.call_tool("open", {"url": ctx.srv.url("/basic"), "read_only": True})[0],
            "open read_only",
        )
        tab = parse_tab_id(opened)
        snap = require_ok(mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot while read_only")
        submit = find_ref(snap, SUBMIT_FORM_LABEL)
        _require_refused(
            mcp.call_tool("click", {"tab": tab, "ref": submit})[0], "click while read_only", "read_only"
        )
        _require_refused(
            mcp.call_tool("eval", {"tab": tab, "expression": "1"})[0],
            "eval while read_only",
            "read_only",
        )
        batch_txt = require_ok(
            mcp.call_tool(
                "batch",
                {
                    "steps": [
                        {"tool": "read", "args": {"tab": tab}},
                        {"tool": "click", "args": {"tab": tab, "ref": submit}},
                    ]
                },
            )[0],
            "batch while read_only",
        )
        if "click FAILED (refused)" not in batch_txt:
            raise CheckFailed(f"Expected the batch's click step to be refused: {batch_txt!r}")
        require_ok(
            mcp.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/page2")})[0],
            "navigate while read_only",
        )
        require_ok(mcp.call_tool("release", {"summary": "read_only check"})[0], "release")


def check_defect_agent_space_lifecycle(ctx: VerifyContext) -> None:
    if ctx.live or ctx.cli is None:
        raise SkipCheck("requires isolated dev-verify mode")

    cli = ctx.cli
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)

    def _spaces_from_state(st: dict[str, Any]) -> list[dict[str, Any]]:
        normals = st.get("normal_windows", [])
        if not normals:
            return []
        return list(normals[0].get("spaces", []))

    def _find_space(st: dict[str, Any], space_id: int) -> dict[str, Any] | None:
        for space in _spaces_from_state(st):
            if space.get("id") == space_id:
                return space
        return None

    base_state = cli.call("dev_verify_state", {})
    base_normal_count = len(base_state.get("normal_windows", []))
    base_space_ids = {s["id"] for s in _spaces_from_state(base_state)}

    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_a:
        mcp_a.initialize(client_name="orbit-space-a")

        # 1. Natural naming & unified in-window Space
        require_ok(
            mcp_a.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Research Task"})[0],
            "space-a open Research Task",
        )
        st_a = cli.call("dev_verify_state", {})
        if len(st_a.get("normal_windows", [])) != base_normal_count:
            raise CheckFailed(
                f"Expected agent task to reuse existing normal window ({base_normal_count}), "
                f"got {len(st_a.get('normal_windows', []))}"
            )
        new_spaces_a = [s for s in _spaces_from_state(st_a) if s["id"] not in base_space_ids]
        if len(new_spaces_a) != 1:
            raise CheckFailed(f"Expected 1 new in-window Space for mcp_a, got: {new_spaces_a!r}")
        space_a = new_spaces_a[0]
        space_a_id = space_a["id"]
        if space_a.get("name") != "Research Task" or str(space_a.get("name", "")).startswith(
            "Agent · "
        ):
            raise CheckFailed(
                f"Expected natural space name 'Research Task' (no 'Agent · ' prefix), got: {space_a!r}"
            )
        if space_a.get("ownership") != "agent":
            raise CheckFailed(
                f"Expected ownership == 'agent' for mcp_a space, got: {space_a!r}"
            )
        if not any(
            w.get("name") == "orbit-space-a" and w.get("mode") == "space"
            for w in st_a.get("agent_windows", [])
        ):
            raise CheckFailed(
                f"Expected orbit-space-a in mode='space', got: {st_a.get('agent_windows')!r}"
            )

        # 2. Default release() (keep: []) auto-destroys empty task Space
        rel_a, _, _ = mcp_a.call_tool("release", {"summary": "done a"})
        require_ok(rel_a, "release default auto-destroy")
        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: _find_space(st, space_a_id) is None,
            timeout=5.0,
            label=f"mcp_a space {space_a_id} auto-destroyed on default release",
        )

        # 3. Selective release({ keep: [tab2] }) graduates Space to persistent User Space
        open_k1 = require_ok(
            mcp_a.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Keep Result"})[0],
            "space-a open Keep Result tab1",
        )
        tab1 = parse_tab_id(open_k1)
        open_k2 = require_ok(
            mcp_a.call_tool("open", {"url": ctx.srv.url("/page2")})[0],
            "space-a open Keep Result tab2",
        )
        tab2 = parse_tab_id(open_k2)
        if tab1 == tab2:
            raise CheckFailed(f"Expected two distinct tabs for Keep Result, both got {tab1!r}")

        st_keep_before = cli.call("dev_verify_state", {})
        new_keep_spaces = [
            s for s in _spaces_from_state(st_keep_before) if s["id"] not in base_space_ids
        ]
        if len(new_keep_spaces) != 1:
            raise CheckFailed(
                f"Expected 1 new Space for Keep Result, got: {new_keep_spaces!r}"
            )
        keep_space_id = new_keep_spaces[0]["id"]
        if new_keep_spaces[0].get("name") != "Keep Result":
            raise CheckFailed(
                f"Expected space name 'Keep Result', got: {new_keep_spaces[0]!r}"
            )

        rel_keep, _, _ = mcp_a.call_tool("release", {"summary": "kept", "keep": [tab2]})
        require_ok(rel_keep, "release selective keep=[tab2]")

        def _is_graduated(st: dict[str, Any]) -> bool:
            sp = _find_space(st, keep_space_id)
            if sp is None:
                return False
            return (
                sp.get("ownership") == "user"
                and sp.get("tab_count") == 1
                and sp.get("is_agent") is False
                and all(w.get("name") != "orbit-space-a" for w in st.get("agent_windows", []))
            )

        st_keep_after = _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            _is_graduated,
            timeout=5.0,
            label=f"space {keep_space_id} graduated to persistent user Space with 1 kept tab",
        )
        graduated = _find_space(st_keep_after, keep_space_id)
        if graduated is None or graduated.get("name") != "Keep Result":
            raise CheckFailed(
                f"Expected graduated Space {keep_space_id} named 'Keep Result', got: {graduated!r}"
            )

    # 4. Disconnect auto-destroys empty task Space
    before_b_ids = {s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {}))}
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_b:
        mcp_b.initialize(client_name="orbit-space-b")
        require_ok(mcp_b.call_tool("open", {"url": ctx.srv.url("/page2")})[0], "space-b open")
        st_b = cli.call("dev_verify_state", {})
        new_spaces_b = [s for s in _spaces_from_state(st_b) if s["id"] not in before_b_ids]
        if len(new_spaces_b) != 1:
            raise CheckFailed(f"Expected 1 new Space for mcp_b, got: {new_spaces_b!r}")
        space_b_id = new_spaces_b[0]["id"]
        if new_spaces_b[0].get("ownership") != "agent":
            raise CheckFailed(
                f"Expected ownership == 'agent' for mcp_b space, got: {new_spaces_b[0]!r}"
            )

    # Exiting mcp_b without calling release must auto-destroy mcp_b's Space on disconnect.
    _poll_until(
        lambda: cli.call("dev_verify_state", {}),
        lambda st: _find_space(st, space_b_id) is None,
        timeout=5.0,
        label=f"mcp_b space {space_b_id} auto-destroyed on disconnect",
    )

    # 5. Ephemeral release(close=True) closes agent window cleanly
    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as temp_mcp:
        temp_mcp.initialize(client_name="orbit-verify-ephemeral")
        require_ok(temp_mcp.call_tool("open", {"url": ctx.srv.url("/basic")})[0], "ephemeral open /basic")
        before_windows = len(cli.call("dev_verify_state", {}).get("agent_windows", []))
        rel_txt = require_ok(
            temp_mcp.call_tool("release", {"summary": "ephemeral cleanup test", "close": True})[0],
            "release close=true",
        )
        if "closed" not in rel_txt.lower() and "done" not in rel_txt.lower():
            raise CheckFailed(f"Unexpected release(close=true) output: {rel_txt!r}")
        _poll_until(
            lambda: len(cli.call("dev_verify_state", {}).get("agent_windows", [])),
            lambda count: count < before_windows,
            timeout=5.0,
            label="ephemeral agent window closed",
        )


def check_defect_quiet_background_handoff(ctx: VerifyContext) -> None:
    if ctx.live or ctx.cli is None:
        raise SkipCheck("requires isolated dev-verify mode")
    cli = ctx.cli
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)

    base_state = cli.call("dev_verify_state", {})
    normals = base_state.get("normal_windows") or []
    if not normals:
        raise CheckFailed(f"Expected at least 1 normal window, got: {base_state!r}")
    initial_active_space_id = normals[0].get("active_space_id")

    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_q:
        mcp_q.initialize(client_name="orbit-quiet-handoff")
        require_ok(
            mcp_q.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Quiet Handoff"})[0],
            "quiet-handoff open",
        )
        require_ok(
            mcp_q.call_tool("eval", {"expression": "document.title"})[0],
            "quiet-handoff eval",
        )
        require_ok(
            mcp_q.call_tool("hand_off", {"reason": "Need user sign-in in quiet mode"})[0],
            "quiet-handoff hand_off",
        )
        after_state = cli.call("dev_verify_state", {})
        after_normals = after_state.get("normal_windows") or []
        if not after_normals:
            raise CheckFailed(f"Expected at least 1 normal window after hand_off, got: {after_state!r}")
        after_active_space_id = after_normals[0].get("active_space_id")
        if after_active_space_id != initial_active_space_id:
            raise CheckFailed(
                f"Quiet hand_off switched user active_space_id from {initial_active_space_id!r} "
                f"to {after_active_space_id!r}"
            )
        _release_quietly(mcp_q, "cleanup quiet-handoff")


def check_agent_quiet_lifecycle_matrix(ctx: VerifyContext) -> None:
    if ctx.live or ctx.cli is None:
        raise SkipCheck("requires isolated dev-verify mode")
    cli = ctx.cli
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    prefs_path = ctx.app.profile / "ui-preferences.json" if ctx.app is not None else None

    def _spaces_from_state(st: dict[str, Any]) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for nw in st.get("normal_windows") or []:
            for sp in nw.get("spaces") or []:
                if isinstance(sp, dict):
                    out.append(sp)
        return out

    def _find_space(st: dict[str, Any], space_id: int) -> dict[str, Any] | None:
        for sp in _spaces_from_state(st):
            if sp.get("id") == space_id:
                return sp
        return None

    def _read_prefs_space_ids() -> set[int]:
        if prefs_path is None or not prefs_path.exists():
            return set()
        try:
            data = json.loads(prefs_path.read_text(encoding="utf-8"))
        except Exception:
            return set()
        return {
            int(sp["id"])
            for sp in (data.get("spaces") or [])
            if isinstance(sp, dict) and sp.get("id") is not None
        }

    base_state = cli.call("dev_verify_state", {})
    normals = base_state.get("normal_windows") or []
    if not normals:
        raise CheckFailed(f"Expected at least 1 normal window, got: {base_state!r}")
    base_normal_count = len(normals)
    user_space_id = normals[0].get("active_space_id")
    user_tab_id = normals[0].get("active_tab_id")
    base_space_ids = {s["id"] for s in _spaces_from_state(base_state)}

    # 1. Quietness invariant + zero-leak dispose
    with McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env) as mcp_q1:
        mcp_q1.initialize(client_name="orbit-quiet-matrix-1")
        require_ok(
            mcp_q1.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Silent Lookup"})[0],
            "matrix open Silent Lookup",
        )
        require_ok(mcp_q1.call_tool("snapshot", {})[0], "matrix snapshot")
        mid_state = cli.call("dev_verify_state", {})
        mid_normals = mid_state.get("normal_windows") or []
        if len(mid_normals) != base_normal_count:
            raise CheckFailed(f"Quiet open changed normal window count: {len(mid_normals)} != {base_normal_count}")
        if mid_normals[0].get("active_space_id") != user_space_id:
            raise CheckFailed(
                f"Quiet open switched user active_space_id from {user_space_id!r} to {mid_normals[0].get('active_space_id')!r}"
            )
        if mid_normals[0].get("active_tab_id") != user_tab_id:
            raise CheckFailed(
                f"Quiet open switched user active_tab_id from {user_tab_id!r} to {mid_normals[0].get('active_tab_id')!r}"
            )
        new_spaces = [s for s in _spaces_from_state(mid_state) if s["id"] not in base_space_ids]
        if len(new_spaces) != 1:
            raise CheckFailed(f"Expected 1 new TaskSpace, got {new_spaces!r}")
        disposed_id = new_spaces[0]["id"]

        require_ok(mcp_q1.call_tool("release", {"summary": "Lookup done"})[0], "matrix release dispose")
        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: _find_space(st, disposed_id) is None,
            timeout=5.0,
            label=f"disposed space {disposed_id} removed",
        )
        if disposed_id in _read_prefs_space_ids():
            raise CheckFailed(f"Disposed space {disposed_id} leaked into ui-preferences.json")

        # 2. Durable deliver (present="notify", custom name) + survives disconnect
        tab1 = parse_tab_id(
            require_ok(
                mcp_q1.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Draft"})[0],
                "matrix deliver open tab1",
            )
        )
        tab2 = parse_tab_id(
            require_ok(
                mcp_q1.call_tool("open", {"url": ctx.srv.url("/page2")})[0],
                "matrix deliver open tab2",
            )
        )
        pre_deliver_ids = {s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {}))}
        deliver_spaces = [s for s in pre_deliver_ids if s not in base_space_ids]
        if len(deliver_spaces) != 1:
            raise CheckFailed(f"Expected 1 deliver candidate space, got {deliver_spaces!r}")
        deliver_id = deliver_spaces[0]

        require_ok(
            mcp_q1.call_tool(
                "release",
                {
                    "keep": [tab2],
                    "name": "Order Review",
                    "present": "notify",
                    "summary": "Ready for checkout",
                },
            )[0],
            "matrix release deliver notify",
        )

        def _is_delivered_notify(st: dict[str, Any]) -> bool:
            sp = _find_space(st, deliver_id)
            nw = (st.get("normal_windows") or [{}])[0]
            return (
                sp is not None
                and sp.get("ownership") == "user"
                and sp.get("name") == "Order Review"
                and sp.get("tab_count") == 1
                and sp.get("delivered_unread") is True
                and sp.get("tab_urls") == [ctx.srv.url("/page2")]
                and nw.get("active_space_id") == user_space_id
            )

        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            _is_delivered_notify,
            timeout=5.0,
            label="delivered space graduated with notify unread badge",
        )
        _poll_until(
            _read_prefs_space_ids,
            lambda ids: deliver_id in ids,
            timeout=5.0,
            label=f"delivered space {deliver_id} persisted in ui-preferences.json",
        )

    # After mcp_q1 disconnects, delivered space must survive
    time.sleep(0.3)
    after_disc = cli.call("dev_verify_state", {})
    if _find_space(after_disc, deliver_id) is None:
        raise CheckFailed(f"Delivered space {deliver_id} was destroyed after MCP disconnect")

    # 3. Explicit switch deliver (present="switch")
    with McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env) as mcp_sw:
        mcp_sw.initialize(client_name="orbit-quiet-matrix-switch")
        require_ok(
            mcp_sw.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Temp Switch"})[0],
            "matrix switch open",
        )
        sw_spaces = [
            s["id"]
            for s in _spaces_from_state(cli.call("dev_verify_state", {}))
            if s["id"] not in base_space_ids and s["id"] != deliver_id
        ]
        if len(sw_spaces) != 1:
            raise CheckFailed(f"Expected 1 switch space, got {sw_spaces!r}")
        sw_id = sw_spaces[0]
        require_ok(
            mcp_sw.call_tool(
                "release",
                {"keep": "all", "name": "Switched Result", "present": "switch", "summary": "Show"},
            )[0],
            "matrix release switch",
        )
        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: (
                (st.get("normal_windows") or [{}])[0].get("active_space_id") == sw_id
                and (_find_space(st, sw_id) or {}).get("delivered_unread") is False
                and (_find_space(st, sw_id) or {}).get("name") == "Switched Result"
            ),
            timeout=5.0,
            label="present=switch activated space and cleared unread",
        )

    with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as mcp_restore:
        mcp_restore.initialize(client_name="orbit-quiet-matrix-restore")
        require_ok(
            mcp_restore.call_tool(
                "switch_space",
                {"space": str(user_space_id), "reason": "Restore user space after switch test"},
            )[0],
            "restore user space",
        )
        require_ok(mcp_restore.call_tool("release", {"summary": "restored"})[0], "release restore")

    # 4. Concurrent 3-agent isolation + crash GC
    known_before_conc = {s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {}))}
    mcp_a = McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env)
    mcp_b = McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env)
    mcp_c = McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env)
    try:
        mcp_a.__enter__()
        mcp_b.__enter__()
        mcp_c.__enter__()
        mcp_a.initialize(client_name="conc-a")
        mcp_b.initialize(client_name="conc-b")
        mcp_c.initialize(client_name="conc-c")
        require_ok(mcp_a.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Conc A"})[0], "conc-a open")
        require_ok(mcp_b.call_tool("open", {"url": ctx.srv.url("/page2"), "name": "Conc B"})[0], "conc-b open")
        require_ok(mcp_c.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Conc C"})[0], "conc-c open")

        conc_state = cli.call("dev_verify_state", {})
        conc_spaces = {
            s["name"]: s["id"]
            for s in _spaces_from_state(conc_state)
            if s["id"] not in known_before_conc
        }
        if not {"Conc A", "Conc B", "Conc C"}.issubset(conc_spaces.keys()):
            raise CheckFailed(f"Expected 3 concurrent agent spaces, got {conc_spaces!r}")
        id_a, id_b, id_c = conc_spaces["Conc A"], conc_spaces["Conc B"], conc_spaces["Conc C"]

        require_ok(mcp_a.call_tool("release", {"summary": "dispose A"})[0], "conc-a dispose")
        require_ok(
            mcp_b.call_tool(
                "release",
                {"keep": "all", "name": "Conc B Delivered", "present": "silent", "summary": "keep B"},
            )[0],
            "conc-b deliver",
        )
        # Hard crash C via SIGKILL
        if mcp_c._proc is not None:
            mcp_c._proc.kill()
            mcp_c._proc.wait(timeout=5)
            mcp_c._proc = None

        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: (
                _find_space(st, id_a) is None
                and _find_space(st, id_c) is None
                and (_find_space(st, id_b) or {}).get("ownership") == "user"
                and (_find_space(st, id_b) or {}).get("delivered_unread") is False
            ),
            timeout=5.0,
            label="concurrent dispose + crash GC without harming delivered space B",
        )
    finally:
        for client in (mcp_a, mcp_b, mcp_c):
            try:
                client.__exit__(None, None, None)
            except Exception:
                pass

    # 5. Mid-task handoff -> dev_verify_resume_handoff -> wait_for_control -> deliver
    known_before_ho = {s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {}))}
    with McpClient([str(ctx.cli_bin), "mcp", "--slim"], env=cli_env) as mcp_h:
        mcp_h.initialize(client_name="orbit-quiet-matrix-handoff")
        require_ok(
            mcp_h.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Handoff Flow"})[0],
            "handoff flow open",
        )
        ho_spaces = [
            s["id"]
            for s in _spaces_from_state(cli.call("dev_verify_state", {}))
            if s["id"] not in known_before_ho
        ]
        if len(ho_spaces) != 1:
            raise CheckFailed(f"Expected 1 handoff space, got {ho_spaces!r}")
        ho_id = ho_spaces[0]
        require_ok(mcp_h.call_tool("hand_off", {"reason": "Complete 2FA"})[0], "handoff flow hand_off")

        wfc_result: dict[str, Any] = {}

        def _wait_thread() -> None:
            try:
                res, _, _ = mcp_h.call_tool("wait_for_control", {"timeout_ms": 10000})
                wfc_result["res"] = res
            except Exception as exc:
                wfc_result["exc"] = exc

        t = threading.Thread(target=_wait_thread, daemon=True)
        t.start()
        time.sleep(0.2)
        resumed = cli.call("dev_verify_resume_handoff", {"space_id": ho_id})
        if not resumed.get("resumed"):
            raise CheckFailed(f"Expected dev_verify_resume_handoff to resume {ho_id}, got: {resumed!r}")
        t.join(timeout=8.0)
        if t.is_alive() or "exc" in wfc_result or "res" not in wfc_result:
            raise CheckFailed(f"wait_for_control failed after resume: {wfc_result!r}")
        require_ok(wfc_result["res"], "wait_for_control after resume")

        require_ok(
            mcp_h.call_tool(
                "release",
                {"keep": "all", "name": "Post-2FA Result", "present": "notify", "summary": "done"},
            )[0],
            "handoff flow deliver",
        )
        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: (_find_space(st, ho_id) or {}).get("name") == "Post-2FA Result",
            timeout=5.0,
            label="post-handoff space delivered",
        )


def _wait_for_paint(mcp: McpClient) -> None:
    require_ok(
        mcp.call_tool(
            "eval",
            {
                "expression": (
                    "new Promise((resolve) => "
                    "requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))"
                )
            },
        )[0],
        "wait for 2 animation frames",
    )
    time.sleep(0.08)


def check_defect_osr_frame_integrity(ctx: VerifyContext) -> None:
    # 1. Red page
    ensure_tab(ctx.mcp, ctx.srv.url("/visual-red"))
    require_ok(
        ctx.mcp.call_tool("wait", {"for": "text", "value": "VISUAL_RED", "timeout_ms": 5000})[0],
        "wait VISUAL_RED",
    )
    _wait_for_paint(ctx.mcp)
    res_red, ms_red, raw_red_bytes = ctx.mcp.call_tool("screenshot", {"format": "png"})
    require_ok(res_red, "screenshot /visual-red")
    ctx.record_metric("screenshot_png", ms_red, raw_red_bytes)
    b64_red, _ = result_image_b64(res_red)
    if not b64_red:
        raise CheckFailed("screenshot /visual-red returned no image")
    red_stats = analyze_png_rgb(base64.b64decode(b64_red))
    if red_stats["is_blank"]:
        raise CheckFailed(f"/visual-red OSR frame is blank: {red_stats!r}")
    if red_stats["mean_r"] <= red_stats["mean_b"] + 40.0:
        raise CheckFailed(f"/visual-red frame not predominantly red: {red_stats!r}")

    # 2. Blue page
    ensure_tab(ctx.mcp, ctx.srv.url("/visual-blue"))
    require_ok(
        ctx.mcp.call_tool("wait", {"for": "text", "value": "VISUAL_BLUE", "timeout_ms": 5000})[0],
        "wait VISUAL_BLUE",
    )
    _wait_for_paint(ctx.mcp)
    res_blue, ms_blue, raw_blue_bytes = ctx.mcp.call_tool("screenshot", {"format": "png"})
    require_ok(res_blue, "screenshot /visual-blue")
    ctx.record_metric("screenshot_png", ms_blue, raw_blue_bytes)
    b64_blue, _ = result_image_b64(res_blue)
    if not b64_blue:
        raise CheckFailed("screenshot /visual-blue returned no image")
    blue_stats = analyze_png_rgb(base64.b64decode(b64_blue))
    if blue_stats["is_blank"]:
        raise CheckFailed(f"/visual-blue OSR frame is blank: {blue_stats!r}")
    if blue_stats["mean_b"] <= blue_stats["mean_r"] + 40.0:
        raise CheckFailed(f"/visual-blue frame not predominantly blue: {blue_stats!r}")


def check_defect_cache_coherence(ctx: VerifyContext) -> None:
    ensure_tab(ctx.mcp, ctx.srv.url("/cache-mutate"))
    snap0_res, _, _ = ctx.mcp.call_tool("snapshot")
    snap0 = require_ok(snap0_res, "initial snapshot /cache-mutate")
    mutate_ref = find_ref(snap0, "Mutate DOM")

    # Repeat snapshot -> cached hit
    for _ in range(3):
        c_res, c_ms, c_bytes = ctx.mcp.call_tool("snapshot")
        require_ok(c_res, "cached snapshot /cache-mutate")
        ctx.record_metric("snapshot_cached", c_ms, c_bytes)

    # Mutate #1 -> must immediately invalidate dirty_epoch cache
    require_ok(ctx.mcp.call_tool("click", {"ref": mutate_ref})[0], "click Mutate DOM #1")
    u1_res, u1_ms, u1_bytes = ctx.mcp.call_tool("snapshot")
    snap1 = require_ok(u1_res, "uncached snapshot after mutate #1")
    ctx.record_metric("snapshot_uncached", u1_ms, u1_bytes)
    if "Mutated Action 1" not in snap1:
        raise CheckFailed(f"Stale snapshot cache: 'Mutated Action 1' missing:\n{snap1[:600]}")

    # Mutate #2 -> verify second invalidation
    mutate_ref2 = find_ref(snap1, "Mutate DOM")
    require_ok(ctx.mcp.call_tool("click", {"ref": mutate_ref2})[0], "click Mutate DOM #2")
    u2_res, u2_ms, u2_bytes = ctx.mcp.call_tool("snapshot")
    snap2 = require_ok(u2_res, "uncached snapshot after mutate #2")
    ctx.record_metric("snapshot_uncached", u2_ms, u2_bytes)
    if "Mutated Action 2" not in snap2:
        raise CheckFailed(f"Stale snapshot cache: 'Mutated Action 2' missing:\n{snap2[:600]}")


def check_defect_stealth_and_tamper(ctx: VerifyContext) -> None:
    # 1. Stealth audit
    ensure_tab(ctx.mcp, ctx.srv.url("/stealth"))
    snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /stealth")
    btn_ref = find_ref(snap, "Run Stealth Action")
    require_ok(ctx.mcp.call_tool("click", {"ref": btn_ref})[0], "click Run Stealth Action")
    require_ok(
        ctx.mcp.call_tool("wait", {"for": "text", "value": "STEALTH_ACTION_OK", "timeout_ms": 5000})[0],
        "wait STEALTH_ACTION_OK",
    )
    audit_txt = require_ok(
        ctx.mcp.call_tool("eval", {"expression": "window.runStealthAudit()"})[0],
        "eval runStealthAudit",
    )
    audit = json.loads(audit_txt)
    if audit.get("webdriver") is not False:
        raise CheckFailed(f"navigator.webdriver leak: {audit!r}")
    if audit.get("leakPrepare") is not False or audit.get("leakErrorStack") is not False:
        raise CheckFailed(f"Error stack leak detected: {audit!r}")
    if audit.get("suspectGlobals") != []:
        raise CheckFailed(f"Suspect globals exposed: {audit.get('suspectGlobals')!r}")
    if audit.get("hasChrome") is not True:
        raise CheckFailed(f"window.chrome missing: {audit!r}")

    # 2. Tamper resilience (password redaction covered by agent-safety-and-edge-flows)
    ensure_tab(ctx.mcp, ctx.srv.url("/tamper"))
    t_snap = require_ok(ctx.mcp.call_tool("snapshot")[0], "snapshot /tamper")
    t_ref = find_ref(t_snap, "Survive Tamper")
    require_ok(ctx.mcp.call_tool("click", {"ref": t_ref})[0], "click Survive Tamper")
    t_read = require_ok(ctx.mcp.call_tool("read")[0], "read /tamper")
    if "TAMPER_CLICKED" not in t_read:
        raise CheckFailed(f"Tampered page click did not register:\n{t_read}")


def check_defect_cycle_leak_probe(ctx: VerifyContext) -> None:
    cycles = 6 if ctx.profile == "quick" else 15
    pages = ["/basic", "/spa", "/visual-red"]

    # 1 warmup cycle so spare renderer pools are initialized before sampling baseline.
    warm_open, _, _ = ctx.mcp.call_tool("open", {"url": ctx.srv.url(pages[0])})
    warm_tab = parse_tab_id(require_ok(warm_open, "cycle warmup open"))
    try:
        require_ok(ctx.mcp.call_tool("snapshot", {"tab": warm_tab})[0], "cycle warmup snapshot")
    finally:
        _close_tab_quietly(ctx.mcp, warm_tab)
    time.sleep(0.3)

    start_res = sample_orbit_resources(ctx.root_pid)
    for i in range(cycles):
        url = ctx.srv.url(pages[i % len(pages)])
        open_res, _, _ = ctx.mcp.call_tool("open", {"url": url})
        tab_id = parse_tab_id(require_ok(open_res, f"cycle {i} open"))
        try:
            require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab_id})[0], f"cycle {i} snapshot")
        finally:
            _close_tab_quietly(ctx.mcp, tab_id)

    # Allow closed Chromium renderer processes to finish async teardown before sampling end RSS.
    time.sleep(0.5)
    end_res = sample_orbit_resources(ctx.root_pid)
    rss_delta = round(end_res["total_rss_mb"] - start_res["total_rss_mb"], 2)
    ctx.resources = {
        "cycles": cycles,
        "rss_start_mb": start_res["total_rss_mb"],
        "rss_end_mb": end_res["total_rss_mb"],
        "rss_delta_mb": rss_delta,
        "proc_count": end_res["proc_count"],
        "orphan_session_hosts": end_res["orphan_session_hosts"],
    }

    if not ctx.live and end_res["orphan_session_hosts"] > 0:
        raise CheckFailed(
            f"Found {end_res['orphan_session_hosts']} orphan `orbit __session-host` process(es)"
        )
    if ctx.live and end_res["orphan_session_hosts"] > start_res["orphan_session_hosts"]:
        raise CheckFailed(
            f"Orphan session hosts grew from {start_res['orphan_session_hosts']} "
            f"to {end_res['orphan_session_hosts']}"
        )
    if ctx.root_pid is not None and rss_delta > ctx.max_rss_growth_mb:
        raise CheckFailed(
            f"RSS grew by {rss_delta:.1f} MB over {cycles} cycles "
            f"(limit: {ctx.max_rss_growth_mb:.1f} MB; "
            f"{start_res['total_rss_mb']:.1f} -> {end_res['total_rss_mb']:.1f} MB)"
        )


VerifyCheckFn = Callable[[VerifyContext], None]

def check_agent_missing_tools_and_nav(ctx: VerifyContext) -> None:
    """Cover navigate (url/back/forward/reload), fetch (+save_as), console (+clear), paste, and wait_for_control."""
    open_txt = require_ok(
        ctx.mcp.call_tool("open", {"url": ctx.srv.url("/basic"), "new_tab": True})[0],
        "missing-tools open /basic",
    )
    tab = parse_tab_id(open_txt)
    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-fetch-"))
    try:
        # 1. navigate: url, back, forward, reload
        nav_to = require_ok(
            ctx.mcp.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/page2")})[0],
            "navigate /page2",
        )
        if "/page2" not in nav_to and "Page 2" not in require_ok(
            ctx.mcp.call_tool("read", {"tab": tab})[0], "read after navigate /page2"
        ):
            raise CheckFailed(f"navigate(url) did not reach /page2: {nav_to!r}")

        require_ok(ctx.mcp.call_tool("navigate", {"tab": tab, "action": "back"})[0], "navigate back")
        back_read = require_ok(ctx.mcp.call_tool("read", {"tab": tab})[0], "read after back")
        if "Orbit Basic Fixture" not in back_read:
            raise CheckFailed(f"navigate(back) did not return to /basic:\n{back_read}")

        require_ok(ctx.mcp.call_tool("navigate", {"tab": tab, "action": "forward"})[0], "navigate forward")
        fwd_read = require_ok(ctx.mcp.call_tool("read", {"tab": tab})[0], "read after forward")
        if "Page 2 Destination" not in fwd_read:
            raise CheckFailed(f"navigate(forward) did not reach /page2:\n{fwd_read}")

        require_ok(ctx.mcp.call_tool("navigate", {"tab": tab, "action": "reload"})[0], "navigate reload")
        reload_read = require_ok(ctx.mcp.call_tool("read", {"tab": tab})[0], "read after reload")
        if "Page 2 Destination" not in reload_read:
            raise CheckFailed(f"navigate(reload) lost /page2 content:\n{reload_read}")

        # 2. fetch: authenticated page-context cookie + save_as
        require_ok(
            ctx.mcp.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/cookie?set=fetch_tok_99")})[0],
            "navigate /cookie?set=fetch_tok_99",
        )
        fetch_cookie = require_ok(
            ctx.mcp.call_tool("fetch", {"tab": tab, "url": ctx.srv.url("/api/cookie")})[0],
            "fetch /api/cookie",
        )
        if "fetch_tok_99" not in fetch_cookie:
            raise CheckFailed(f"Authenticated fetch did not send page cookie: {fetch_cookie!r}")

        save_path = tmp_dir / "data.json"
        fetch_saved = require_ok(
            ctx.mcp.call_tool(
                "fetch",
                {"tab": tab, "url": ctx.srv.url("/api/data.json"), "save_as": str(save_path)},
            )[0],
            "fetch save_as",
        )
        if not save_path.exists() or "orbit-fixture" not in save_path.read_text(encoding="utf-8"):
            raise CheckFailed(f"fetch(save_as) did not write expected file ({fetch_saved!r})")

        # 3. console: log/warn/error capture + clear=True
        require_ok(
            ctx.mcp.call_tool(
                "eval",
                {
                    "tab": tab,
                    "expression": (
                        "console.log('ORBIT_LOG_1');"
                        "console.warn('ORBIT_WARN_2');"
                        "console.error('ORBIT_ERR_3');"
                        "true"
                    ),
                },
            )[0],
            "emit console messages",
        )
        con_txt = require_ok(
            ctx.mcp.call_tool("console", {"tab": tab, "clear": False})[0],
            "console list",
        )
        for marker in ("ORBIT_LOG_1", "ORBIT_WARN_2", "ORBIT_ERR_3"):
            if marker not in con_txt:
                raise CheckFailed(f"Missing console message {marker!r} in:\n{con_txt}")

        require_ok(ctx.mcp.call_tool("console", {"tab": tab, "clear": True})[0], "console clear=true")
        con_after = require_ok(ctx.mcp.call_tool("console", {"tab": tab})[0], "console after clear")
        if "ORBIT_LOG_1" in con_after or "ORBIT_ERR_3" in con_after:
            raise CheckFailed(f"console(clear=true) did not clear messages:\n{con_after}")

        # 4. paste: plain text + optional HTML into focused editor
        require_ok(
            ctx.mcp.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/contenteditable")})[0],
            "navigate /contenteditable",
        )
        ce_snap = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot /contenteditable")
        editor_ref = find_ref(ce_snap, "Rich Editor")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": editor_ref})[0], "focus Rich Editor")
        require_ok(
            ctx.mcp.call_tool(
                "paste",
                {"tab": tab, "text": "PASTE_PLAIN_OK", "html": "<b>PASTE_HTML_OK</b>"},
            )[0],
            "paste plain+html",
        )
        pasted_val = require_ok(
            ctx.mcp.call_tool(
                "eval",
                {"tab": tab, "expression": "document.getElementById('editor').innerText"},
            )[0],
            "read pasted editor text",
        )
        if "PASTE_PLAIN_OK" not in pasted_val and "PASTE_HTML_OK" not in pasted_val:
            raise CheckFailed(f"paste did not populate editor: {pasted_val!r}")

        # 5. wait_for_control: immediate resume when unpaused + bounded timeout when paused
        wfc_res, _, _ = ctx.mcp.call_tool("wait_for_control", {"timeout_ms": 1000})
        wfc_txt = require_ok(wfc_res, "wait_for_control unpaused")
        wfc_structured = wfc_res.get("structuredContent") if isinstance(wfc_res, dict) else None
        if isinstance(wfc_structured, dict) and wfc_structured.get("resumed") is not True:
            raise CheckFailed(f"Expected resumed=true when not paused, got: {wfc_structured!r}")
        if "handed control back" not in wfc_txt.lower():
            raise CheckFailed(f"Unexpected wait_for_control unpaused text: {wfc_txt!r}")

        if not ctx.live and ctx.app is not None:
            with ctx.app.mcp_client() as mcp_wfc:
                mcp_wfc.initialize(client_name="orbit-verify-wfc")
                require_ok(
                    mcp_wfc.call_tool("open", {"url": ctx.srv.url("/basic")})[0],
                    "wfc open",
                )
                require_ok(
                    mcp_wfc.call_tool("hand_off", {"reason": "test wait_for_control timeout"})[0],
                    "wfc hand_off",
                )
                wfc_to_res, _, _ = mcp_wfc.call_tool("wait_for_control", {"timeout_ms": 1000}, timeout=10.0)
                wfc_to_txt = require_ok(wfc_to_res, "wait_for_control paused timeout")
                wfc_to_sc = wfc_to_res.get("structuredContent") if isinstance(wfc_to_res, dict) else None
                if isinstance(wfc_to_sc, dict) and wfc_to_sc.get("resumed") is not False:
                    raise CheckFailed(f"Expected resumed=false on timeout, got: {wfc_to_sc!r}")
                if "timed out" not in wfc_to_txt.lower():
                    raise CheckFailed(f"Expected timeout message from wait_for_control: {wfc_to_txt!r}")
                _release_quietly(mcp_wfc, "cleanup wfc")
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)
        _close_tab_quietly(ctx.mcp, tab)


def check_agent_realworld_spa_and_occlusion(ctx: VerifyContext) -> None:
    """Test delayed hydration, sticky-header/modal occlusion, shadow+iframe+stale-ref recovery, and 10k virtualized list."""
    open_txt = require_ok(
        ctx.mcp.call_tool("open", {"url": ctx.srv.url("/spa-torture"), "new_tab": True})[0],
        "open /spa-torture",
    )
    tab = parse_tab_id(open_txt)
    try:
        # 1. Delayed-hydration controlled input
        require_ok(
            ctx.mcp.call_tool("wait", {"tab": tab, "for": "text", "value": "HYDRATED_READY", "timeout_ms": 5000})[0],
            "wait HYDRATED_READY",
        )
        snap = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot /spa-torture")
        inp_ref = find_ref(snap, "Hydrated Name")
        require_ok(
            ctx.mcp.call_tool("type", {"tab": tab, "ref": inp_ref, "text": "HydratedUser"})[0],
            "type Hydrated Name",
        )
        snap_after_type = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot after hydration type")
        sub_ref = find_ref(snap_after_type, "Hydrated Submit")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": sub_ref})[0], "click Hydrated Submit")
        read_hyd = require_ok(ctx.mcp.call_tool("read", {"tab": tab})[0], "read after Hydrated Submit")
        if "HYDRATED_SUBMITTED:HydratedUser" not in read_hyd:
            raise CheckFailed(f"Delayed-hydration submit failed:\n{read_hyd}")

        # 2. Off-screen button below fixed sticky header + occluded modal overlay
        require_ok(ctx.mcp.call_tool("scroll", {"tab": tab, "direction": "down", "amount": 1500})[0], "scroll down to Below Header Target")
        snap_below = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot below header")
        below_ref = find_ref(snap_below, "Below Header Target")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": below_ref})[0], "click Below Header Target")
        below_out = require_ok(
            ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.getElementById('below-header-out').textContent"})[0],
            "read below-header-out",
        )
        if "BELOW_HEADER_CLICKED" not in below_out:
            raise CheckFailed(f"Below-header click did not register: {below_out!r}")

        # Scroll back to top and test occlusion
        require_ok(ctx.mcp.call_tool("scroll", {"tab": tab, "direction": "up", "amount": 1500})[0], "scroll up")
        snap_top = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot top")
        toggle_ref = find_ref(snap_top, "Toggle Overlay")
        occluded_ref = find_ref(snap_top, "Occluded Target")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": toggle_ref})[0], "show overlay")
        # Clicking occluded target must NOT fire its click handler while overlay covers it
        ctx.mcp.call_tool("click", {"tab": tab, "ref": occluded_ref})
        occ_while = require_ok(
            ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.getElementById('occluded-out').textContent"})[0],
            "read occluded-out while covered",
        )
        if "OCCLUDED_CLICKED" in occ_while:
            raise CheckFailed(f"Occluded button fired despite modal overlay: {occ_while!r}")

        snap_covered = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot covered")
        toggle_ref2 = find_ref(snap_covered, "Toggle Overlay")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": toggle_ref2})[0], "hide overlay")
        snap_uncovered = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot uncovered")
        occluded_ref2 = find_ref(snap_uncovered, "Occluded Target")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": occluded_ref2})[0], "click uncovered target")
        occ_after = require_ok(
            ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.getElementById('occluded-out').textContent"})[0],
            "read occluded-out after uncover",
        )
        if "OCCLUDED_CLICKED" not in occ_after:
            raise CheckFailed(f"Uncovered target click failed: {occ_after!r}")

        # 3. Open Shadow DOM + nested iframe + stale-ref invalidation & re-snapshot recovery
        full_snap = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": tab, "interactive": False})[0],
            "snapshot shadow+iframe",
        )
        for expected in ("Torture Shadow Action", "Same Origin Iframe", "Remountable Target"):
            if expected not in full_snap:
                raise CheckFailed(f"Missing {expected!r} in /spa-torture snapshot:\n{full_snap}")

        shadow_ref = find_ref(full_snap, "Torture Shadow Action")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": shadow_ref})[0], "click shadow button")
        shadow_out = require_ok(
            ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.getElementById('torture-shadow-out').textContent"})[0],
            "read shadow out",
        )
        if "SHADOW_CLICKED" not in shadow_out:
            raise CheckFailed(f"Shadow DOM button click failed: {shadow_out!r}")

        stale_ref = find_ref(full_snap, "Remountable Target")
        trigger_ref = find_ref(full_snap, "Trigger Remount")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": trigger_ref})[0], "click Trigger Remount")
        stale_res, _, _ = ctx.mcp.call_tool("click", {"tab": tab, "ref": stale_ref})
        if not stale_res.get("isError"):
            raise CheckFailed(f"Expected stale ref click to fail after DOM remount, got: {result_text(stale_res)!r}")

        remount_snap = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "re-snapshot after remount")
        new_ref = find_ref(remount_snap, "Remounted Target")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": new_ref})[0], "click Remounted Target")
        remount_out = require_ok(
            ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.getElementById('remount-out').textContent"})[0],
            "read remount-out",
        )
        if "REMOUNTED_CLICKED" not in remount_out:
            raise CheckFailed(f"Re-snapshot recovery click failed: {remount_out!r}")

        # 4. 10,000-row virtualized list: incremental scroll + snapshot finds deep row
        virt_snap_0 = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": tab, "interactive": False})[0],
            "snapshot virt list initial",
        )
        virt_ref = find_ref(virt_snap_0, "Virtual Row #0")
        require_ok(
            ctx.mcp.call_tool("scroll", {"tab": tab, "ref": virt_ref, "direction": "down", "amount": 3000})[0],
            "scroll virtualized list down 3000px",
        )
        virt_snap_1 = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": tab, "interactive": False})[0],
            "snapshot virt list after scroll",
        )
        if not re.search(r"Virtual Row #(?:[5-9]\d|\d{3,})", virt_snap_1):
            raise CheckFailed(f"Expected deep virtualized row (>= #50) after scroll:\n{virt_snap_1}")
    finally:
        _close_tab_quietly(ctx.mcp, tab)


def check_agent_script_run_and_sessions(ctx: VerifyContext) -> None:
    """Test real `orbit run` CLI, cross-call `--session` persistence, Promise.all partial-failure isolation, and agents_quiet."""
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    session_id = f"verify-sess-{os.getpid()}"

    # 1. Real `orbit run` CLI binary with cross-call `--session` persistence
    basic_url = ctx.srv.url("/basic")
    step1_code = (
        f"const page = await orbit.open({json.dumps(basic_url)});\n"
        "const marker = 'SESSION_PERSIST_42';\n"
        "return { marker, title: await page.eval('document.title') };"
    )
    try:
        r1 = subprocess.run(
            [str(ctx.cli_bin), "run", "--session", session_id, "--reset", "--json", "-e", step1_code],
            env=cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if r1.returncode != 0:
            raise CheckFailed(f"`orbit run` step 1 failed (rc={r1.returncode}): {r1.stderr.strip() or r1.stdout.strip()}")
        d1 = json.loads(r1.stdout)
        d1_val = d1.get("value", d1)
        if d1_val.get("marker") != "SESSION_PERSIST_42":
            raise CheckFailed(f"`orbit run` step 1 unexpected output: {d1!r}")

        step2_code = "return { marker, title: await page.eval('document.title') };"
        r2 = subprocess.run(
            [str(ctx.cli_bin), "run", "--session", session_id, "--json", "-e", step2_code],
            env=cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if r2.returncode != 0:
            raise CheckFailed(f"`orbit run` step 2 failed (rc={r2.returncode}): {r2.stderr.strip() or r2.stdout.strip()}")
        d2 = json.loads(r2.stdout)
        d2_val = d2.get("value", d2)
        if d2_val.get("marker") != "SESSION_PERSIST_42" or "Orbit Basic Fixture" not in str(d2_val.get("title", "")):
            raise CheckFailed(f"`orbit run` session did not persist across calls: {d2!r}")

        # Cross-run error attribution: helper defined in step3 throws when called on line 2 of step4
        step3_code = "function helperBoom() {\n  return missingVar.x;\n}\nreturn true;"
        r3 = subprocess.run(
            [str(ctx.cli_bin), "run", "--session", session_id, "--json", "-e", step3_code],
            env=cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if r3.returncode != 0:
            raise CheckFailed(f"`orbit run` step 3 failed: {r3.stderr.strip() or r3.stdout.strip()}")
        step4_code = "const ok = 1;\nhelperBoom();"
        r4 = subprocess.run(
            [str(ctx.cli_bin), "run", "--session", session_id, "--json", "-e", step4_code],
            env=cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        err4 = (r4.stderr + "\n" + r4.stdout).strip()
        if r4.returncode == 0 or "script line 2:" not in err4 or "helperBoom()" not in err4:
            raise CheckFailed(f"Cross-run error attribution misattributed line/snippet: {err4!r}")
    finally:
        close_res = subprocess.run(
            [str(ctx.cli_bin), "session", "close", session_id],
            env=cli_env,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        # Ensure __session-host finishes exiting before downstream leak probes.
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            chk = subprocess.run(
                ["pgrep", "-f", f"__session-host.*{session_id}"],
                capture_output=True,
                text=True,
                check=False,
            )
            if chk.returncode != 0:
                break
            time.sleep(0.05)
        if close_res.returncode != 0:
            raise CheckFailed(
                f"`orbit session close` failed (rc={close_res.returncode}): "
                f"{close_res.stderr.strip() or close_res.stdout.strip()}"
            )

    # 2. `script` tool Promise.all partial-failure isolation
    page2_url = ctx.srv.url("/page2")
    parallel_code = (
        f"const p1 = await orbit.open({json.dumps(basic_url)});\n"
        f"const p2 = await orbit.open({json.dumps(page2_url)});\n"
        "const [okTitle, errRes] = await Promise.all([\n"
        "  p1.eval('document.title'),\n"
        "  p2.click('nonexistent-ref-999').then(() => ({ ok: true }), (e) => ({ ok: false, err: String(e) })),\n"
        "]);\n"
        "const p1Snap = await p1.snapshot();\n"
        "await p1.close();\n"
        "await p2.close();\n"
        "return { okTitle, errRes, p1SnapOk: p1Snap.includes('Submit Form') };"
    )
    par_txt = require_ok(
        ctx.mcp.call_tool("script", {"code": parallel_code, "timeout_ms": 30000}, timeout=35.0)[0],
        "script Promise.all partial-failure",
    )
    par_data = json.loads(par_txt)
    if "Orbit Basic Fixture" not in str(par_data.get("okTitle", "")):
        raise CheckFailed(f"Sibling tab failed in Promise.all: {par_data!r}")
    if par_data.get("errRes", {}).get("ok") is not False:
        raise CheckFailed(f"Expected failing tab click error to be caught: {par_data!r}")
    if par_data.get("p1SnapOk") is not True:
        raise CheckFailed(f"Sibling tab snapshot corrupted after peer failure: {par_data!r}")

    # 3. `agents_quiet: true` non-intrusiveness during open/click/type
    if not ctx.live and ctx.cli is not None:
        before_st = ctx.cli.call("dev_verify_state", {})
        normals_before = before_st.get("normal_windows") or []
        initial_active = normals_before[0].get("active_space_id") if normals_before else None
        q_open = require_ok(
            ctx.mcp.call_tool("open", {"url": basic_url, "new_tab": True})[0],
            "quiet open /basic",
        )
        q_tab = parse_tab_id(q_open)
        try:
            q_snap = require_ok(ctx.mcp.call_tool("snapshot", {"tab": q_tab})[0], "quiet snapshot")
            q_name = find_ref(q_snap, "Name")
            require_ok(ctx.mcp.call_tool("type", {"tab": q_tab, "ref": q_name, "text": "Quiet"})[0], "quiet type")
            q_sub = find_ref(q_snap, SUBMIT_FORM_LABEL)
            require_ok(ctx.mcp.call_tool("click", {"tab": q_tab, "ref": q_sub})[0], "quiet click")
            after_st = ctx.cli.call("dev_verify_state", {})
            normals_after = after_st.get("normal_windows") or []
            after_active = normals_after[0].get("active_space_id") if normals_after else None
            if initial_active is not None and after_active != initial_active:
                raise CheckFailed(
                    f"agents_quiet non-intrusiveness violated: active_space_id changed from {initial_active!r} to {after_active!r}"
                )
        finally:
            _close_tab_quietly(ctx.mcp, q_tab)


def check_agent_snapshot_scale_and_unicode(ctx: VerifyContext) -> None:
    """Test /large 2,500-node snapshot scale, CJK+emoji fidelity, and confirm()/prompt() dialogs."""
    # 1. /large 2,500-node fixture
    open_large = require_ok(
        ctx.mcp.call_tool("open", {"url": ctx.srv.url("/large"), "new_tab": True})[0],
        "open /large",
    )
    large_tab = parse_tab_id(open_large)
    try:
        t0 = time.perf_counter()
        large_snap = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": large_tab, "interactive": False})[0],
            "snapshot /large",
        )
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        ctx.record_metric("snapshot_uncached", elapsed_ms, len(large_snap.encode("utf-8")))
        if "Orbit Large Fixture" not in large_snap or "Action 0" not in large_snap:
            raise CheckFailed(f"/large snapshot missing expected content (len={len(large_snap)}):\n{large_snap[:300]}")
        if elapsed_ms > 10000.0:
            raise CheckFailed(f"/large snapshot exceeded 10s latency budget: {elapsed_ms:.1f}ms")
    finally:
        _close_tab_quietly(ctx.mcp, large_tab)

    # 2. CJK + emoji fidelity & confirm()/prompt() dialogs
    open_uni = require_ok(
        ctx.mcp.call_tool("open", {"url": ctx.srv.url("/unicode"), "new_tab": True})[0],
        "open /unicode",
    )
    uni_tab = parse_tab_id(open_uni)
    try:
        uni_snap = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": uni_tab, "interactive": False})[0],
            "snapshot /unicode",
        )
        uni_read = require_ok(ctx.mcp.call_tool("read", {"tab": uni_tab})[0], "read /unicode")
        for token in ("你好世界", "🚀", "ブラウザ", "确认提交 🎉"):
            if token not in uni_snap or token not in uni_read:
                raise CheckFailed(f"Unicode/emoji token {token!r} corrupted in snapshot/read")

        # confirm(false)
        require_ok(
            ctx.mcp.call_tool(
                "eval",
                {
                    "tab": uni_tab,
                    "expression": (
                        "setTimeout(() => {"
                        "  const ok = window.confirm('CONFIRM_Q');"
                        "  document.getElementById('dlg-confirm-out').textContent = 'CONFIRM:' + ok;"
                        "}, 20); true"
                    ),
                },
            )[0],
            "schedule confirm",
        )
        _poll_until(
            lambda: ctx.mcp.call_tool("dialog", {"tab": uni_tab, "accept": False})[0],
            lambda res: not res.get("isError"),
            timeout=3.0,
            label="dismiss confirm",
        )
        require_ok(
            ctx.mcp.call_tool("wait", {"tab": uni_tab, "for": "text", "value": "CONFIRM:false", "timeout_ms": 5000})[0],
            "wait CONFIRM:false",
        )

        # prompt(accept=true, prompt_text=...)
        require_ok(
            ctx.mcp.call_tool(
                "eval",
                {
                    "tab": uni_tab,
                    "expression": (
                        "setTimeout(() => {"
                        "  const v = window.prompt('PROMPT_Q', 'default');"
                        "  document.getElementById('dlg-prompt-out').textContent = 'PROMPT:' + v;"
                        "}, 20); true"
                    ),
                },
            )[0],
            "schedule prompt",
        )
        _poll_until(
            lambda: ctx.mcp.call_tool("dialog", {"tab": uni_tab, "accept": True, "prompt_text": "ORBIT_PROMPT_42"})[0],
            lambda res: not res.get("isError"),
            timeout=3.0,
            label="accept prompt",
        )
        require_ok(
            ctx.mcp.call_tool("wait", {"tab": uni_tab, "for": "text", "value": "PROMPT:ORBIT_PROMPT_42", "timeout_ms": 5000})[0],
            "wait PROMPT:ORBIT_PROMPT_42",
        )

        # Verify no deadlock on subsequent snapshot & eval
        post_eval = require_ok(ctx.mcp.call_tool("eval", {"tab": uni_tab, "expression": "1 + 1"})[0], "post-dialog eval")
        if "2" not in post_eval:
            raise CheckFailed(f"Post-dialog eval failed: {post_eval!r}")
        require_ok(ctx.mcp.call_tool("snapshot", {"tab": uni_tab})[0], "post-dialog snapshot")
    finally:
        _close_tab_quietly(ctx.mcp, uni_tab)


def check_agent_v021_qa_regressions(ctx: VerifyContext) -> None:
    """Quick E2E regressions for v0.2.1 QA fixes: dialog refusal, runaway eval, readonly type, Meta+a, inline SVG."""
    tab = ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    # 1. Runaway eval timeout stop + immediate recovery
    runaway_res, _, _ = ctx.mcp.call_tool(
        "eval", {"tab": tab, "expression": "while (true) {}", "timeout_ms": 400}, timeout=8.0
    )
    if not runaway_res.get("isError"):
        raise CheckFailed(f"Expected runaway eval to fail/timeout, got: {result_text(runaway_res)!r}")
    recovered = require_ok(ctx.mcp.call_tool("eval", {"tab": tab, "expression": "1 + 1"})[0], "eval after runaway")
    if "2" not in recovered:
        raise CheckFailed(f"Tab unusable after runaway eval stop: {recovered!r}")

    # 2. macOS Meta+a + Backspace on editable input
    snap = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab})[0], "snapshot /basic")
    name_ref = find_ref(snap, "Name")
    require_ok(ctx.mcp.call_tool("type", {"tab": tab, "ref": name_ref, "text": "OrbitQA"})[0], "type OrbitQA")
    require_ok(ctx.mcp.call_tool("press", {"tab": tab, "key": "Meta+a"})[0], "press Meta+a")
    require_ok(ctx.mcp.call_tool("press", {"tab": tab, "key": "Backspace"})[0], "press Backspace")
    val = require_ok(
        ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.querySelector('input[name=name]')?.value ?? ''"})[0],
        "check input cleared",
    )
    if "OrbitQA" in val:
        raise CheckFailed(f"Meta+a + Backspace did not clear input: {val!r}")

    # 3. Inline <svg> locator does not throw
    loc_tab = ensure_tab(ctx.mcp, ctx.srv.url("/locators"))
    require_ok(
        ctx.mcp.call_tool(
            "eval",
            {
                "tab": loc_tab,
                "expression": "document.body.insertAdjacentHTML('beforeend', '<svg><title>SvgMark</title></svg>'); true",
            },
        )[0],
        "inject inline svg",
    )
    require_ok(ctx.mcp.call_tool("click", {"tab": loc_tab, "locator": "text=Shadow Action"})[0], "locator with inline svg")

    # 4. Open JS alert -> page-hitting calls refuse fast (<3s) and recover after dialog accept
    require_ok(
        ctx.mcp.call_tool(
            "eval",
            {"tab": loc_tab, "expression": "setTimeout(() => alert('QA_BLOCK'), 10); true"},
        )[0],
        "schedule alert",
    )
    _poll_until(
        lambda: ctx.mcp.call_tool("snapshot", {"tab": loc_tab})[0],
        lambda res: bool(res.get("isError")),
        timeout=3.0,
        label="snapshot fast refusal while dialog open",
    )
    t0 = time.perf_counter()
    eval_blocked, _, _ = ctx.mcp.call_tool("eval", {"tab": loc_tab, "expression": "1 + 1"}, timeout=5.0)
    elapsed = time.perf_counter() - t0
    if not eval_blocked.get("isError") or elapsed > 3.0:
        raise CheckFailed(f"Expected fast dialog refusal for eval, got isError={eval_blocked.get('isError')} in {elapsed:.2f}s")
    require_ok(ctx.mcp.call_tool("dialog", {"tab": loc_tab, "accept": True})[0], "accept QA_BLOCK")


def check_agent_snapshot_compression(ctx: VerifyContext) -> None:
    """Verify compact + list-folding snapshot reduces dense-list bytes >=35% while keeping refs clickable."""
    tab = ensure_tab(ctx.mcp, ctx.srv.url("/dense-list"))
    try:
        full_snap = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": tab, "scope": "full", "compact": False})[0],
            "snapshot full uncompressed",
        )
        compact_res, _, _ = ctx.mcp.call_tool(
            "snapshot", {"tab": tab, "scope": "full", "compact": True}
        )
        compact_snap = require_ok(compact_res, "snapshot full compact")
        if "[… +" not in compact_snap:
            raise CheckFailed(f"Expected list-folding marker `[… +` in compact snapshot: {compact_snap[:400]!r}")
        if len(compact_snap) > int(0.65 * len(full_snap)):
            raise CheckFailed(
                f"Compact snapshot did not achieve >=35% reduction: compact={len(compact_snap)}B vs full={len(full_snap)}B"
            )
        # First item ref remains clickable in compact mode.
        first_ref = find_ref(compact_snap, "Claim ITEM-001")
        require_ok(ctx.mcp.call_tool("click", {"tab": tab, "ref": first_ref})[0], "click first folded-list ref")
        _poll_until(
            lambda: require_ok(
                ctx.mcp.call_tool("eval", {"tab": tab, "expression": "document.getElementById('dense-status')?.textContent || ''"})[0],
                "read dense-status",
            ),
            lambda txt: "SELECTED:ITEM-001" in txt,
            timeout=3.0,
            label="dense-status SELECTED:ITEM-001",
        )
        # Explicit fold_lists=False restores all items.
        unfolded_snap = require_ok(
            ctx.mcp.call_tool("snapshot", {"tab": tab, "scope": "full", "compact": True, "fold_lists": False})[0],
            "snapshot fold_lists=false",
        )
        if "[… +" in unfolded_snap:
            raise CheckFailed("Expected fold_lists=false to disable folding")
        if "Claim ITEM-087" not in unfolded_snap:
            raise CheckFailed("Expected unfolded snapshot to include Claim ITEM-087")
    finally:
        _close_tab_quietly(ctx.mcp, tab)


def check_agent_audit_log(ctx: VerifyContext) -> None:
    """Verify agent-audit.jsonl exists with 0600 perms, valid JSONL, secret redaction, and `orbit audit` CLI."""
    tab = ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    try:
        # Trigger a tool call containing a sensitive cookie value to verify redaction.
        require_ok(
            ctx.mcp.call_tool(
                "cookies",
                {
                    "action": "set",
                    "cookies": [
                        {
                            "name": "audit_test_cookie",
                            "value": "SUPER_SECRET_COOKIE_VALUE_XYZ",
                            "url": ctx.srv.url("/basic"),
                        }
                    ],
                },
            )[0],
            "set cookie for audit redaction check",
        )
        require_ok(
            ctx.mcp.call_tool("cookies", {"action": "delete", "name": "audit_test_cookie", "url": ctx.srv.url("/basic")})[0],
            "delete audit test cookie",
        )
    finally:
        _close_tab_quietly(ctx.mcp, tab)

    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    sock_path = cli_env.get("ORBIT_DEV_AGENT_SOCKET")
    cmd = [str(ctx.cli_bin), "audit", "--tail", "25", "--json"]
    if sock_path:
        audit_path = pathlib.Path(sock_path).parent / "agent-audit.jsonl"
        if not audit_path.exists():
            raise CheckFailed(f"Expected audit log at {audit_path}")
        mode = stat.S_IMODE(audit_path.stat().st_mode)
        if mode != 0o600:
            raise CheckFailed(f"Expected 0600 permissions on {audit_path}, got {oct(mode)}")
        raw_lines = [ln for ln in audit_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
        if not raw_lines:
            raise CheckFailed(f"Audit log {audit_path} is empty")
        for ln in raw_lines[-20:]:
            entry = json.loads(ln)
            for key in ("ts", "tool", "ok", "ms"):
                if key not in entry:
                    raise CheckFailed(f"Missing {key!r} in audit JSONL entry: {entry!r}")
            if "SUPER_SECRET_COOKIE_VALUE_XYZ" in ln:
                raise CheckFailed("Unredacted cookie secret found in agent-audit.jsonl")
        cmd.extend(["--path", str(audit_path)])

    proc = subprocess.run(cmd, env=cli_env, capture_output=True, text=True, timeout=15, check=False)
    if proc.returncode != 0:
        raise CheckFailed(f"`orbit audit` failed (rc={proc.returncode}): {proc.stderr.strip() or proc.stdout.strip()}")
    parsed = json.loads(proc.stdout)
    if parsed.get("count", 0) < 1 or not parsed.get("entries"):
        raise CheckFailed(f"`orbit audit --json` returned no entries: {parsed!r}")


def check_agent_native_orbit_control(ctx: VerifyContext) -> None:
    """Verify native Orbit tools (`space`, `split`, `pins`, `history`, `extensions`, `downloads`), SDK, and read_only."""
    cli_env = ctx.app.cli_env() if ctx.app is not None else dict(os.environ)
    tab1 = ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    tab2 = parse_tab_id(
        require_ok(
            ctx.mcp.call_tool("open", {"url": ctx.srv.url("/page2"), "new_tab": True})[0],
            "open tab2 for native control",
        )
    )
    created_space_id: int | None = None
    created_folder_id: int | None = None
    try:
        # 1. `space`: info, create, rename, list_tabs, suspend, wake, delete
        info_txt = require_ok(ctx.mcp.call_tool("space", {"action": "info"})[0], "space info")
        if "tab(s)" not in info_txt:
            raise CheckFailed(f"Unexpected space info text: {info_txt!r}")
        sp_txt = require_ok(
            ctx.mcp.call_tool("space", {"action": "create", "name": "VerifyNativeSpace"})[0],
            "space create",
        )
        m_sp = re.search(r"Created space (\d+)", sp_txt)
        if not m_sp:
            raise CheckFailed(f"Expected Created space ID in: {sp_txt!r}")
        created_space_id = int(m_sp.group(1))
        require_ok(
            ctx.mcp.call_tool("space", {"action": "rename", "space": str(created_space_id), "name": "VerifyNativeRenamed"})[0],
            "space rename",
        )
        require_ok(ctx.mcp.call_tool("space", {"action": "list_tabs"})[0], "space list_tabs")
        require_ok(ctx.mcp.call_tool("space", {"action": "suspend"})[0], "space suspend")
        require_ok(ctx.mcp.call_tool("space", {"action": "wake"})[0], "space wake")
        require_ok(
            ctx.mcp.call_tool("space", {"action": "delete", "space": str(created_space_id)})[0],
            "space delete",
        )
        created_space_id = None

        # 2. `split`: status on background space, and join/set_layout/separate on active space via take_over
        require_ok(ctx.mcp.call_tool("split", {"action": "status"})[0], "split status")
        with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as split_mcp:
            split_mcp.initialize(client_name="orbit-verify-native-split")
            require_ok(split_mcp.call_tool("take_over", {"reason": "verify native split"})[0], "take_over for split")
            sp_t1 = parse_tab_id(
                require_ok(split_mcp.call_tool("open", {"url": ctx.srv.url("/basic"), "new_tab": True})[0], "split open t1")
            )
            sp_t2 = parse_tab_id(
                require_ok(split_mcp.call_tool("open", {"url": ctx.srv.url("/page2"), "new_tab": True})[0], "split open t2")
            )
            require_ok(
                split_mcp.call_tool("split", {"action": "join", "tab": sp_t1, "other_tab": sp_t2})[0],
                "split join",
            )
            require_ok(
                split_mcp.call_tool("split", {"action": "set_layout", "layout": "cols2"})[0],
                "split set_layout",
            )
            require_ok(split_mcp.call_tool("split", {"action": "separate"})[0], "split separate")
            require_ok(split_mcp.call_tool("release", {"summary": "split verify"})[0], "release split_mcp")

        # 3. `pins`: pin, list, folder_create, folder_move, folder_delete, unpin, favorite, unfavorite
        require_ok(ctx.mcp.call_tool("pins", {"action": "pin", "tab": tab1})[0], "pins pin")
        f_txt = require_ok(
            ctx.mcp.call_tool("pins", {"action": "folder_create", "name": "VerifyFolder"})[0],
            "pins folder_create",
        )
        m_f = re.search(r"Created folder (\d+)", f_txt)
        if not m_f:
            raise CheckFailed(f"Expected Created folder ID in: {f_txt!r}")
        created_folder_id = int(m_f.group(1))
        require_ok(
            ctx.mcp.call_tool("pins", {"action": "folder_move", "tab": tab1, "folder_id": str(created_folder_id)})[0],
            "pins folder_move",
        )
        pins_txt = require_ok(ctx.mcp.call_tool("pins", {"action": "list"})[0], "pins list")
        if "1 pinned tab(s), 1 folder(s)" not in pins_txt:
            raise CheckFailed(f"Expected 1 pinned tab and 1 folder in pins list: {pins_txt!r}")
        require_ok(
            ctx.mcp.call_tool("pins", {"action": "folder_delete", "folder_id": str(created_folder_id)})[0],
            "pins folder_delete",
        )
        created_folder_id = None
        require_ok(ctx.mcp.call_tool("pins", {"action": "unpin", "tab": tab1})[0], "pins unpin")
        require_ok(ctx.mcp.call_tool("pins", {"action": "favorite", "tab": tab2})[0], "pins favorite")
        require_ok(ctx.mcp.call_tool("pins", {"action": "unfavorite", "tab": tab2})[0], "pins unfavorite")

        # 4. `history`, `extensions`, `downloads`
        require_ok(ctx.mcp.call_tool("history", {"action": "recent", "limit": 5})[0], "history recent")
        require_ok(ctx.mcp.call_tool("history", {"action": "search", "query": "basic"})[0], "history search")
        require_ok(ctx.mcp.call_tool("extensions", {"action": "list"})[0], "extensions list")
        require_ok(ctx.mcp.call_tool("downloads", {"action": "list", "limit": 5})[0], "downloads list")

        # 5. QuickJS `orbit run` SDK forwarding
        sdk_code = (
            "const sp = await orbit.space('info');\n"
            "const st = await orbit.split('status');\n"
            "const pn = await orbit.pins('list');\n"
            "const hs = await orbit.history({ action: 'recent', limit: 3 });\n"
            "const ex = await orbit.extensions('list');\n"
            "return { hasSpace: Boolean(sp.space), hasSplit: typeof st.split === 'object' || 'split' in st, "
            "hasPins: Array.isArray(pn.pinned) && Array.isArray(pn.favorites) && Array.isArray(pn.folders), hasHistory: Array.isArray(hs.entries), hasExt: Array.isArray(ex.extensions) };"
        )
        r = subprocess.run(
            [str(ctx.cli_bin), "run", "--json", "-e", sdk_code],
            env=cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if r.returncode != 0:
            raise CheckFailed(f"`orbit run` native SDK failed (rc={r.returncode}): {r.stderr.strip() or r.stdout.strip()}")
        val = json.loads(r.stdout).get("value", {})
        if not all(val.get(k) for k in ("hasSpace", "hasSplit", "hasPins", "hasHistory", "hasExt")):
            raise CheckFailed(f"`orbit run` native SDK returned incomplete flags: {val!r}")

        # 6. `read_only` guardrail allows native reads and refuses native mutations
        with McpClient([str(ctx.cli_bin), "mcp"], env=cli_env) as ro_mcp:
            ro_mcp.initialize(client_name="orbit-verify-native-readonly")
            require_ok(
                ro_mcp.call_tool("open", {"url": ctx.srv.url("/basic"), "read_only": True})[0],
                "open read_only for native tools",
            )
            for read_call in (
                ("space", {"action": "info"}),
                ("split", {"action": "status"}),
                ("pins", {"action": "list"}),
                ("history", {"action": "recent", "limit": 2}),
                ("extensions", {"action": "list"}),
                ("downloads", {"action": "list"}),
            ):
                require_ok(ro_mcp.call_tool(read_call[0], read_call[1])[0], f"read_only allows {read_call[0]}")
            for write_call in (
                ("space", {"action": "create", "name": "BlockedSpace"}),
                ("pins", {"action": "folder_create", "name": "BlockedFolder"}),
                ("history", {"action": "forget", "url": "https://example.com"}),
                ("downloads", {"action": "cancel", "id": 99999}),
            ):
                _require_refused(
                    ro_mcp.call_tool(write_call[0], write_call[1])[0],
                    f"read_only refuses {write_call[0]}:{write_call[1]['action']}",
                    "read_only",
                )
            require_ok(ro_mcp.call_tool("release", {"summary": "native readonly check"})[0], "release ro_mcp")
    finally:
        if created_folder_id is not None:
            ctx.mcp.call_tool("pins", {"action": "folder_delete", "folder_id": str(created_folder_id)})
        if created_space_id is not None:
            ctx.mcp.call_tool("space", {"action": "delete", "space": str(created_space_id)})
        _close_tab_quietly(ctx.mcp, tab2)
        _close_tab_quietly(ctx.mcp, tab1)


def check_agent_adblock(ctx: VerifyContext) -> None:
    """Verify native CEF IO-thread adblock blocks external ad script while bypassing 127.0.0.1 and toggling per-Space."""
    tab = ensure_tab(ctx.mcp, ctx.srv.url("/adblock-test"))
    try:
        state = _poll_until(
            lambda: json.loads(
                require_ok(
                    ctx.mcp.call_tool(
                        "eval",
                        {
                            "tab": tab,
                            "expression": "JSON.stringify({ local: Boolean(window.__localAdLoaded), extLoaded: Boolean(window.__externalAdLoaded), extErr: Boolean(window.__externalAdError) })",
                        },
                    )[0],
                    "read adblock flags",
                )
            ),
            lambda d: d.get("local") is True and (d.get("extErr") is True or d.get("extLoaded") is True),
            timeout=5.0,
            label="adblock fixture script states",
        )
        if state.get("extLoaded"):
            raise CheckFailed(f"External ad script unexpectedly loaded: {state!r}")

        sp_txt = require_ok(ctx.mcp.call_tool("space", {"action": "info"})[0], "space info")
        m_ab = re.search(r"adblock=(true|false) \(blocked (\d+)\)", sp_txt)
        if not m_ab:
            raise CheckFailed(f"Expected adblock state in space info text: {sp_txt!r}")
        if m_ab.group(1) != "true":
            raise CheckFailed(f"Expected adblock=true on space info: {sp_txt!r}")
        if int(m_ab.group(2)) < 1:
            raise CheckFailed(f"Expected blocked >= 1 after blocking external ad script: {sp_txt!r}")

        off_txt = require_ok(
            ctx.mcp.call_tool("space", {"action": "set_adblock", "enabled": False})[0],
            "space set_adblock false",
        )
        if "to false" not in off_txt:
            raise CheckFailed(f"Expected adblock set to false: {off_txt!r}")
        on_txt = require_ok(
            ctx.mcp.call_tool("space", {"action": "set_adblock", "enabled": True})[0],
            "space set_adblock true",
        )
        if "to true" not in on_txt:
            raise CheckFailed(f"Expected adblock set to true: {on_txt!r}")
    finally:
        _close_tab_quietly(ctx.mcp, tab)


FULL_ONLY_CHECKS: frozenset[str] = frozenset(
    {
        "space-overview-and-preview",
        "defect-cycle-leak-probe",
        "agent-snapshot-scale-and-unicode",
    }
)


VERIFY_SUITES: dict[str, list[tuple[str, VerifyCheckFn]]] = {
    "agent": [
        ("agent-tools-list-parity", check_agent_tools_list_parity),
        ("agent-core-interaction", check_agent_core_interaction),
        ("agent-snapshot-refs-and-names", check_agent_snapshot_refs_and_names),
        ("agent-script-and-parallel", check_agent_script_and_parallel),
        ("agent-safety-and-edge-flows", check_agent_safety_and_edge_flows),
        ("agent-takeover-lifecycle", check_agent_takeover_lifecycle),
        ("agent-phase7a-primitives", check_agent_phase7a_primitives),
        ("agent-phase7b-reliability", check_agent_phase7b_reliability),
        ("agent-phase7c-capabilities", check_agent_phase7c_capabilities),
        ("agent-missing-tools-and-nav", check_agent_missing_tools_and_nav),
        ("agent-realworld-spa-and-occlusion", check_agent_realworld_spa_and_occlusion),
        ("agent-script-run-and-sessions", check_agent_script_run_and_sessions),
        ("agent-v021-qa-regressions", check_agent_v021_qa_regressions),
        ("agent-snapshot-compression", check_agent_snapshot_compression),
        ("agent-audit-log", check_agent_audit_log),
        ("agent-native-orbit-control", check_agent_native_orbit_control),
        ("agent-adblock", check_agent_adblock),
        ("agent-snapshot-scale-and-unicode", check_agent_snapshot_scale_and_unicode),
        ("agent-guardrails", check_agent_guardrails),
        ("agent-quiet-lifecycle-matrix", check_agent_quiet_lifecycle_matrix),
    ],
    "space": [
        ("space-profile-cookie-isolation", check_space_profile_cookie_isolation),
        ("space-overview-and-preview", check_space_overview_and_preview),
        ("space-switch-open-target", check_space_switch_open_preserves_target_space),
    ],
    "defect": [
        ("defect-agent-space-lifecycle", check_defect_agent_space_lifecycle),
        ("defect-quiet-background-handoff", check_defect_quiet_background_handoff),
        ("defect-osr-frame-integrity", check_defect_osr_frame_integrity),
        ("defect-cache-coherence", check_defect_cache_coherence),
        ("defect-stealth-and-tamper", check_defect_stealth_and_tamper),
        ("defect-cycle-leak-probe", check_defect_cycle_leak_probe),
    ],
}


def parse_suite_selection(suite_arg: str | None) -> list[str]:
    if not suite_arg:
        return list(ALL_SUITES)
    selected: list[str] = []
    for raw in suite_arg.split(","):
        name = raw.strip().lower()
        if not name:
            continue
        if name not in VERIFY_SUITES:
            raise HarnessError(f"Unknown verify suite {name!r}; expected subset of {list(ALL_SUITES)}")
        if name not in selected:
            selected.append(name)
    if not selected:
        raise HarnessError("No verify suites selected")
    return selected


def _format_perf_table(metrics: dict[str, Any], resources: dict[str, Any]) -> str:
    lines = [
        "",
        "Performance Summary:",
        f"{'Metric':<22} {'Runs':>5} {'P50':>10} {'P95':>10} {'Payload':>10}",
        "-" * 61,
    ]
    for key in PERF_METRIC_KEYS:
        if key not in metrics:
            continue
        m = metrics[key]
        payload = f"{m['payload_bytes_p50']}B" if "payload_bytes_p50" in m else "-"
        lines.append(
            f"{key:<22} {m['runs']:>5} {m['p50_ms']:>8.2f}ms {m['p95_ms']:>8.2f}ms {payload:>10}"
        )
    if resources:
        lines.append(
            f"Resources: RSS {resources.get('rss_start_mb', 0.0):.1f} MB -> "
            f"{resources.get('rss_end_mb', 0.0):.1f} MB "
            f"(delta {resources.get('rss_delta_mb', 0.0):+.1f} MB, "
            f"procs={resources.get('proc_count', 0)}, "
            f"orphan_session_hosts={resources.get('orphan_session_hosts', 0)})"
        )
    return "\n".join(lines)


def _run_selected_checks(
    ctx: VerifyContext,
    suites: list[str],
    only: set[str],
    skip: set[str],
    verbose: bool,
) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    for suite_name in suites:
        for name, fn in VERIFY_SUITES[suite_name]:
            if only and name not in only:
                continue
            if name in skip:
                results.append(
                    {"suite": suite_name, "name": name, "status": SKIPPED, "elapsed_ms": 0.0, "detail": "skipped by --skip"}
                )
                print(f"[{SKIPPED:<5}] {name:<32}     0.0ms  skipped by --skip")
                continue

            if ctx.profile == "quick" and name in FULL_ONLY_CHECKS:
                results.append(
                    {
                        "suite": suite_name,
                        "name": name,
                        "status": SKIPPED,
                        "elapsed_ms": 0.0,
                        "detail": "skipped in --profile quick (full only)",
                    }
                )
                print(f"[{SKIPPED:<5}] {name:<32}     0.0ms  skipped in --profile quick (full only)")
                continue

            t0 = time.perf_counter()
            detail = ""
            try:
                fn(ctx)
                elapsed = (time.perf_counter() - t0) * 1000.0
                status = OK
            except SkipCheck as exc:
                elapsed = (time.perf_counter() - t0) * 1000.0
                detail = str(exc)
                status = SKIPPED
            except Exception as exc:
                elapsed = (time.perf_counter() - t0) * 1000.0
                detail = str(exc).splitlines()[0] if str(exc) else exc.__class__.__name__
                status = FAILED
                if verbose:
                    traceback.print_exc()

            results.append(
                {
                    "suite": suite_name,
                    "name": name,
                    "status": status,
                    "elapsed_ms": round(elapsed, 2),
                    "detail": detail,
                }
            )
            print(f"[{status:<5}] {name:<32} {elapsed:7.1f}ms  {detail}")
    return results


def run_verify(args: argparse.Namespace) -> int:
    suites = parse_suite_selection(getattr(args, "suite", None))
    if getattr(args, "list", False):
        for suite_name in suites:
            for name, _ in VERIFY_SUITES[suite_name]:
                print(f"{suite_name}:{name}")
        return 0

    only = set(getattr(args, "only", None) or [])
    skip = set(getattr(args, "skip", None) or [])
    profile = getattr(args, "profile", "quick")
    live = bool(getattr(args, "live", False))
    if not live and screen_is_locked():
        print("Screen is locked; GPUI/CEF cannot draw frames. Unlock screen and retry.", file=sys.stderr)
        return 2
    max_rss_growth_mb = float(getattr(args, "max_rss_growth_mb", 150.0))
    verbose = bool(getattr(args, "verbose", False))

    results: list[dict[str, Any]] = []
    metrics_summary: dict[str, Any] = {}
    resources_summary: dict[str, Any] = {}
    out_dir: pathlib.Path | None = None
    had_failure = True
    cleaned_up = False

    try:
        try:
            with FixtureServer() as srv:
                if live:
                    cli_bin = _locate_cli(args.bundle)
                    live_cli: CliClient | None = None
                    root_pid: int | None = None
                    sock_candidate = _default_cli_socket_path()
                    if sock_candidate and sock_candidate.exists():
                        try:
                            c = CliClient(sock_candidate).connect()
                            c.hello()
                            if c.supports_dev_verify():
                                st = c.call("dev_verify_state", {})
                                root_pid = st.get("pid") if isinstance(st, dict) else None
                                live_cli = c
                            else:
                                c.close()
                        except Exception:
                            pass
                    try:
                        with McpClient([str(cli_bin), "mcp"], env=dict(os.environ)) as mcp:
                            mcp.initialize(client_name="orbit-verify-live")
                            ctx = VerifyContext(
                                mcp=mcp,
                                srv=srv,
                                cli=live_cli,
                                app=None,
                                cli_bin=cli_bin,
                                live=True,
                                profile=profile,
                                max_rss_growth_mb=max_rss_growth_mb,
                                root_pid=root_pid,
                            )
                            try:
                                results = _run_selected_checks(ctx, suites, only, skip, verbose)
                            finally:
                                try:
                                    mcp.call_tool("release", {"summary": "orbit verify", "close": True})
                                except Exception:
                                    pass
                            metrics_summary = {
                                k: summarize_samples(v, ctx.metric_bytes.get(k))
                                for k, v in ctx.metrics.items()
                            }
                            resources_summary = ctx.resources
                    finally:
                        if live_cli is not None:
                            live_cli.close()
                else:
                    out_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-verify-"))
                    with OrbitAppRunner(
                        args.bundle,
                        out_dir,
                        extra_env={"ORBIT_DEV_VERIFY": "1"},
                        keep_scratch=bool(getattr(args, "keep_scratch", False)),
                        seed_files=default_seed_files(),
                    ) as app:
                        with CliClient(app.cli_sock_path) as cli:
                            cli.hello()
                            if not cli.supports_dev_verify():
                                raise HarnessError(
                                    "Orbit did not enable dev_verify_* methods on cli.sock "
                                    "(ORBIT_DEV_VERIFY=1 required)"
                                )
                            state = cli.call("dev_verify_state", {})
                            root_pid = state.get("pid") if isinstance(state, dict) else (
                                app.proc.pid if app.proc else None
                            )
                            with app.mcp_client() as mcp:
                                mcp.initialize(client_name="orbit-verify")
                                ctx = VerifyContext(
                                    mcp=mcp,
                                    srv=srv,
                                    cli=cli,
                                    app=app,
                                    cli_bin=app.cli,
                                    live=False,
                                    profile=profile,
                                    max_rss_growth_mb=max_rss_growth_mb,
                                    root_pid=root_pid,
                                )
                                try:
                                    results = _run_selected_checks(ctx, suites, only, skip, verbose)
                                finally:
                                    try:
                                        mcp.call_tool("release", {"summary": "orbit verify", "close": True})
                                    except Exception:
                                        pass
                                metrics_summary = {
                                    k: summarize_samples(v, ctx.metric_bytes.get(k))
                                    for k, v in ctx.metrics.items()
                                }
                                resources_summary = ctx.resources
        except HarnessError as exc:
            print(f"HARNESS ERROR: {exc}", file=sys.stderr)
            return 2

        counts = {s: sum(1 for r in results if r["status"] == s) for s in (OK, FAILED, SKIPPED)}
        had_failure = counts[FAILED] > 0
    finally:
        if out_dir is not None and not bool(getattr(args, "keep_scratch", False)) and not had_failure:
            shutil.rmtree(out_dir, ignore_errors=True)
            cleaned_up = True

    print(_format_perf_table(metrics_summary, resources_summary))
    if live:
        log_note = " (live)"
    elif cleaned_up:
        log_note = " (logs cleaned up)"
    elif out_dir:
        log_note = f" (logs: {out_dir})"
    else:
        log_note = ""
    print(f"\nVerify summary: ok={counts[OK]} FAIL={counts[FAILED]} skip={counts[SKIPPED]}{log_note}")

    report = {
        "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "mode": "verify",
        "profile": profile,
        "live": live,
        "suites": suites,
        "summary": counts,
        "checks": results,
        "metrics": metrics_summary,
        "resources": resources_summary,
    }

    if getattr(args, "out", None):
        out_path = pathlib.Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Report written to {out_path}")

    compare_ok = True
    if getattr(args, "compare", None):
        base_path = pathlib.Path(args.compare)
        baseline = json.loads(base_path.read_text(encoding="utf-8"))
        reg_pct = float(getattr(args, "regression_pct", 20.0))
        compare_ok, rows = compare_benchmarks(baseline, report, regression_pct=reg_pct)
        print("\nComparison vs baseline:")
        print(format_compare_table(rows, reg_pct))

    if counts[FAILED] > 0 or not compare_ok:
        return 1
    return 0
