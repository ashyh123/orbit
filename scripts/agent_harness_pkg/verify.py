"""Consolidated Space-style E2E verification suite for Orbit.

Standard library only. Supports both isolated seeded-profile runs (default,
with `ORBIT_DEV_VERIFY=1` and 3 pre-seeded Spaces) and non-destructive `--live`
runs against an already-running Orbit instance.
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import ctypes
import datetime
import http.server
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
from typing import Any, Callable, Iterator

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from _harness_common import pipe_name_for_path, screen_is_locked  # noqa: E402
from agent_fixtures import FixtureServer  # noqa: E402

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
SUBMIT_FORM_LABEL = "Submit Form"
# Budget for an already-satisfied `wait(for="text")` call: well below the 3000ms
# wait timeout so stalled waits fail, while absorbing macOS 60Hz pump / scheduler
# jitter that previously caused false flakes under a hard 20ms cutoff.
IMMEDIATE_WAIT_BUDGET_MS = 500.0

_RUST_TOOL_NAME_RE = re.compile(r'Tool\s*\{\s*name:\s*"([^"]+)"')

PERF_METRIC_KEYS = (
    "snapshot_cached",
    "snapshot_uncached",
    "fast_snapshot_15",
    "fast_snapshot_diff_15",
    "click",
    "click_pipeline_10",
    "screenshot_png",
    "screenshot_cached_5",
    "screenshot_fresh",
    "wait_push_selector",
    "wait_push_text",
    "wait_push_url",
    "script_parallel_4",
    "space_switch",
    "fetch_all_10_pages",
    "watch_network_race",
    "skill_in_process",
)


def _parse_rust_tool_names() -> set[str]:
    tools_rs = ROOT / "crates" / "orbit-agent" / "src" / "tools.rs"
    return set(_RUST_TOOL_NAME_RE.findall(tools_rs.read_text(encoding="utf-8")))


class SkipCheck(Exception):
    """Raised when a verify check is intentionally skipped (e.g. in --live mode)."""


class CliError(Exception):
    """Error returned by Orbit's `cli.sock` control protocol."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class CliClient:
    """Newline-delimited JSON client for Orbit's `cli.sock` (`AF_UNIX` or Windows Named Pipe)."""

    def __init__(self, sock_path: pathlib.Path | str, timeout: float = 10.0) -> None:
        self._sock_path = str(sock_path)
        self._timeout = timeout
        self._sock: socket.socket | None = None
        self._rfile: Any = None
        self._pipe: Any = None
        self._next_id = 1
        self._lock = threading.Lock()

    def connect(self) -> "CliClient":
        if sys.platform == "win32":
            pipe_name = pipe_name_for_path(self._sock_path)
            deadline = time.monotonic() + self._timeout
            error_file_not_found = 2
            error_pipe_busy = 231
            kernel32 = ctypes.windll.kernel32
            while True:
                remaining_ms = max(1, int((deadline - time.monotonic()) * 1000))
                if kernel32.WaitNamedPipeW(pipe_name, remaining_ms):
                    try:
                        self._pipe = open(pipe_name, "r+b", buffering=0)
                        return self
                    except OSError as exc:
                        winerr = getattr(exc, "winerror", None)
                        if winerr in (error_file_not_found, error_pipe_busy) and time.monotonic() < deadline:
                            time.sleep(0.05)
                            continue
                        raise
                err = kernel32.GetLastError()
                if err in (error_file_not_found, error_pipe_busy) and time.monotonic() < deadline:
                    time.sleep(0.05)
                    continue
                raise ctypes.WinError(err)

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
        for attr in ("_pipe", "_rfile", "_sock"):
            handle = getattr(self, attr)
            if handle is not None:
                try:
                    handle.close()
                except OSError:
                    pass
                setattr(self, attr, None)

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
            if self._pipe is None and (self._sock is None or self._rfile is None):
                raise HarnessError("CliClient not connected")
            req_id = self._next_id
            self._next_id += 1
            payload = {"id": req_id, "method": method, "params": params if params is not None else {}}
            wire = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
            if self._pipe is not None:
                view = memoryview(wire)
                written = 0
                while written < len(wire):
                    written += self._pipe.write(view[written:])
                self._pipe.flush()
                raw = self._pipe.readline()
            else:
                assert self._sock is not None and self._rfile is not None
                prev_timeout = self._sock.gettimeout()
                if timeout is not None:
                    self._sock.settimeout(timeout)
                try:
                    self._sock.sendall(wire)
                    raw = self._rfile.readline()
                finally:
                    if timeout is not None:
                        try:
                            self._sock.settimeout(prev_timeout)
                        except OSError:
                            pass

        if not raw:
            raise HarnessError(f"cli.sock closed before answering {method}")
        reply = json.loads(raw.decode("utf-8"))
        if reply.get("error") is not None:
            err = reply["error"]
            raise CliError(str(err.get("code", "failed")), str(err.get("message", "unknown error")))
        return reply.get("result")

    def hello(self, client_name: str = "orbit-verify", client_version: str = "0.1.0") -> Any:
        return self.call(
            "hello",
            {"protocol": PROTOCOL, "client": {"name": client_name, "version": client_version}},
        )

    def supports_dev_verify(self) -> bool:
        try:
            res = self.call("dev_verify_state", {})
            return isinstance(res, dict) and "pid" in res
        except (CliError, OSError):
            return False


def _paeth_predictor(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def analyze_png_rgb(raw: bytes) -> dict[str, Any]:
    """Pure-stdlib PNG decoder & RGB stats analyzer (8-bit RGB/RGBA, filters 0-4)."""
    if len(raw) < 8 or raw[:8] != PNG_MAGIC:
        raise ValueError("Invalid PNG signature")

    pos = 8
    width = height = bit_depth = interlace = 0
    color_type = -1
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
            width, height, bit_depth, color_type, _c, _f, interlace = struct.unpack(">IIBBBBB", chunk_data)
        elif chunk_type == b"IDAT":
            idat_chunks.append(chunk_data)
        elif chunk_type == b"IEND":
            break

    if width <= 0 or height <= 0:
        raise ValueError("Missing or empty IHDR")
    if bit_depth != 8:
        raise ValueError(f"Unsupported PNG bit depth: {bit_depth}")
    if color_type not in (2, 6):
        raise ValueError(f"Unsupported PNG color type: {color_type}")
    if interlace != 0:
        raise ValueError(f"Unsupported interlaced PNG: {interlace}")

    bpp = 3 if color_type == 2 else 4
    inflated = zlib.decompress(b"".join(idat_chunks))
    stride = width * bpp
    expected_len = height * (1 + stride)
    if len(inflated) < expected_len:
        raise ValueError(f"Decompressed PNG too short: {len(inflated)} < {expected_len}")

    step = 1 if width * height <= 250_000 else 2
    sum_r = sum_g = sum_b = sum_r2 = sum_g2 = sum_b2 = 0.0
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
        elif filt in (1, 2, 3, 4):
            cur_row = bytearray(stride)
            for i in range(stride):
                a = cur_row[i - bpp] if i >= bpp else 0
                b = prev_row[i]
                if filt == 1:
                    pred = a
                elif filt == 2:
                    pred = b
                elif filt == 3:
                    pred = (a + b) >> 1
                else:
                    pred = _paeth_predictor(a, b, prev_row[i - bpp] if i >= bpp else 0)
                cur_row[i] = (scan[i] + pred) & 0xFF
        else:
            raise ValueError(f"Unknown PNG filter type: {filt}")

        if y % step == 0:
            for x in range(0, width, step):
                idx = x * bpp
                r, g, b = cur_row[idx], cur_row[idx + 1], cur_row[idx + 2]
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

    mean_r, mean_g, mean_b = sum_r / count, sum_g / count, sum_b / count
    var_r = max(0.0, (sum_r2 / count) - mean_r * mean_r)
    var_g = max(0.0, (sum_g2 / count) - mean_g * mean_g)
    var_b = max(0.0, (sum_b2 / count) - mean_b * mean_b)
    variance = (var_r + var_g + var_b) / 3.0
    return {
        "width": width,
        "height": height,
        "mean_r": round(mean_r, 2),
        "mean_g": round(mean_g, 2),
        "mean_b": round(mean_b, 2),
        "variance": round(variance, 2),
        "is_blank": variance < 1.0,
    }


def analyze_jpeg_header(raw: bytes) -> dict[str, Any]:
    """Pure-stdlib JPEG header validator and SOF0/SOF2 dimension parser."""
    if len(raw) < 4 or raw[:2] != JPEG_SOI:
        raise ValueError("Invalid JPEG SOI marker")
    pos, n = 2, len(raw)
    while pos < n:
        if raw[pos] != 0xFF:
            raise ValueError(f"Expected JPEG marker prefix 0xFF at offset {pos}")
        while pos < n and raw[pos] == 0xFF:
            pos += 1
        if pos >= n:
            break
        marker = raw[pos]
        pos += 1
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
            return {"width": width, "height": height, "aspect": round(width / height, 4), "bytes": len(raw)}
        if marker == 0xDA:
            break
        pos += seg_len
    raise ValueError("No SOF0/SOF2 frame header found in JPEG")


_SESSION_HOST_TOKEN_RE = re.compile(r"(?:^|\s)__session-host(?:\s+(\S+))?(?=\s|$)")


def _is_session_host_cmd(cmd: str) -> bool:
    low = cmd.lower()
    return ("sedna" in low or "orbit" in low) and _SESSION_HOST_TOKEN_RE.search(cmd) is not None


def _extract_session_host_id(cmd: str) -> str | None:
    if not _is_session_host_cmd(cmd):
        return None
    match = _SESSION_HOST_TOKEN_RE.search(cmd)
    return match.group(1) if match else None


def _collect_session_meta_pids(
    session_dirs: tuple[pathlib.Path, ...] | list[pathlib.Path],
    *,
    session_id: str | None = None,
) -> set[int]:
    """Read live-candidate PIDs from `orbit-js-*.meta` files inside `session_dirs`."""
    pids: set[int] = set()
    for folder in session_dirs:
        if not folder.is_dir():
            continue
        for meta_file in folder.glob("orbit-js-*.meta"):
            try:
                data = json.loads(meta_file.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                continue
            if not isinstance(data, dict):
                continue
            if session_id is not None and data.get("id") != session_id:
                continue
            pid = data.get("pid")
            if isinstance(pid, int) and pid > 0:
                pids.add(pid)
    return pids


def _analyze_ps_output(
    ps_text: str,
    root_pid: int | None,
    *,
    scoped_meta_pids: set[int] | None = None,
    scoped_dir_strs: tuple[str, ...] = (),
    session_prefix: str | None = None,
) -> dict[str, Any]:
    """Parse `ps -axo pid=,ppid=,rss=,command=` output with harness-scoped orphan detection."""
    procs: dict[int, tuple[int, int, str]] = {}
    children: dict[int, list[int]] = {}

    for line in ps_text.splitlines():
        parts = line.strip().split(None, 3)
        if len(parts) < 4:
            continue
        try:
            pid, ppid, rss_kb = int(parts[0]), int(parts[1]), int(parts[2])
        except ValueError:
            continue
        cmd = parts[3]
        procs[pid] = (ppid, rss_kb, cmd)
        children.setdefault(ppid, []).append(pid)

    visited: set[int] = set()
    total_rss_kb = 0
    if root_pid is not None:
        stack = [root_pid]
        while stack:
            cur = stack.pop()
            if cur in visited or cur not in procs:
                continue
            visited.add(cur)
            total_rss_kb += procs[cur][1]
            stack.extend(c for c in children.get(cur, ()) if c not in visited)

    orphan_session_hosts = 0
    for pid, (_ppid, _rss_kb, cmd) in procs.items():
        if not _is_session_host_cmd(cmd):
            continue
        in_tree = root_pid is not None and pid in visited
        in_meta = bool(scoped_meta_pids and pid in scoped_meta_pids)
        host_id = _extract_session_host_id(cmd) or ""
        matches_prefix = bool(session_prefix and host_id.startswith(session_prefix))
        matches_dir = bool(scoped_dir_strs and any(d in cmd for d in scoped_dir_strs))
        if in_tree or in_meta or matches_prefix or matches_dir:
            orphan_session_hosts += 1

    return {
        "root_pid": root_pid,
        "total_rss_mb": round(total_rss_kb / 1024.0, 2) if root_pid is not None else 0.0,
        "proc_count": len(visited) if root_pid is not None else 0,
        "orphan_session_hosts": orphan_session_hosts,
    }


def sample_orbit_resources(
    root_pid: int | None,
    *,
    session_dirs: tuple[pathlib.Path, ...] | list[pathlib.Path] | None = None,
    session_prefix: str | None = None,
) -> dict[str, Any]:
    """Sample process-tree RSS and harness-scoped orphan `__session-host` count via `ps`."""
    try:
        out = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss=,command="], text=True, timeout=5)
    except Exception:
        return {"root_pid": root_pid, "total_rss_mb": 0.0, "proc_count": 0, "orphan_session_hosts": 0}

    dirs = list(session_dirs or ())
    scoped_meta_pids = _collect_session_meta_pids(dirs) if dirs else set()
    scoped_dir_strs = tuple(str(pathlib.Path(os.path.realpath(d))) for d in dirs if str(d))
    return _analyze_ps_output(
        out,
        root_pid,
        scoped_meta_pids=scoped_meta_pids,
        scoped_dir_strs=scoped_dir_strs,
        session_prefix=session_prefix,
    )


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
    return {"ui-preferences.json": json.dumps(ui_prefs, indent=2)}


def _locate_cli(bundle: pathlib.Path) -> pathlib.Path:
    resolved = bundle.resolve()
    cli_name = "sedna.exe" if sys.platform == "win32" else "sedna"
    candidates = (
        resolved.parent / cli_name if resolved.is_file() else resolved / cli_name,
        resolved / "Contents/MacOS" / cli_name,
        ROOT / "target/debug" / cli_name,
    )
    for path in candidates:
        if path.exists():
            return path
    which = shutil.which(cli_name)
    if which:
        return pathlib.Path(which)
    raise HarnessError(
        f"Sedna CLI not found in {candidates[0]} or {ROOT / 'target/debug' / cli_name}. Run `just bundle` first."
    )


def _default_cli_socket_path() -> pathlib.Path | None:
    override = os.environ.get("ORBIT_DEV_CLI_SOCKET")
    if override:
        return pathlib.Path(override)
    home = os.environ.get("HOME") or os.environ.get("USERPROFILE")
    if home:
        return pathlib.Path(home) / SUPPORT_DIR / "cli.sock"
    try:
        return pathlib.Path.home() / SUPPORT_DIR / "cli.sock"
    except RuntimeError:
        return None


@dataclass
class VerifyContext:
    mcp: McpClient
    srv: FixtureServer
    cli: CliClient | None
    app: OrbitAppRunner | None
    cli_bin: pathlib.Path
    live: bool
    max_rss_growth_mb: float
    root_pid: int | None = None
    metrics: dict[str, list[float]] = field(default_factory=dict)
    metric_bytes: dict[str, list[int]] = field(default_factory=dict)
    resources: dict[str, Any] = field(default_factory=dict)

    @property
    def cli_env(self) -> dict[str, str]:
        return self.app.cli_env() if self.app is not None else dict(os.environ)

    def record_metric(self, name: str, elapsed_ms: float, raw_bytes: int | None = None) -> None:
        self.metrics.setdefault(name, []).append(elapsed_ms)
        if raw_bytes is not None:
            self.metric_bytes.setdefault(name, []).append(raw_bytes)

    def ok(
        self,
        tool: str,
        args: dict[str, Any] | None = None,
        label: str | None = None,
        metric: str | None = None,
        timeout: float | None = None,
    ) -> str:
        res, elapsed_ms, raw_bytes = (
            self.mcp.call_tool(tool, args, timeout=timeout)
            if timeout is not None
            else self.mcp.call_tool(tool, args)
        )
        txt = require_ok(res, label or tool)
        if metric is not None:
            self.record_metric(metric, elapsed_ms, raw_bytes)
        return txt

    def eval(self, tab: str | None, expr: str, label: str | None = None) -> str:
        args: dict[str, Any] = {"expression": expr}
        if tab is not None:
            args["tab"] = tab
        return self.ok("eval", args, label=label or "eval")

    @contextlib.contextmanager
    def open_mcp(
        self, extra_args: tuple[str, ...] = (), client_name: str = "orbit-verify-sub"
    ) -> Iterator[McpClient]:
        with McpClient([str(self.cli_bin), "mcp", *extra_args], env=self.cli_env) as sub:
            sub.initialize(client_name=client_name)
            yield sub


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


def _log_cleanup_error(label: str, exc: BaseException) -> None:
    print(f"[verify cleanup] {label} failed: {exc}", file=sys.stderr)


def _close_tab_quietly(mcp: McpClient, tab_id: str) -> None:
    try:
        mcp.call_tool("close_tab", {"tab": tab_id})
    except Exception as exc:
        _log_cleanup_error(f"close_tab({tab_id})", exc)


def _release_quietly(mcp: McpClient, summary: str) -> None:
    try:
        mcp.call_tool("release", {"summary": summary})
    except Exception as exc:
        _log_cleanup_error(f"release({summary!r})", exc)


def _try_parse_json(text: str) -> Any | None:
    try:
        return json.loads(text)
    except Exception:
        return None


def _require_refused(res: dict[str, Any], label: str, *needles: str) -> str:
    text = result_text(res) or str(res.get("rpcError", ""))
    if not res.get("isError") or not text.startswith("refused"):
        raise CheckFailed(f"{label}: expected a `refused` error, got isError={res.get('isError')!r} {text!r}")
    for needle in needles:
        if needle not in text:
            raise CheckFailed(f"{label}: expected {needle!r} in refusal: {text!r}")
    return text


def _wait_for_paint(mcp: McpClient) -> None:
    require_ok(
        mcp.call_tool(
            "eval",
            {"expression": "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))"},
        )[0],
        "wait for 2 animation frames",
    )
    # Legitimate compositor settle window: let OSR IOSurface commit after 2 rAFs.
    time.sleep(0.08)


# ---------------------------------------------------------------------------
# 1. tools-and-core
# ---------------------------------------------------------------------------


def check_tools_and_core(ctx: VerifyContext) -> None:
    # Tool parity (--full, and the default Slim surface with and without --slim)
    expected = _parse_rust_tool_names()
    with ctx.open_mcp(("--full",), client_name="orbit-verify-full") as full_mcp:
        actual = {t["name"] for t in full_mcp.list_tools() if isinstance(t, dict) and "name" in t}
    if actual != expected:
        raise CheckFailed(f"MCP tools/list mismatch: missing={sorted(expected - actual)} extra={sorted(actual - expected)}")
    default_names = {t["name"] for t in ctx.mcp.list_tools() if isinstance(t, dict) and "name" in t}

    with ctx.open_mcp(("--slim",), client_name="orbit-verify-slim") as slim_mcp:
        slim_tools = slim_mcp.list_tools()
        slim_names = {t["name"] for t in slim_tools if isinstance(t, dict) and "name" in t}
        expected_slim = {"script", "hand_off", "wait_for_control"}
        if slim_names != expected_slim or default_names != expected_slim:
            raise CheckFailed(
                f"MCP Slim tools/list mismatch: --slim {sorted(slim_names)}, default {sorted(default_names)}"
            )
        slim_bytes = len(json.dumps({"tools": slim_tools}).encode("utf-8"))
        if slim_bytes >= 15000:
            raise CheckFailed(f"MCP --slim tools/list payload too large: {slim_bytes}B")
        if "3" not in require_ok(slim_mcp.call_tool("script", {"code": "1 + 2"})[0], "slim script"):
            raise CheckFailed("Unexpected slim script output")
        guide = require_ok(slim_mcp.call_tool("script", {"code": "return orbit.help('guide')"})[0], "embedded guide")
        if "prompt_revision" not in guide or "[sedna-browser:skill] end of guide" not in guide:
            raise CheckFailed("The MCP script runtime did not provide the complete versioned Sedna guide")

    # Core browser interaction on /basic
    tab = ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    try:
        snap = ctx.ok("snapshot", {"tab": tab}, "snapshot /basic", metric="snapshot_uncached")
        for _ in range(2):
            ctx.ok("snapshot", {"tab": tab}, "cached snapshot /basic", metric="snapshot_cached")

        ref_name = find_ref(snap, "Name")
        ref_email = find_ref(snap, "Email")
        ref_role = find_ref(snap, "Role")
        ref_hover = find_ref(snap, "Hover Target")
        ref_submit = find_ref(snap, SUBMIT_FORM_LABEL)

        # press: Meta+a + Backspace clears input
        ctx.ok("type", {"tab": tab, "ref": ref_name, "text": "OrbitQA"}, "type OrbitQA")
        ctx.ok("press", {"tab": tab, "key": "Meta+a"}, "press Meta+a")
        ctx.ok("press", {"tab": tab, "key": "Backspace"}, "press Backspace")
        if "OrbitQA" in ctx.eval(tab, "document.querySelector('input[name=name]')?.value ?? ''", "check cleared"):
            raise CheckFailed("Meta+a + Backspace did not clear input")

        ctx.ok("type", {"tab": tab, "ref": ref_name, "text": "Ada", "clear": True}, "type name")
        ctx.ok("type", {"tab": tab, "ref": ref_email, "text": "ada@orbit.dev", "clear": True}, "type email")
        ctx.ok("select", {"tab": tab, "ref": ref_role, "values": ["admin"]}, "select role")
        ctx.ok("hover", {"tab": tab, "ref": ref_hover}, "hover target")
        if "Hovered OK" not in ctx.eval(tab, "document.getElementById('hover-status').textContent", "hover status"):
            raise CheckFailed("hover did not trigger mouseenter")
        ctx.ok("click", {"tab": tab, "ref": ref_submit}, "click submit", metric="click")

        read_txt = ctx.ok("read", {"tab": tab}, "read /basic")
        if "Submitted: Ada | ada@orbit.dev | admin" not in read_txt:
            raise CheckFailed(f"Expected form submission text in read output:\n{read_txt}")
        if "2" not in ctx.eval(tab, "1 + 1", "eval 1+1"):
            raise CheckFailed("eval(1+1) failed")

        # Locators (text, strict ambiguity, nth, role, css, href) + navigate/back/forward/reload
        ctx.ok("navigate", {"tab": tab, "url": ctx.srv.url("/locators")}, "navigate /locators")
        ctx.ok("click", {"tab": tab, "locator": "text=Shadow Action"}, "locator text=Shadow Action")
        if "SHADOW_CLICKED" not in ctx.eval(tab, LOCATOR_OUT_EXPR):
            raise CheckFailed("Expected SHADOW_CLICKED after shadow locator click")

        ambig_res, _, _ = ctx.mcp.call_tool("click", {"tab": tab, "locator": "text=Duplicate"})
        ambig_txt = result_text(ambig_res)
        if not ambig_res.get("isError") or ("ambiguous" not in ambig_txt.lower() and "multiple" not in ambig_txt.lower()):
            raise CheckFailed(f"Expected ambiguity error for text=Duplicate, got: {ambig_txt!r}")

        ctx.ok("click", {"tab": tab, "locator": "text=Duplicate", "nth": 1}, "locator nth=1")
        if "DUP_1" not in ctx.eval(tab, LOCATOR_OUT_EXPR):
            raise CheckFailed("Expected DUP_1 after nth=1 click")

        ctx.ok("click", {"tab": tab, "locator": "role:button[name='Save Draft']"}, "locator role:button")
        if "SAVE_DRAFT" not in ctx.eval(tab, LOCATOR_OUT_EXPR):
            raise CheckFailed("Expected SAVE_DRAFT after role locator click")

        ctx.ok("click", {"tab": tab, "locator": "css:#dup-0"}, "locator css:#dup-0")
        if "DUP_0" not in ctx.eval(tab, LOCATOR_OUT_EXPR):
            raise CheckFailed("Expected DUP_0 after css locator click")

        ctx.ok("click", {"tab": tab, "locator": "href:/target-link"}, "locator href:/target-link")
        ctx.ok("wait", {"tab": tab, "for": "url", "value": "/target-link", "timeout_ms": 5000}, "wait /target-link")

        ctx.ok("navigate", {"tab": tab, "action": "back"}, "navigate back")
        if "Semantic Locators Fixture" not in ctx.ok("read", {"tab": tab}, "read after back"):
            raise CheckFailed("navigate(back) did not return to /locators")
        ctx.ok("navigate", {"tab": tab, "action": "forward"}, "navigate forward")
        if "Target Link Destination" not in ctx.ok("read", {"tab": tab}, "read after forward"):
            raise CheckFailed("navigate(forward) did not reach /target-link")
        ctx.ok("navigate", {"tab": tab, "action": "reload"}, "navigate reload")
        if "Target Link Destination" not in ctx.ok("read", {"tab": tab}, "read after reload"):
            raise CheckFailed("navigate(reload) lost /target-link content")

        tabs_txt = ctx.ok("tabs", label="tabs list")
        if tab not in tabs_txt:
            raise CheckFailed(f"Expected {tab!r} in tabs output:\n{tabs_txt}")
    finally:
        _close_tab_quietly(ctx.mcp, tab)


# ---------------------------------------------------------------------------
# 2. osr-screenshot
# ---------------------------------------------------------------------------


def check_osr_screenshot(ctx: VerifyContext) -> None:
    # 1. Red page (PNG + JPEG)
    ensure_tab(ctx.mcp, ctx.srv.url("/visual-red"))
    ctx.ok("wait", {"for": "text", "value": "VISUAL_RED", "timeout_ms": 5000}, "wait VISUAL_RED")
    _wait_for_paint(ctx.mcp)
    res_red, ms_red, raw_red_bytes = ctx.mcp.call_tool("screenshot", {"format": "png"})
    require_ok(res_red, "screenshot /visual-red png")
    ctx.record_metric("screenshot_png", ms_red, raw_red_bytes)
    b64_red, _ = result_image_b64(res_red)
    if not b64_red:
        raise CheckFailed("screenshot /visual-red returned no image")
    red_stats = analyze_png_rgb(base64.b64decode(b64_red))
    if red_stats["is_blank"] or red_stats["mean_r"] <= red_stats["mean_b"] + 40.0:
        raise CheckFailed(f"/visual-red frame invalid: {red_stats!r}")

    res_jpg, _, _ = ctx.mcp.call_tool("screenshot", {"format": "jpeg", "quality": 80})
    require_ok(res_jpg, "screenshot /visual-red jpeg")
    b64_jpg, _ = result_image_b64(res_jpg)
    if not b64_jpg:
        raise CheckFailed("JPEG screenshot returned no image")
    jpg_info = analyze_jpeg_header(base64.b64decode(b64_jpg))
    if jpg_info["width"] <= 0 or jpg_info["height"] <= 0:
        raise CheckFailed(f"Invalid JPEG dimensions: {jpg_info!r}")

    # 2. Blue page (PNG)
    ensure_tab(ctx.mcp, ctx.srv.url("/visual-blue"))
    ctx.ok("wait", {"for": "text", "value": "VISUAL_BLUE", "timeout_ms": 5000}, "wait VISUAL_BLUE")
    _wait_for_paint(ctx.mcp)
    res_blue, ms_blue, raw_blue_bytes = ctx.mcp.call_tool("screenshot", {"format": "png"})
    require_ok(res_blue, "screenshot /visual-blue png")
    ctx.record_metric("screenshot_png", ms_blue, raw_blue_bytes)
    b64_blue, _ = result_image_b64(res_blue)
    if not b64_blue:
        raise CheckFailed("screenshot /visual-blue returned no image")
    blue_stats = analyze_png_rgb(base64.b64decode(b64_blue))
    if blue_stats["is_blank"] or blue_stats["mean_b"] <= blue_stats["mean_r"] + 40.0:
        raise CheckFailed(f"/visual-blue frame invalid: {blue_stats!r}")

    # 2b. A screenshot taken right after a change shows it: no waiting for paint,
    # the way an agent takes one after it acts.
    for i, (color, channel, other) in enumerate((("rgb(255,0,0)", "mean_r", "mean_b"), ("rgb(0,0,255)", "mean_b", "mean_r")) * 2):
        ctx.ok("eval", {"expression": f"document.documentElement.style.background = document.body.style.background = '{color}'; 0"}, f"paint {color}")
        res_now, _, _ = ctx.mcp.call_tool("screenshot", {"format": "png"})
        require_ok(res_now, f"screenshot right after painting {color}")
        b64_now, _ = result_image_b64(res_now)
        now_stats = analyze_png_rgb(base64.b64decode(b64_now or ""))
        if now_stats[channel] <= now_stats[other] + 40.0:
            raise CheckFailed(f"Screenshot #{i + 1} right after painting {color} shows the page before it: {now_stats!r}")

    # 3. Element-cropped screenshot + /cache-mutate snapshot cache coherence
    ensure_tab(ctx.mcp, ctx.srv.url("/cache-mutate"))
    snap0 = ctx.ok("snapshot", label="initial snapshot /cache-mutate")
    mutate_ref = find_ref(snap0, "Mutate DOM")

    crop_res, _, _ = ctx.mcp.call_tool("screenshot", {"format": "png", "ref": mutate_ref})
    require_ok(crop_res, "element-cropped screenshot")
    b64_crop, _ = result_image_b64(crop_res)
    if not b64_crop:
        raise CheckFailed("Element-cropped screenshot returned no image")
    crop_stats = analyze_png_rgb(base64.b64decode(b64_crop))
    if crop_stats["width"] <= 0 or crop_stats["height"] <= 0 or crop_stats["width"] >= red_stats["width"]:
        raise CheckFailed(f"Element-cropped screenshot unexpected size: {crop_stats!r} vs viewport {red_stats['width']}")

    for _ in range(3):
        ctx.ok("snapshot", label="cached snapshot /cache-mutate", metric="snapshot_cached")

    ctx.ok("click", {"ref": mutate_ref}, "click Mutate DOM #1")
    snap1 = ctx.ok("snapshot", label="uncached snapshot after mutate #1", metric="snapshot_uncached")
    if "Mutated Action 1" not in snap1:
        raise CheckFailed(f"Stale snapshot cache: 'Mutated Action 1' missing:\n{snap1[:400]}")

    mutate_ref2 = find_ref(snap1, "Mutate DOM")
    ctx.ok("click", {"ref": mutate_ref2}, "click Mutate DOM #2")
    snap2 = ctx.ok("snapshot", label="uncached snapshot after mutate #2", metric="snapshot_uncached")
    if "Mutated Action 2" not in snap2:
        raise CheckFailed(f"Stale snapshot cache: 'Mutated Action 2' missing:\n{snap2[:400]}")


# ---------------------------------------------------------------------------
# 3. dom-edge-safety
# ---------------------------------------------------------------------------


def check_dom_edge_safety(ctx: VerifyContext) -> None:
    # 1. Shadow DOM, same-origin iframe, and cross-origin OOPIF interaction
    ensure_tab(ctx.mcp, ctx.srv.url("/iframe-shadow"))
    frame_snap = ctx.ok("snapshot", {"interactive": False}, "snapshot /iframe-shadow")
    for label in ("Shadow Action", "Same Origin Iframe", "Cross Origin OOPIF"):
        if label not in frame_snap:
            raise CheckFailed(f"Missing {label!r} in /iframe-shadow snapshot")
    ctx.ok("click", {"ref": find_ref(frame_snap, "Same Origin Iframe")}, "click Same Origin Iframe")
    ctx.ok("click", {"ref": find_ref(frame_snap, "Cross Origin OOPIF")}, "click Cross Origin OOPIF")
    after_frame_snap = ctx.ok("snapshot", {"interactive": False}, "snapshot /iframe-shadow after clicks")
    for clicked in ("Same Iframe Clicked", "OOPIF Clicked"):
        if clicked not in after_frame_snap:
            raise CheckFailed(f"Missing {clicked!r} after iframe/OOPIF click")
    # A locator resolves inside the frame. Its point must be counted once,
    # or the click lands below the button (BUG: frame offset added twice).
    ctx.ok("click", {"locator": "text=Frame Text Target"}, "locator click inside same-origin iframe")
    if "Frame Text Clicked" not in ctx.ok("snapshot", {"interactive": False}, "snapshot after locator click"):
        raise CheckFailed("A locator click inside a same-origin iframe missed its button")

    # 2. Secret fields must never leak into snapshots
    ensure_tab(ctx.mcp, ctx.srv.url("/secrets"))
    secret_snap = ctx.ok("snapshot", label="snapshot /secrets")
    for secret in ("s3cr3t-pass", "987654", "4111222233334444"):
        if secret in secret_snap:
            raise CheckFailed(f"Secret value {secret!r} leaked into snapshot")

    # 3. Runaway eval timeout recovery + JS dialog refusal/accept/dismiss + confirm/prompt
    uni_tab = ensure_tab(ctx.mcp, ctx.srv.url("/unicode"))
    try:
        runaway_res, _, _ = ctx.mcp.call_tool(
            "eval", {"tab": uni_tab, "expression": "while (true) {}", "timeout_ms": 400}, timeout=8.0
        )
        if not runaway_res.get("isError"):
            raise CheckFailed(f"Expected runaway eval to fail, got: {result_text(runaway_res)!r}")
        if "2" not in ctx.eval(uni_tab, "1 + 1", "eval after runaway"):
            raise CheckFailed("Tab unusable after runaway eval")

        uni_snap = ctx.ok("snapshot", {"tab": uni_tab, "interactive": False}, "snapshot /unicode")
        uni_read = ctx.ok("read", {"tab": uni_tab}, "read /unicode")
        for token in ("你好世界", "🚀", "ブラウザ", "确认提交 🎉"):
            if token not in uni_snap or token not in uni_read:
                raise CheckFailed(f"Unicode/emoji token {token!r} corrupted")

        # A card's words appear once each: containers do not repeat their children's
        # text, and a paragraph that only wraps a link does not repeat the link.
        ctx.eval(
            uni_tab,
            "document.body.insertAdjacentHTML('beforeend', '<main><article><header><span>CardTitle</span></header>"
            "<p>CardBody</p><p><a href=\"#c\">CardLink</a></p><footer>CardFoot</footer></article></main>"
            "<p>Read the <a href=\"#d\">ProseLink</a> here</p>'); true",
            "add card",
        )
        card_snap = ctx.ok("snapshot", {"tab": uni_tab, "interactive": False}, "snapshot card")
        repeated = {w: card_snap.count(w) for w in ("CardTitle", "CardBody", "CardLink", "CardFoot") if card_snap.count(w) != 1}
        if repeated or "Read the ProseLink here" not in card_snap:
            raise CheckFailed(f"Snapshot repeats or loses card text {repeated}:\n{card_snap[-600:]}")

        # Open JS alert -> page-hitting calls refuse fast (<3s) and recover after dialog accept
        ctx.eval(uni_tab, "setTimeout(() => alert('QA_BLOCK'), 10); true", "schedule alert")
        _poll_until(
            lambda: ctx.mcp.call_tool("snapshot", {"tab": uni_tab})[0],
            lambda res: bool(res.get("isError")),
            timeout=3.0,
            label="snapshot fast refusal while dialog open",
        )
        t0 = time.perf_counter()
        eval_blocked, _, _ = ctx.mcp.call_tool("eval", {"tab": uni_tab, "expression": "1 + 1"}, timeout=5.0)
        if not eval_blocked.get("isError") or (time.perf_counter() - t0) > 3.0:
            raise CheckFailed("Expected fast dialog refusal for eval")
        ctx.ok("dialog", {"tab": uni_tab, "accept": True}, "accept QA_BLOCK")

        # confirm(false)
        ctx.eval(
            uni_tab,
            "setTimeout(() => { document.getElementById('dlg-confirm-out').textContent = 'CONFIRM:' + window.confirm('Q'); }, 20); true",
            "schedule confirm",
        )
        _poll_until(
            lambda: ctx.mcp.call_tool("dialog", {"tab": uni_tab, "accept": False})[0],
            lambda res: not res.get("isError"),
            timeout=3.0,
            label="dismiss confirm",
        )
        ctx.ok("wait", {"tab": uni_tab, "for": "text", "value": "CONFIRM:false", "timeout_ms": 5000}, "wait CONFIRM:false")

        # prompt(accept=true)
        ctx.eval(
            uni_tab,
            "setTimeout(() => { document.getElementById('dlg-prompt-out').textContent = 'PROMPT:' + window.prompt('P', 'd'); }, 20); true",
            "schedule prompt",
        )
        _poll_until(
            lambda: ctx.mcp.call_tool("dialog", {"tab": uni_tab, "accept": True, "prompt_text": "ORBIT_PROMPT_42"})[0],
            lambda res: not res.get("isError"),
            timeout=3.0,
            label="accept prompt",
        )
        ctx.ok("wait", {"tab": uni_tab, "for": "text", "value": "PROMPT:ORBIT_PROMPT_42", "timeout_ms": 5000}, "wait PROMPT:ORBIT_PROMPT_42")
    finally:
        _close_tab_quietly(ctx.mcp, uni_tab)

    # 4. Stealth & intrinsic tamper resilience
    ensure_tab(ctx.mcp, ctx.srv.url("/stealth"))
    s_snap = ctx.ok("snapshot", label="snapshot /stealth")
    ctx.ok("click", {"ref": find_ref(s_snap, "Run Stealth Action")}, "click Run Stealth Action")
    ctx.ok("wait", {"for": "text", "value": "STEALTH_ACTION_OK", "timeout_ms": 5000}, "wait STEALTH_ACTION_OK")
    audit = json.loads(ctx.eval(None, "window.runStealthAudit()", "eval runStealthAudit"))
    if (
        audit.get("webdriver") is not False
        or audit.get("leakPrepare") is not False
        or audit.get("leakErrorStack") is not False
        or audit.get("suspectGlobals") != []
        or audit.get("hasChrome") is not True
    ):
        raise CheckFailed(f"Stealth audit failed: {audit!r}")

    ensure_tab(ctx.mcp, ctx.srv.url("/tamper"))
    t_snap = ctx.ok("snapshot", label="snapshot /tamper")
    ctx.ok("click", {"ref": find_ref(t_snap, "Survive Tamper")}, "click Survive Tamper")
    if "TAMPER_CLICKED" not in ctx.ok("read", label="read /tamper"):
        raise CheckFailed("Tampered page click did not register")


# ---------------------------------------------------------------------------
# 4. files-net-cdp
# ---------------------------------------------------------------------------


def _find_network_request_id(net_list_txt: str, url_needle: str) -> str | None:
    parsed = _try_parse_json(net_list_txt)
    entries = parsed.get("requests") if isinstance(parsed, dict) else parsed
    if isinstance(entries, list):
        for entry in reversed(entries):
            if isinstance(entry, dict) and url_needle in str(entry.get("url", "")):
                req_id = str(entry.get("request_id") or entry.get("id") or "")
                if req_id:
                    return req_id
    for line in reversed(net_list_txt.splitlines()):
        if url_needle in line:
            match = re.search(r"(?:id=|request_id=)?([A-Za-z0-9._-]+)", line)
            if match:
                return match.group(1)
    return None


def check_files_net_cdp(ctx: VerifyContext) -> None:
    with tempfile.TemporaryDirectory(prefix="orbit-fnd-") as tmp_dir:
        tmp_path = pathlib.Path(os.path.realpath(tmp_dir))
        sample_path = tmp_path / "sample.txt"
        sample_path.write_text("ORBIT_UPLOAD_PAYLOAD", encoding="utf-8")
        dl_path = tmp_path / "report.txt"
        blob_path = tmp_path / "blob.txt"

        # 1. Upload (direct + intercepted chooser)
        ensure_tab(ctx.mcp, ctx.srv.url("/upload"))
        upload_snap = ctx.ok("snapshot", label="snapshot /upload")
        ctx.ok("upload", {"ref": find_ref(upload_snap, "Direct Upload"), "files": [str(sample_path)]}, "upload direct")
        if "uploaded:sample.txt:20" not in ctx.ok("read", label="read /upload direct"):
            raise CheckFailed("Direct upload status missing 'uploaded:sample.txt:20'")

        ctx.eval(None, "document.getElementById('upload-status').textContent = 'none'; true", "reset upload status")
        ctx.ok("click", {"ref": find_ref(upload_snap, "Choose Via Button")}, "click Choose Via Button")
        ctx.ok("upload", {"files": [str(sample_path)]}, "upload chooser")
        if "uploaded:sample.txt:20" not in ctx.ok("read", label="read /upload chooser"):
            raise CheckFailed("Intercepted chooser upload missing 'uploaded:sample.txt:20'")

        # 2. Download (HTTP attachment + blob:)
        dl_code = f"""
const p = await orbit.open({json.dumps(ctx.srv.url("/download"))});
try {{
  const snap = await p.snapshot();
  const [dlRes] = await Promise.all([
    p.waitForDownload({{ save_as: {json.dumps(str(dl_path))}, timeout_ms: 15000 }}),
    p.click(findRef(snap, "Download File")),
  ]);
  const listRes = await orbit.downloads({{ limit: 20 }});
  const [blobRes] = await Promise.all([
    p.waitForDownload({{ save_as: {json.dumps(str(blob_path))}, timeout_ms: 15000 }}),
    p.click(findRef(snap, "Download Blob")),
  ]);
  return JSON.stringify({{ dlRes, listRes, blobRes }});
}} finally {{
  await p.close().catch(() => null);
}}
"""
        dl_payload = json.loads(ctx.ok("script", {"code": dl_code}, "script /download", timeout=35.0))
        if not dl_path.exists() or dl_path.read_text(encoding="utf-8").strip() != "ORBIT_DOWNLOAD_OK":
            raise CheckFailed(f"HTTP download failed: {dl_payload!r}")
        if "report.txt" not in ctx.ok("downloads", {"limit": 20}, "downloads list"):
            raise CheckFailed("MCP downloads tool missing 'report.txt'")
        if not blob_path.exists() or blob_path.read_text(encoding="utf-8").strip() != "ORBIT_BLOB_OK":
            raise CheckFailed(f"Blob download failed: {dl_payload!r}")

        # 3. Cookies set/get/delete
        ck_tab = ensure_tab(ctx.mcp, ctx.srv.url(COOKIE_PATH))
        ck_url = ctx.srv.url(COOKIE_PATH)
        ctx.ok(
            "cookies",
            {"tab": ck_tab, "action": "set", "cookies": [{"name": "orbit_verify", "value": "ck_val_1", "url": ck_url}]},
            "cookies set",
        )
        if "ck_val_1" not in ctx.ok("cookies", {"tab": ck_tab, "action": "get"}, "cookies get"):
            raise CheckFailed("cookies(get) missing orbit_verify=ck_val_1")
        ctx.ok("cookies", {"tab": ck_tab, "action": "delete", "name": "orbit_verify", "url": ck_url}, "cookies delete")
        if "ck_val_1" in ctx.ok("cookies", {"tab": ck_tab, "action": "get"}, "cookies get after delete"):
            raise CheckFailed("cookies(delete) did not remove orbit_verify")

        # 4. Network mock/block/observe + HAR
        net_tab = ensure_tab(ctx.mcp, ctx.srv.url("/network-mock"))
        net_ok = False
        try:
            ctx.ok(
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
                "network mock",
            )
            ctx.ok("network", {"tab": net_tab, "action": "block", "urls": ["*/api/blocked*"]}, "network block")
            ctx.eval(net_tab, "Promise.all([window.runEcho(), window.runMocked(), window.runBlocked()]).then(() => true)", "run fetches")

            for elem_id, needle in (("mock-out", "orbit-mock"), ("block-out", "BLOCKED:"), ("echo-out", "orbit")):
                _poll_until(
                    lambda eid=elem_id: ctx.eval(net_tab, f"document.getElementById('{eid}').textContent"),
                    lambda txt, ndl=needle: ndl in txt,
                    timeout=5.0,
                    label=f"#{elem_id} contains {needle}",
                )

            net_list = ctx.ok("network", {"tab": net_tab, "action": "list", "limit": 50}, "network list")
            echo_id = _find_network_request_id(net_list, "/api/echo")
            if not echo_id:
                raise CheckFailed(f"Missing /api/echo request_id in network list:\n{net_list}")
            body_txt = ctx.ok("network", {"tab": net_tab, "action": "body", "request_id": echo_id}, "network body")
            if "orbit" not in body_txt or "echoed" not in body_txt:
                raise CheckFailed(f"Unexpected network(body): {body_txt!r}")
            har_data = _try_parse_json(ctx.ok("network", {"tab": net_tab, "action": "har"}, "network har"))
            har_log = har_data.get("log") if isinstance(har_data, dict) else None
            if not isinstance(har_log, dict) or har_log.get("version") != "1.2" or not isinstance(har_log.get("entries"), list):
                raise CheckFailed(f"Invalid HAR 1.2 output: {har_data!r}")
            net_ok = True
        finally:
            try:
                ctx.ok("network", {"tab": net_tab, "action": "clear_rules"}, "network clear_rules")
            except Exception as cleanup_exc:
                _log_cleanup_error("network clear_rules", cleanup_exc)
                if net_ok:
                    raise

        # 5. CDP direct call + PDF export
        ver_cdp = ctx.ok("cdp", {"tab": net_tab, "method": "Browser.getVersion"}, "cdp Browser.getVersion")
        if "product" not in ver_cdp and "protocolVersion" not in ver_cdp:
            raise CheckFailed(f"Unexpected Browser.getVersion response: {ver_cdp!r}")
        nav_cdp = ctx.ok("cdp", {"tab": net_tab, "method": "Page.getNavigationHistory"}, "cdp Page.getNavigationHistory")
        if "entries" not in nav_cdp and "currentIndex" not in nav_cdp:
            raise CheckFailed(f"Unexpected Page.getNavigationHistory response: {nav_cdp!r}")
        bad_cdp, _, _ = ctx.mcp.call_tool("cdp", {"tab": net_tab, "method": "InvalidNoDot"})
        if not bad_cdp.get("isError"):
            raise CheckFailed("Expected malformed cdp(InvalidNoDot) to fail")

        pdf_path = tmp_path / "export.pdf"
        ctx.ok("pdf", {"tab": ck_tab, "path": str(pdf_path)}, "pdf export")
        if not pdf_path.exists() or not pdf_path.read_bytes().startswith(b"%PDF"):
            raise CheckFailed(f"Exported PDF missing or invalid at {pdf_path}")


# ---------------------------------------------------------------------------
# 5. script-sessions
# ---------------------------------------------------------------------------


def _ps_has_session_host(
    ps_text: str,
    session_id: str,
    *,
    scoped_meta_pids: set[int] | None = None,
) -> bool:
    """Return True if `ps -axo pid=,command=` shows a live `__session-host` for `session_id`."""
    for line in ps_text.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) < 2:
            continue
        try:
            pid = int(parts[0])
        except ValueError:
            continue
        cmd = parts[1]
        if not _is_session_host_cmd(cmd):
            continue
        if _extract_session_host_id(cmd) == session_id:
            return True
        if scoped_meta_pids and pid in scoped_meta_pids:
            return True
    return False


def _session_host_alive(
    session_id: str,
    session_dirs: tuple[pathlib.Path, ...] | list[pathlib.Path] | None = None,
) -> bool:
    if sys.platform == "win32":
        safe_id = session_id.replace("'", "''")
        ps_cmd = (
            "if (Get-CimInstance Win32_Process -Filter \"Name='sedna.exe'\" "
            f"| Where-Object {{ $_.CommandLine -match '(^|\\s)__session-host\\s+{re.escape(safe_id)}(\\s|$)' }}) "
            "{ exit 0 } else { exit 1 }"
        )
        try:
            return (
                subprocess.run(
                    ["powershell", "-NoProfile", "-Command", ps_cmd],
                    capture_output=True,
                    timeout=5,
                    check=False,
                ).returncode
                == 0
            )
        except (OSError, subprocess.SubprocessError):
            return False
    try:
        out = subprocess.check_output(["ps", "-axo", "pid=,command="], text=True, timeout=5)
    except Exception:
        return False
    meta_pids = _collect_session_meta_pids(list(session_dirs), session_id=session_id) if session_dirs else None
    return _ps_has_session_host(out, session_id, scoped_meta_pids=meta_pids)


def check_script_sessions(ctx: VerifyContext) -> None:
    # 1. MCP `script` tool running Promise.all across 4 tabs
    urls = [ctx.srv.url("/basic"), ctx.srv.url("/page2"), ctx.srv.url("/spa"), ctx.srv.url("/long")]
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
    txt = ctx.ok("script", {"code": code}, "script parallel 4 tabs", metric="script_parallel_4", timeout=30.0)
    lengths = json.loads(txt)
    if not isinstance(lengths, list) or len(lengths) != 4 or any(n <= 0 for n in lengths):
        raise CheckFailed(f"Expected 4 non-empty snapshots from parallel script, got: {lengths!r}")

    # 2. `orbit run --session <id>` persistent state across two invocations + --reset + zero orphans
    session_id = f"verify-sess-{os.getpid()}"
    session_dirs = [ctx.app.sock_dir, ctx.app.profile] if ctx.app is not None else None
    basic_url = ctx.srv.url("/basic")
    step1 = (
        f"const page = await orbit.open({json.dumps(basic_url)});\n"
        "const marker = 'SESSION_PERSIST_42';\n"
        "return { marker, title: await page.eval('document.title') };"
    )
    step2 = "return { marker, title: await page.eval('document.title') };"
    session_ok = False
    try:
        r1 = subprocess.run(
            [str(ctx.cli_bin), "run", "--session", session_id, "--reset", "--json", "-e", step1],
            env=ctx.cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if r1.returncode != 0:
            raise CheckFailed(f"`orbit run` step 1 failed: {r1.stderr.strip() or r1.stdout.strip()}")
        d1 = json.loads(r1.stdout)
        if d1.get("value", d1).get("marker") != "SESSION_PERSIST_42":
            raise CheckFailed(f"`orbit run` step 1 unexpected output: {d1!r}")

        r2 = subprocess.run(
            [str(ctx.cli_bin), "run", "--session", session_id, "--json", "-e", step2],
            env=ctx.cli_env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if r2.returncode != 0:
            raise CheckFailed(f"`orbit run` step 2 failed: {r2.stderr.strip() or r2.stdout.strip()}")
        d2 = json.loads(r2.stdout)
        d2_val = d2.get("value", d2)
        if d2_val.get("marker") != "SESSION_PERSIST_42" or "Orbit Basic Fixture" not in str(d2_val.get("title", "")):
            raise CheckFailed(f"`orbit run` session did not persist across calls: {d2!r}")
        session_ok = True
    finally:
        close_err: str | None = None
        try:
            close_res = subprocess.run(
                [str(ctx.cli_bin), "session", "close", session_id],
                env=ctx.cli_env,
                capture_output=True,
                text=True,
                timeout=10,
                check=False,
            )
            try:
                _poll_until(
                    lambda: not _session_host_alive(session_id, session_dirs=session_dirs),
                    bool,
                    timeout=5.0,
                    interval=0.05,
                    label=f"__session-host {session_id} exit",
                )
            except CheckFailed:
                pass
            if close_res.returncode != 0:
                close_err = f"`orbit session close` failed: {close_res.stderr.strip() or close_res.stdout.strip()}"
            elif _session_host_alive(session_id, session_dirs=session_dirs):
                close_err = f"Orphan __session-host process remained for {session_id}"
        except Exception as cleanup_exc:
            close_err = f"`orbit session close` cleanup error: {cleanup_exc}"
        if close_err is not None:
            if session_ok:
                raise CheckFailed(close_err)
            _log_cleanup_error(f"session close({session_id})", CheckFailed(close_err))


# ---------------------------------------------------------------------------
# 6. quiet-space-handoff (isolated only)
# ---------------------------------------------------------------------------


def _spaces_from_state(st: dict[str, Any]) -> list[dict[str, Any]]:
    return [sp for nw in (st.get("normal_windows") or []) for sp in (nw.get("spaces") or []) if isinstance(sp, dict)]


def _find_space(st: dict[str, Any], space_id: int) -> dict[str, Any] | None:
    return next((sp for sp in _spaces_from_state(st) if sp.get("id") == space_id), None)


def check_quiet_space_handoff(ctx: VerifyContext) -> None:
    if ctx.live or ctx.cli is None or ctx.app is None:
        raise SkipCheck("requires isolated dev-verify mode")

    cli = ctx.cli
    prefs_path = ctx.app.profile / "ui-preferences.json"

    def _prefs_space_ids() -> set[int]:
        if not prefs_path.exists():
            return set()
        data = json.loads(prefs_path.read_text(encoding="utf-8"))
        return {int(sp["id"]) for sp in (data.get("spaces") or []) if isinstance(sp, dict) and sp.get("id") is not None}

    base_state = cli.call("dev_verify_state", {})
    normals = base_state.get("normal_windows") or []
    if not normals:
        raise CheckFailed(f"Expected at least 1 normal window, got: {base_state!r}")
    user_space_id = normals[0].get("active_space_id")
    user_tab_id = normals[0].get("active_tab_id")
    base_space_ids = {s["id"] for s in _spaces_from_state(base_state)}

    # 1. Quiet background TaskSpace + default release() auto-dispose
    with ctx.open_mcp(("--slim",), client_name="orbit-quiet-1") as mcp_q:
        require_ok(mcp_q.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Silent Lookup"})[0], "quiet open")
        require_ok(mcp_q.call_tool("snapshot", {})[0], "quiet snapshot")
        mid_state = cli.call("dev_verify_state", {})
        mid_normals = mid_state.get("normal_windows") or []
        if mid_normals[0].get("active_space_id") != user_space_id or mid_normals[0].get("active_tab_id") != user_tab_id:
            raise CheckFailed("Quiet open stole active Space/tab")
        new_spaces = [s for s in _spaces_from_state(mid_state) if s["id"] not in base_space_ids]
        if len(new_spaces) != 1:
            raise CheckFailed(f"Expected 1 new TaskSpace, got {new_spaces!r}")
        disposed_id = new_spaces[0]["id"]

        require_ok(mcp_q.call_tool("release", {"summary": "Lookup done"})[0], "release dispose")
        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: _find_space(st, disposed_id) is None,
            timeout=5.0,
            label="disposed TaskSpace removed",
        )
        if disposed_id in _prefs_space_ids():
            raise CheckFailed(f"Disposed space {disposed_id} leaked into ui-preferences.json")

        # 2. release(keep=[tab2], present="notify") graduates kept tab without stealing focus
        require_ok(mcp_q.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Draft"})[0], "open tab1")
        tab2 = parse_tab_id(require_ok(mcp_q.call_tool("open", {"url": ctx.srv.url("/page2")})[0], "open tab2"))
        deliver_ids = [s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {})) if s["id"] not in base_space_ids]
        if len(deliver_ids) != 1:
            raise CheckFailed(f"Expected 1 deliver candidate space, got {deliver_ids!r}")
        deliver_id = deliver_ids[0]
        require_ok(
            mcp_q.call_tool("release", {"keep": [tab2], "name": "Order Review", "present": "notify", "summary": "Ready"})[0],
            "release keep=[tab2]",
        )
        _poll_until(
            lambda: cli.call("dev_verify_state", {}),
            lambda st: (
                (_find_space(st, deliver_id) or {}).get("ownership") == "user"
                and (_find_space(st, deliver_id) or {}).get("name") == "Order Review"
                and (_find_space(st, deliver_id) or {}).get("tab_count") == 1
                and (_find_space(st, deliver_id) or {}).get("delivered_unread") is True
                and (st.get("normal_windows") or [{}])[0].get("active_space_id") == user_space_id
            ),
            timeout=5.0,
            label="delivered space graduated",
        )

    # Legitimate negative-assertion quiet window: confirm MCP disconnect does not destroy delivered Space.
    time.sleep(0.25)
    if _find_space(cli.call("dev_verify_state", {}), deliver_id) is None:
        raise CheckFailed(f"Delivered space {deliver_id} destroyed on MCP disconnect")

    # 3. hand_off + wait_for_control + dev_verify_resume_handoff
    known_before_ho = {s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {}))}
    with ctx.open_mcp(("--slim",), client_name="orbit-quiet-handoff") as mcp_h:
        require_ok(mcp_h.call_tool("open", {"url": ctx.srv.url("/basic"), "name": "Handoff Flow"})[0], "handoff open")
        ho_ids = [s["id"] for s in _spaces_from_state(cli.call("dev_verify_state", {})) if s["id"] not in known_before_ho]
        if len(ho_ids) != 1:
            raise CheckFailed(f"Expected 1 handoff space, got {ho_ids!r}")
        ho_id = ho_ids[0]
        handoff = require_ok(mcp_h.call_tool("hand_off", {"reason": "Complete 2FA"})[0], "hand_off")
        if "Resume Agent" not in handoff:
            raise CheckFailed(f"Handoff omitted the control for resuming the agent: {handoff!r}")
        if (cli.call("dev_verify_state", {}).get("normal_windows") or [{}])[0].get("active_space_id") != user_space_id:
            raise CheckFailed("Quiet hand_off switched user active_space_id")

        wfc_result: dict[str, Any] = {}

        def _wait_thread() -> None:
            try:
                wfc_result["res"] = mcp_h.call_tool("wait_for_control", {"timeout_ms": 10000})[0]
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
        _release_quietly(mcp_h, "handoff cleanup")

    # 4. take_over attach/detach without closing user tabs + switch_space
    with ctx.open_mcp(client_name="orbit-verify-takeover") as mcp_take:
        spaces_txt = require_ok(mcp_take.call_tool("spaces")[0], "take_over spaces")
        m_sw = re.search(r"\(id (\d+);[^)]*window (w\d+)\)", spaces_txt)
        if not m_sw:
            raise CheckFailed(f"Expected space id and window_id in spaces:\n{spaces_txt}")
        target_space_id, target_window_id = m_sw.group(1), m_sw.group(2)

        bad_tab = mcp_take.call_tool(
            "take_over",
            {"reason": "bogus tab", "window_id": target_window_id, "space_id": target_space_id, "tab_id": "t999999"},
        )[0]
        if not bad_tab.get("isError"):
            raise CheckFailed("Expected take_over with bogus tab_id to fail")

        try:
            require_ok(
                mcp_take.call_tool("take_over", {"reason": "probe", "window_id": target_window_id, "space_id": target_space_id})[0],
                "take_over probe",
            )
            existing_tab_id = parse_tab_id(require_ok(mcp_take.call_tool("tabs")[0], "tabs during takeover"))
            require_ok(mcp_take.call_tool("release", {"summary": "release probe"})[0], "release probe")

            take_txt = require_ok(
                mcp_take.call_tool(
                    "take_over",
                    {"reason": "explicit tab", "window_id": target_window_id, "space_id": target_space_id, "tab_id": existing_tab_id},
                )[0],
                "take_over explicit tab_id",
            )
            if not re.search(rf"^\s*-\s+{re.escape(existing_tab_id)}\b[^:\n]*\bshowing\b", take_txt, re.MULTILINE):
                raise CheckFailed(f"Expected {existing_tab_id!r} showing in take_over:\n{take_txt}")

            bad_space = mcp_take.call_tool("take_over", {"reason": "bad space", "space_id": "999999"})[0]
            if not bad_space.get("isError"):
                raise CheckFailed("Expected nonexistent space_id take_over to fail")
            require_ok(mcp_take.call_tool("tabs")[0], "tabs preserved after failed take_over")

            agent_tab = parse_tab_id(
                require_ok(mcp_take.call_tool("open", {"url": ctx.srv.url("/basic"), "new_tab": True})[0], "take_over open")
            )
            snap = require_ok(mcp_take.call_tool("snapshot", {"tab": agent_tab})[0], "take_over snapshot")
            require_ok(mcp_take.call_tool("click", {"tab": agent_tab, "ref": find_ref(snap, SUBMIT_FORM_LABEL)})[0], "take_over click")
            ss_res = mcp_take.call_tool("screenshot", {"tab": agent_tab})[0]
            require_ok(ss_res, "take_over screenshot")
            b64, _ = result_image_b64(ss_res)
            if not b64 or not base64.b64decode(b64).startswith((PNG_MAGIC, JPEG_SOI)):
                raise CheckFailed("take_over screenshot invalid")
            require_ok(mcp_take.call_tool("close_tab", {"tab": agent_tab})[0], "take_over close_tab")

            sw_res, sw_ms, _ = mcp_take.call_tool("switch_space", {"space": "Agents", "reason": "clean detach"})
            require_ok(sw_res, "switch_space detach")
            ctx.record_metric("space_switch", sw_ms)
        finally:
            _release_quietly(mcp_take, "cleanup takeover")


# ---------------------------------------------------------------------------
# 7. isolation-guardrails (isolated only)
# ---------------------------------------------------------------------------


def check_isolation_guardrails(ctx: VerifyContext) -> None:
    if ctx.live or ctx.cli is None or ctx.app is None:
        raise SkipCheck("requires isolated dev-verify mode")

    # 1. Space / Profile / Private cookie isolation across seeded Spaces
    spaces_txt = ctx.ok("spaces", label="spaces")
    for expected in ("Agents", "Personal", "Work", "Private"):
        if expected not in spaces_txt:
            raise CheckFailed(f"Expected space {expected!r} in spaces output")
    if not ctx.mcp.call_tool("switch_space", {"space": "nonexistent-verify-space", "reason": "probe"})[0].get("isError"):
        raise CheckFailed("Expected nonexistent space switch to fail")

    try:
        ctx.ok("switch_space", {"space": "Private", "reason": "unrestricted access"}, "switch Private")
        ctx.ok("switch_space", {"space": "Personal", "reason": "set personal cookie"}, "switch Personal", metric="space_switch")
        ensure_tab(ctx.mcp, ctx.srv.url("/cookie?set=personal_tok"))
        if "COOKIE_VAL=personal_tok" not in ctx.ok("read", label="read Personal cookie"):
            raise CheckFailed("Personal cookie not set")

        ctx.ok("switch_space", {"space": "Work", "reason": "check work isolation"}, "switch Work", metric="space_switch")
        ensure_tab(ctx.mcp, ctx.srv.url(COOKIE_PATH))
        if COOKIE_NONE_MARKER not in ctx.ok("read", label="read Work cookie"):
            raise CheckFailed("Cookie leaked from Personal into Work")

        ctx.ok("switch_space", {"space": "Personal", "reason": "verify personal persisted"}, "switch Personal 2", metric="space_switch")
        ensure_tab(ctx.mcp, ctx.srv.url(COOKIE_PATH))
        if "COOKIE_VAL=personal_tok" not in ctx.ok("read", label="read Personal cookie 2"):
            raise CheckFailed("Personal cookie did not persist")

        ctx.ok("switch_space", {"space": "Agents", "reason": "return to Agents"}, "switch Agents")
        if "/cookie" in ctx.ok("tabs", label="tabs in Agents"):
            raise CheckFailed("Stale Main-profile tab remained after switch_space('Agents')")
    finally:
        try:
            ctx.mcp.call_tool("switch_space", {"space": "Agents", "reason": "cleanup"})
        except Exception as exc:
            _log_cleanup_error("switch_space('Agents')", exc)

    # 2. allowed_domains & read_only guardrails
    elsewhere = ctx.srv.url("/page2").replace("127.0.0.1", "localhost", 1)
    with ctx.open_mcp(client_name="orbit-verify-allowed-domains") as mcp_ad:
        _require_refused(mcp_ad.call_tool("open", {"url": elsewhere, "allowed_domains": ["127.0.0.1"]})[0], "open outside allowed_domains", "localhost", "127.0.0.1")
        tab = parse_tab_id(require_ok(mcp_ad.call_tool("open", {"url": ctx.srv.url("/basic")})[0], "open inside allowed_domains"))
        _require_refused(mcp_ad.call_tool("navigate", {"tab": tab, "url": elsewhere})[0], "navigate outside allowed_domains", "localhost")
        _require_refused(mcp_ad.call_tool("open", {"url": ctx.srv.url("/basic"), "allowed_domains": ["example.com"]})[0], "changing guardrails", "cannot change")
        require_ok(mcp_ad.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/page2")})[0], "navigate inside allowed_domains")
        _release_quietly(mcp_ad, "allowed_domains check")

    with ctx.open_mcp(client_name="orbit-verify-read-only") as mcp_ro:
        tab = parse_tab_id(require_ok(mcp_ro.call_tool("open", {"url": ctx.srv.url("/basic"), "read_only": True})[0], "open read_only"))
        snap = require_ok(mcp_ro.call_tool("snapshot", {"tab": tab})[0], "snapshot while read_only")
        submit = find_ref(snap, SUBMIT_FORM_LABEL)
        _require_refused(mcp_ro.call_tool("click", {"tab": tab, "ref": submit})[0], "click while read_only", "read_only")
        _require_refused(mcp_ro.call_tool("eval", {"tab": tab, "expression": "1"})[0], "eval while read_only", "read_only")
        require_ok(mcp_ro.call_tool("navigate", {"tab": tab, "url": ctx.srv.url("/page2")})[0], "navigate while read_only")
        _release_quietly(mcp_ro, "read_only check")

    # 3. agent-audit.jsonl (0600 perms, secret redaction, `orbit audit --json`)
    audit_tab = ensure_tab(ctx.mcp, ctx.srv.url("/basic"))
    try:
        ctx.ok(
            "cookies",
            {"action": "set", "cookies": [{"name": "audit_test_cookie", "value": "SUPER_SECRET_COOKIE_VALUE_XYZ", "url": ctx.srv.url("/basic")}]},
            "set cookie for audit",
        )
        ctx.ok("cookies", {"action": "delete", "name": "audit_test_cookie", "url": ctx.srv.url("/basic")}, "delete audit cookie")
    finally:
        _close_tab_quietly(ctx.mcp, audit_tab)

    cmd = [str(ctx.cli_bin), "audit", "--tail", "25", "--json"]
    sock_path = ctx.cli_env.get("ORBIT_DEV_AGENT_SOCKET")
    if sock_path:
        audit_path = pathlib.Path(sock_path).parent / "agent-audit.jsonl"
        if not audit_path.exists():
            raise CheckFailed(f"Expected audit log at {audit_path}")
        if sys.platform != "win32":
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
                    raise CheckFailed(f"Missing {key!r} in audit entry: {entry!r}")
            if "SUPER_SECRET_COOKIE_VALUE_XYZ" in ln:
                raise CheckFailed("Unredacted cookie secret found in agent-audit.jsonl")
        cmd.extend(["--path", str(audit_path)])

    proc = subprocess.run(cmd, env=ctx.cli_env, capture_output=True, text=True, timeout=15, check=False)
    if proc.returncode != 0:
        raise CheckFailed(f"`orbit audit` failed: {proc.stderr.strip() or proc.stdout.strip()}")
    parsed_audit = json.loads(proc.stdout)
    if parsed_audit.get("count", 0) < 1 or not parsed_audit.get("entries"):
        raise CheckFailed(f"`orbit audit --json` returned no entries: {parsed_audit!r}")

    # 4. adblock blocks external ad script while allowing /ads/banner.js
    ab_tab = ensure_tab(ctx.mcp, ctx.srv.url("/adblock-test"))
    try:
        state = _poll_until(
            lambda: json.loads(ctx.eval(ab_tab, "JSON.stringify({ local: Boolean(window.__localAdLoaded), extLoaded: Boolean(window.__externalAdLoaded), extErr: Boolean(window.__externalAdError) })")),
            lambda d: d.get("local") is True and (d.get("extErr") is True or d.get("extLoaded") is True),
            timeout=5.0,
            label="adblock fixture script states",
        )
        if state.get("extLoaded"):
            raise CheckFailed(f"External ad script unexpectedly loaded: {state!r}")
        sp_txt = ctx.ok("space", {"action": "info"}, "space info adblock")
        m_ab = re.search(r"adblock=(true|false) \(blocked (\d+)\)", sp_txt)
        if not m_ab or m_ab.group(1) != "true" or int(m_ab.group(2)) < 1:
            raise CheckFailed(f"Expected adblock=true and blocked >= 1 in space info: {sp_txt!r}")
        if "to false" not in ctx.ok("space", {"action": "set_adblock", "enabled": False}, "set_adblock false"):
            raise CheckFailed("Expected adblock set to false")
        if "to true" not in ctx.ok("space", {"action": "set_adblock", "enabled": True}, "set_adblock true"):
            raise CheckFailed("Expected adblock set to true")
    finally:
        _close_tab_quietly(ctx.mcp, ab_tab)


# ---------------------------------------------------------------------------
# 8. agent-tx-hybrid-batch
# ---------------------------------------------------------------------------


def check_agent_tx_hybrid_batch(ctx: VerifyContext) -> None:
    tx_url = ctx.srv.url("/tx-form")
    tab = ensure_tab(ctx.mcp, tx_url)
    try:
        # 1. Hybrid batch: tx-eligible type/select + default trusted click + then_snapshot
        batch_txt = ctx.ok(
            "batch",
            {
                "steps": [
                    {"tool": "type", "args": {"tab": tab, "locator": "css:#name", "text": "Alice", "clear": True}},
                    {"tool": "type", "args": {"tab": tab, "locator": "css:#email", "text": "alice@orbit.dev", "clear": True}},
                    {"tool": "type", "args": {"tab": tab, "locator": "css:#notes", "text": "Hybrid tx batch", "clear": True}},
                    {"tool": "select", "args": {"tab": tab, "locator": "css:#role", "values": ["admin"]}},
                    {"tool": "click", "args": {"tab": tab, "locator": "css:#submit"}},
                ],
                "then_snapshot": True,
            },
            "tx hybrid batch + trusted submit",
        )
        expected_result = "TX_SUBMITTED: Alice | alice@orbit.dev | admin | Hybrid tx batch | trusted=true"
        for expected_snap_token in ("Alice", "alice@orbit.dev", "Hybrid tx batch", "Submit Tx"):
            if expected_snap_token not in batch_txt:
                raise CheckFailed(f"Expected updated snapshot with {expected_snap_token!r} in batch output:\n{batch_txt!r}")
        tx_result_txt = ctx.eval(tab, "document.getElementById('tx-result').textContent", "eval tx-result").strip()
        if tx_result_txt != expected_result:
            raise CheckFailed(f"Expected tx-result {expected_result!r}, got: {tx_result_txt!r}")

        state = json.loads(ctx.eval(tab, "window.__txState", "eval __txState after batch"))
        for field_name in ("name", "email", "notes", "role"):
            ev = state.get("events", {}).get(field_name, {})
            if ev.get("input", 0) < 1 or ev.get("change", 0) < 1:
                raise CheckFailed(f"Expected input/change events on {field_name!r}, got: {ev!r}")
        for tracked_field in ("name", "email"):
            if state.get("trackerResets", {}).get(tracked_field, 0) < 1:
                raise CheckFailed(f"Expected _valueTracker reset on {tracked_field!r}, got: {state.get('trackerResets')!r}")
        if state.get("submitClicks") != 1 or state.get("submitTrusted") != [True]:
            raise CheckFailed(f"Expected 1 trusted submit click, got: {state!r}")

        # 2. click(mode="fast") updates #fast-count cleanly without navigating
        ctx.ok("click", {"tab": tab, "locator": "css:#fast-btn", "mode": "fast"}, "fast click #fast-btn")
        fast_count = ctx.eval(tab, "document.getElementById('fast-count').textContent.trim()", "eval fast-count").strip()
        if fast_count != "1":
            raise CheckFailed(f"Expected fast-count '1' after fast click, got: {fast_count!r}")

        # 3. contenteditable #rich inside a batch transparently falls back to CDP and preserves text
        ctx.ok(
            "batch",
            {
                "steps": [
                    {"tool": "type", "args": {"tab": tab, "locator": "css:#name", "text": "Carol", "clear": True}},
                    {"tool": "type", "args": {"tab": tab, "locator": "css:#rich", "text": "Rich Hello", "clear": True}},
                    {"tool": "type", "args": {"tab": tab, "locator": "css:#notes", "text": "After rich", "clear": True}},
                ]
            },
            "batch with contenteditable fallback",
        )
        rich_state = json.loads(
            ctx.eval(
                tab,
                "({ name: document.getElementById('name').value, rich: document.getElementById('rich').textContent, notes: document.getElementById('notes').value })",
                "eval contenteditable fallback state",
            )
        )
        if (
            rich_state.get("name") != "Carol"
            or "Rich Hello" not in str(rich_state.get("rich", ""))
            or rich_state.get("notes") != "After rich"
        ):
            raise CheckFailed(f"contenteditable batch fallback mismatch: {rich_state!r}")
    finally:
        _close_tab_quietly(ctx.mcp, tab)

    # 4. page.fill(..., { submit, then_snapshot: true }) via script
    script_code = f"""
const page = await orbit.open({json.dumps(tx_url)});
try {{
  const res = await page.fill(
    {{ "css:#name": "Bob", "css:#email": "bob@orbit.dev", "css:#role": ["editor"] }},
    {{ submit: "css:#submit", then_snapshot: true }}
  );
  const state = await page.eval("window.__txState");
  const resultText = await page.eval("document.getElementById('tx-result').textContent");
  return JSON.stringify({{ res, state, resultText }});
}} finally {{
  await page.close().catch(() => null);
}}
"""
    script_out = json.loads(ctx.ok("script", {"code": script_code}, "script page.fill tx"))
    expected_script_result = "TX_SUBMITTED: Bob | bob@orbit.dev | editor |  | trusted=true"
    if script_out.get("resultText") != expected_script_result:
        raise CheckFailed(f"script page.fill resultText mismatch: {script_out!r}")
    s_state = script_out.get("state", {})
    if s_state.get("submitTrusted") != [True]:
        raise CheckFailed(f"script page.fill submit was not trusted: {s_state!r}")
    if s_state.get("trackerResets", {}).get("name", 0) < 1 or s_state.get("trackerResets", {}).get("email", 0) < 1:
        raise CheckFailed(f"script page.fill did not reset _valueTracker: {s_state!r}")
    res_payload = json.dumps(script_out.get("res", {}))
    for expected_snap_token in ("Bob", "bob@orbit.dev", "Submit Tx"):
        if expected_snap_token not in res_payload:
            raise CheckFailed(f"script page.fill(then_snapshot=true) missing {expected_snap_token!r} in snapshot: {script_out.get('res')!r}")

    # 5. read_only: true refuses batch with tx-eligible type/select/click
    with ctx.open_mcp(client_name="orbit-verify-tx-ro") as mcp_ro:
        ro_tab = parse_tab_id(
            require_ok(
                mcp_ro.call_tool("open", {"url": tx_url, "read_only": True})[0],
                "open /tx-form read_only",
            )
        )
        try:
            ro_res, _, _ = mcp_ro.call_tool(
                "batch",
                {
                    "steps": [
                        {"tool": "type", "args": {"tab": ro_tab, "locator": "css:#name", "text": "Blocked"}},
                        {"tool": "select", "args": {"tab": ro_tab, "locator": "css:#role", "values": ["admin"]}},
                        {"tool": "click", "args": {"tab": ro_tab, "locator": "css:#fast-btn", "mode": "fast"}},
                    ]
                },
            )
            ro_txt = result_text(ro_res)
            if not (ro_res.get("isError") or "REFUSED" in ro_txt or "read_only" in ro_txt.lower()):
                raise CheckFailed(f"Expected read_only batch to be refused, got: {ro_txt!r}")
            if "read_only" not in ro_txt.lower():
                raise CheckFailed(f"Expected 'read_only' in refusal message, got: {ro_txt!r}")
            ro_snap = require_ok(mcp_ro.call_tool("snapshot", {"tab": ro_tab})[0], "snapshot /tx-form read_only")
            if "Blocked" in ro_snap:
                raise CheckFailed("read_only batch modified #name despite refusal")
        finally:
            _release_quietly(mcp_ro, "tx read_only check")


# ---------------------------------------------------------------------------
# 9. agent-trusted-click-pipeline
# ---------------------------------------------------------------------------


def check_agent_trusted_click_pipeline(ctx: VerifyContext) -> None:
    tab1 = parse_tab_id(ctx.ok("open", {"url": ctx.srv.url("/click-pipeline")}, "open /click-pipeline"))
    tab2: str | None = None
    try:
        snap = ctx.ok("snapshot", {"tab": tab1}, "snapshot /click-pipeline")
        ref_counter = find_ref(snap, "Increment Counter")
        ref_dbl = find_ref(snap, "Double Click Target")
        ref_alert = find_ref(snap, "Trigger Alert")
        ref_js_nav = find_ref(snap, "JS nav")

        # 1. 10 back-to-back default clicks on #counter-btn, recording per-call wall-clock ms.
        for i in range(10):
            t0 = time.monotonic()
            res, _, _ = ctx.mcp.call_tool("click", {"tab": tab1, "ref": ref_counter})
            elapsed_ms = (time.monotonic() - t0) * 1000.0
            require_ok(res, f"click #counter-btn #{i + 1}")
            ctx.record_metric("click_pipeline_10", elapsed_ms)

        counter_val = ctx.eval(tab1, "document.getElementById('counter-val').textContent", "counter == 10")
        if counter_val.strip() != "10":
            raise CheckFailed(f"Expected #counter-val == '10', got {counter_val!r}")
        trusted_log = json.loads(
            ctx.eval(tab1, "document.getElementById('trusted-log').textContent", "trusted-log 10")
        )
        if len(trusted_log) != 10 or not all(v is True for v in trusted_log):
            raise CheckFailed(f"Expected 10 trusted clicks in #trusted-log, got {trusted_log!r}")

        # 2. Double click #dbl-btn with double=True.
        ctx.ok("click", {"tab": tab1, "ref": ref_dbl, "double": True}, "double click #dbl-btn")
        dbl_count = ctx.eval(tab1, "document.getElementById('dbl-count').textContent", "dbl-count == 1")
        if dbl_count.strip() != "1":
            raise CheckFailed(f"Expected #dbl-count == '1', got {dbl_count!r}")
        dbl_trusted = json.loads(
            ctx.eval(tab1, "document.getElementById('dbl-trusted-log').textContent", "dbl-trusted-log")
        )
        if dbl_trusted != [True]:
            raise CheckFailed(f"Expected [True] in #dbl-trusted-log, got {dbl_trusted!r}")

        # 3. Open a 2nd tab so tab1 becomes hidden (osr_hidden), then click #counter-btn on tab1 by tab id.
        tab2 = parse_tab_id(ctx.ok("open", {"url": ctx.srv.url("/basic")}, "open 2nd tab to hide tab1"))
        ctx.ok("click", {"tab": tab1, "ref": ref_counter}, "click #counter-btn on hidden tab1")
        counter_after_hidden = ctx.eval(tab1, "document.getElementById('counter-val').textContent", "counter == 11")
        if counter_after_hidden.strip() != "11":
            raise CheckFailed(f"Expected #counter-val == '11' after hidden tab click, got {counter_after_hidden!r}")
        trusted_log_11 = json.loads(
            ctx.eval(tab1, "document.getElementById('trusted-log').textContent", "trusted-log 11")
        )
        if len(trusted_log_11) != 11 or not all(v is True for v in trusted_log_11):
            raise CheckFailed(f"Expected 11 trusted clicks in #trusted-log, got {trusted_log_11!r}")
        _close_tab_quietly(ctx.mcp, tab2)
        tab2 = None

        # 4. Click #alert-btn on tab1, verify prompt return with receipt.dialog, and dismiss via dialog(accept=true).
        t_alert = time.monotonic()
        receipt_txt = ctx.ok(
            "script",
            {
                "code": (
                    f"const p = (await orbit.tabs()).find(t => t.id === {json.dumps(tab1)});\n"
                    f"if (!p) throw new Error('missing tab1');\n"
                    f"const r = await p.click({json.dumps(ref_alert)});\n"
                    "return JSON.stringify(r?.receipt ?? null);"
                )
            },
            "click #alert-btn for receipt.dialog",
            timeout=10.0,
        )
        alert_elapsed = time.monotonic() - t_alert
        if alert_elapsed > 5.0:
            raise CheckFailed(f"Alert click took too long ({alert_elapsed:.2f}s)")
        receipt = json.loads(receipt_txt)
        dlg = receipt.get("dialog") if isinstance(receipt, dict) else None
        if not isinstance(dlg, dict) or dlg.get("type") != "alert" or dlg.get("message") != "pipeline-ok":
            raise CheckFailed(f"Expected receipt.dialog alert('pipeline-ok'), got {receipt!r}")
        ctx.ok("dialog", {"tab": tab1, "accept": True}, "dismiss alert dialog")

        # 5. Click #js-nav-btn and verify click settles onto /basic; navigate back, click #nav-link and verify /basic.
        ctx.ok("click", {"tab": tab1, "ref": ref_js_nav}, "click #js-nav-btn")
        js_nav_path = ctx.eval(tab1, "location.pathname", "location.pathname after #js-nav-btn")
        if js_nav_path.strip() != "/basic":
            raise CheckFailed(f"Expected #js-nav-btn click to settle onto /basic, got {js_nav_path!r}")

        ctx.ok("navigate", {"tab": tab1, "url": ctx.srv.url("/click-pipeline")}, "navigate back to /click-pipeline")
        snap_back = ctx.ok("snapshot", {"tab": tab1}, "snapshot /click-pipeline after back")
        ref_nav_link = find_ref(snap_back, "Go basic")
        ctx.ok("click", {"tab": tab1, "ref": ref_nav_link}, "click #nav-link")
        nav_link_path = ctx.eval(tab1, "location.pathname", "location.pathname after #nav-link")
        if nav_link_path.strip() != "/basic":
            raise CheckFailed(f"Expected #nav-link click to settle onto /basic, got {nav_link_path!r}")
    finally:
        if tab2 is not None:
            _close_tab_quietly(ctx.mcp, tab2)
        _close_tab_quietly(ctx.mcp, tab1)


# ---------------------------------------------------------------------------
# 10. agent-push-wait-and-fastpath
# ---------------------------------------------------------------------------


def _assert_wait_happened(res: dict[str, Any], label: str) -> None:
    txt = require_ok(res, label)
    sc = res.get("structuredContent")
    if isinstance(sc, dict) and "happened" in sc:
        if sc.get("happened") is not True:
            raise CheckFailed(f"{label} expected happened=True, got {sc!r} ({txt!r})")
        return
    if "It happened" not in txt:
        raise CheckFailed(f"{label} did not happen: {txt!r}")


def check_agent_push_wait_and_fastpath(ctx: VerifyContext) -> None:
    cli = ctx.cli if not ctx.live else None
    base_space_ids: set[int] = set()
    if cli is not None:
        base_state = cli.call("dev_verify_state", {})
        base_space_ids = {s["id"] for s in _spaces_from_state(base_state)}

    with ctx.open_mcp(client_name="orbit-push-fastpath") as mcp:
        tab1 = parse_tab_id(
            require_ok(mcp.call_tool("open", {"url": ctx.srv.url("/watch-async")})[0], "open /watch-async")
        )
        snap = require_ok(mcp.call_tool("snapshot", {"tab": tab1})[0], "snapshot /watch-async")
        ref_arm_late = find_ref(snap, "Arm Late")
        ref_arm_url = find_ref(snap, "Arm URL")
        ref_repaint = find_ref(snap, "Repaint Block")

        # 1. Push wait: selector (#late-el, 40ms) -> immediate text (READY_40MS) -> url (step=done, 40ms)
        require_ok(mcp.call_tool("click", {"tab": tab1, "ref": ref_arm_late})[0], "click #arm-late")
        t0 = time.monotonic()
        wait_sel_res, _, _ = mcp.call_tool(
            "wait",
            {"tab": tab1, "for": "selector", "value": "#late-el", "state": "visible", "timeout_ms": 3000},
        )
        wait_sel_ms = (time.monotonic() - t0) * 1000.0
        _assert_wait_happened(wait_sel_res, "wait selector #late-el")
        ctx.record_metric("wait_push_selector", wait_sel_ms)

        t0 = time.monotonic()
        wait_txt_res, _, _ = mcp.call_tool(
            "wait",
            {"tab": tab1, "for": "text", "value": "READY_40MS", "timeout_ms": 3000},
        )
        wait_txt_ms = (time.monotonic() - t0) * 1000.0
        _assert_wait_happened(wait_txt_res, "wait text READY_40MS")
        ctx.record_metric("wait_push_text", wait_txt_ms)
        if wait_txt_ms >= IMMEDIATE_WAIT_BUDGET_MS:
            raise CheckFailed(
                f"Immediate wait(for='text') took {wait_txt_ms:.2f}ms (expected < {IMMEDIATE_WAIT_BUDGET_MS:.0f}ms)"
            )

        require_ok(mcp.call_tool("click", {"tab": tab1, "ref": ref_arm_url})[0], "click #arm-url")
        t0 = time.monotonic()
        wait_url_res, _, _ = mcp.call_tool(
            "wait",
            {"tab": tab1, "for": "url", "value": "step=done", "timeout_ms": 3000},
        )
        wait_url_ms = (time.monotonic() - t0) * 1000.0
        _assert_wait_happened(wait_url_res, "wait url step=done")
        ctx.record_metric("wait_push_url", wait_url_ms)

        # 2. 5 back-to-back OSR screenshots on unchanged page (identical valid JPEG), then repaint & verify pixel change
        require_ok(
            mcp.call_tool(
                "eval",
                {
                    "tab": tab1,
                    "expression": "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))",
                },
            )[0],
            "wait rAF before cached screenshots",
        )
        warm_shot, _, _ = mcp.call_tool("screenshot", {"tab": tab1, "format": "jpeg", "quality": 80})
        require_ok(warm_shot, "warmup screenshot /watch-async")
        warm_b64, _ = result_image_b64(warm_shot)
        if not warm_b64:
            raise CheckFailed("Warmup screenshot returned no image")
        baseline_bytes = base64.b64decode(warm_b64)
        warm_info = analyze_jpeg_header(baseline_bytes)
        if warm_info["width"] <= 0 or warm_info["height"] <= 0:
            raise CheckFailed(f"Invalid warmup JPEG dimensions: {warm_info!r}")

        for i in range(5):
            t0 = time.monotonic()
            shot_res, _, raw_shot_bytes = mcp.call_tool("screenshot", {"tab": tab1, "format": "jpeg", "quality": 80})
            shot_ms = (time.monotonic() - t0) * 1000.0
            require_ok(shot_res, f"cached screenshot #{i + 1}")
            ctx.record_metric("screenshot_cached_5", shot_ms, raw_shot_bytes)
            b64_img, _ = result_image_b64(shot_res)
            if not b64_img:
                raise CheckFailed(f"Cached screenshot #{i + 1} returned no image")
            raw_jpg = base64.b64decode(b64_img)
            analyze_jpeg_header(raw_jpg)
            if raw_jpg != baseline_bytes:
                raise CheckFailed(
                    f"Cached screenshot #{i + 1} bytes differed on unchanged page "
                    f"({len(raw_jpg)} vs {len(baseline_bytes)})"
                )

        require_ok(mcp.call_tool("click", {"tab": tab1, "ref": ref_repaint})[0], "click #repaint-btn")
        require_ok(
            mcp.call_tool(
                "eval",
                {
                    "tab": tab1,
                    "expression": "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))",
                },
            )[0],
            "wait rAF after #repaint-btn",
        )

        def _take_fresh_jpeg() -> bytes:
            t_start = time.monotonic()
            res, _, raw_b = mcp.call_tool("screenshot", {"tab": tab1, "format": "jpeg", "quality": 80})
            ms = (time.monotonic() - t_start) * 1000.0
            require_ok(res, "fresh screenshot after repaint")
            b64_f, _ = result_image_b64(res)
            if not b64_f:
                raise CheckFailed("Fresh screenshot after repaint returned no image")
            jpg_b = base64.b64decode(b64_f)
            info = analyze_jpeg_header(jpg_b)
            if info["width"] <= 0 or info["height"] <= 0:
                raise CheckFailed(f"Fresh screenshot invalid JPEG: {info!r}")
            ctx.record_metric("screenshot_fresh", ms, raw_b)
            return jpg_b

        _poll_until(
            _take_fresh_jpeg,
            lambda b: b != baseline_bytes,
            timeout=3.0,
            interval=0.05,
            label="fresh screenshot bytes changed after #repaint-btn",
        )

        # 3. 15 back-to-back snapshot + snapshot(diff=true) calls
        for i in range(15):
            t0 = time.monotonic()
            s_res, _, raw_s_bytes = mcp.call_tool("snapshot", {"tab": tab1})
            s_ms = (time.monotonic() - t0) * 1000.0
            require_ok(s_res, f"fast snapshot #{i + 1}")
            ctx.record_metric("fast_snapshot_15", s_ms, raw_s_bytes)

            t1 = time.monotonic()
            d_res, _, raw_d_bytes = mcp.call_tool("snapshot", {"tab": tab1, "diff": True})
            d_ms = (time.monotonic() - t1) * 1000.0
            require_ok(d_res, f"fast snapshot diff #{i + 1}")
            ctx.record_metric("fast_snapshot_diff_15", d_ms, raw_d_bytes)

        # 4. Open a 2nd tab sequentially (/basic), verify clean load + zero residue on release
        tab2 = parse_tab_id(
            require_ok(mcp.call_tool("open", {"url": ctx.srv.url("/basic")})[0], "open 2nd tab /basic")
        )
        _assert_wait_happened(
            mcp.call_tool("wait", {"tab": tab2, "for": "text", "value": "Orbit Basic Fixture", "timeout_ms": 5000})[0],
            "wait /basic text on 2nd tab",
        )
        created_space_ids: set[int] = set()
        if cli is not None:
            mid_state = cli.call("dev_verify_state", {})
            created_space_ids = {s["id"] for s in _spaces_from_state(mid_state)} - base_space_ids

        require_ok(mcp.call_tool("release", {"summary": "push-wait-and-fastpath done"})[0], "release space")
        if cli is not None and created_space_ids:
            _poll_until(
                lambda: cli.call("dev_verify_state", {}),
                lambda st: all(_find_space(st, sid) is None for sid in created_space_ids),
                timeout=5.0,
                label="released TaskSpace removed with zero residue",
            )

    # 5. Verify read_only: true refuses mutating tools even with FastRouter active
    with ctx.open_mcp(client_name="orbit-push-fastpath-ro") as mcp_ro:
        ro_tab = parse_tab_id(
            require_ok(
                mcp_ro.call_tool("open", {"url": ctx.srv.url("/watch-async"), "read_only": True})[0],
                "open /watch-async read_only",
            )
        )
        try:
            ro_snap = require_ok(mcp_ro.call_tool("snapshot", {"tab": ro_tab})[0], "snapshot while read_only")
            ro_arm = find_ref(ro_snap, "Arm Late")
            _require_refused(
                mcp_ro.call_tool("click", {"tab": ro_tab, "ref": ro_arm})[0],
                "click while read_only",
                "read_only",
            )
            _require_refused(
                mcp_ro.call_tool("eval", {"tab": ro_tab, "expression": "1"})[0],
                "eval while read_only",
                "read_only",
            )
        finally:
            _release_quietly(mcp_ro, "read_only fastpath check")


# ---------------------------------------------------------------------------
# 12. cycle-leak-probe (opt-in --leak, isolated only)
# ---------------------------------------------------------------------------


def check_cycle_leak_probe(ctx: VerifyContext) -> None:
    if ctx.live:
        raise SkipCheck("requires isolated mode")

    cycles = 6
    pages = ["/basic", "/spa", "/visual-red"]

    warm_tab = parse_tab_id(ctx.ok("open", {"url": ctx.srv.url(pages[0])}, "cycle warmup open"))
    try:
        ctx.ok("snapshot", {"tab": warm_tab}, "cycle warmup snapshot")
    finally:
        _close_tab_quietly(ctx.mcp, warm_tab)
    # Legitimate RSS settle window before baseline process-tree sample.
    time.sleep(0.3)

    session_dirs = [ctx.app.sock_dir, ctx.app.profile] if ctx.app is not None else []
    session_prefix = f"verify-sess-{os.getpid()}"
    start_res = sample_orbit_resources(
        ctx.root_pid,
        session_dirs=session_dirs,
        session_prefix=session_prefix,
    )
    for i in range(cycles):
        tab_id = parse_tab_id(ctx.ok("open", {"url": ctx.srv.url(pages[i % len(pages)])}, f"cycle {i} open"))
        try:
            ctx.ok("snapshot", {"tab": tab_id}, f"cycle {i} snapshot")
        finally:
            _close_tab_quietly(ctx.mcp, tab_id)

    # Legitimate RSS settle window after tab teardown before final sample.
    time.sleep(0.5)
    end_res = sample_orbit_resources(
        ctx.root_pid,
        session_dirs=session_dirs,
        session_prefix=session_prefix,
    )
    rss_delta = round(end_res["total_rss_mb"] - start_res["total_rss_mb"], 2)
    ctx.resources = {
        "cycles": cycles,
        "rss_start_mb": start_res["total_rss_mb"],
        "rss_end_mb": end_res["total_rss_mb"],
        "rss_delta_mb": rss_delta,
        "proc_count": end_res["proc_count"],
        "orphan_session_hosts": end_res["orphan_session_hosts"],
    }
    if end_res["orphan_session_hosts"] > 0:
        raise CheckFailed(f"Found {end_res['orphan_session_hosts']} orphan `orbit __session-host` process(es)")
    if ctx.root_pid is not None and rss_delta > ctx.max_rss_growth_mb:
        raise CheckFailed(
            f"RSS grew by {rss_delta:.1f} MB over {cycles} cycles "
            f"(limit: {ctx.max_rss_growth_mb:.1f} MB; {start_res['total_rss_mb']:.1f} -> {end_res['total_rss_mb']:.1f} MB)"
        )


# ---------------------------------------------------------------------------
# 11. agent-phase-b-turbo-skills-webmcp
# ---------------------------------------------------------------------------


def _run_orbit_cli_json(
    cli_bin: pathlib.Path,
    args: list[str],
    env: dict[str, str],
    label: str,
    timeout: float = 30.0,
) -> Any:
    proc = subprocess.run(
        [str(cli_bin), *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    if proc.returncode != 0:
        raise CheckFailed(f"{label} failed (rc={proc.returncode}): {proc.stderr.strip() or proc.stdout.strip()}")
    try:
        return json.loads(proc.stdout)
    except Exception as exc:
        raise CheckFailed(f"{label} returned non-JSON stdout: {proc.stdout!r} ({exc})") from exc


def _assert_api_items_discovered(apis_list: list[dict[str, Any]], label: str) -> None:
    items_ep = next(
        (
            ep
            for ep in apis_list
            if "/api/items" in str(ep.get("template", "") or ep.get("path", "") or ep.get("url", "") or ep.get("sample_url", ""))
        ),
        None,
    )
    if items_ep is None:
        raise CheckFailed(f"{label}: expected /api/items in apis list, got: {apis_list!r}")
    pag_params = [str(p) for p in (items_ep.get("pagination_params") or [])]
    if "page" not in pag_params or "limit" not in pag_params:
        raise CheckFailed(f"{label}: expected pagination_params to contain 'page' and 'limit', got: {items_ep!r}")
    auth_headers = [str(h).lower() for h in (items_ep.get("auth_headers") or [])]
    if "x-csrf-token" not in auth_headers:
        raise CheckFailed(f"{label}: expected auth_headers to contain 'x-csrf-token', got: {items_ep!r}")


def _assert_apis_mcp_reply(res: dict[str, Any], txt: str, label: str) -> None:
    sc = res.get("structuredContent") if isinstance(res, dict) else None
    apis_list = sc.get("apis") if isinstance(sc, dict) else None
    if isinstance(apis_list, list):
        _assert_api_items_discovered([ep for ep in apis_list if isinstance(ep, dict)], label)
        return
    parsed = _try_parse_json(txt)
    if isinstance(parsed, dict) and isinstance(parsed.get("apis"), list):
        _assert_api_items_discovered([ep for ep in parsed["apis"] if isinstance(ep, dict)], label)
        return
    if isinstance(parsed, list):
        _assert_api_items_discovered([ep for ep in parsed if isinstance(ep, dict)], label)
        return
    # Formatted text reply from `format_api_endpoints_reply`:
    # e.g. "GET http://127.0.0.1:.../api/items (1x; pagination=[page,limit], auth=[x-csrf-token])"
    line = next((ln for ln in txt.splitlines() if "/api/items" in ln), None)
    if line is None:
        raise CheckFailed(f"{label}: expected /api/items in apis reply, got: {txt!r}")
    low = line.lower()
    if "page" not in low or "limit" not in low:
        raise CheckFailed(f"{label}: expected pagination params 'page' and 'limit' in {line!r}")
    if "x-csrf-token" not in low:
        raise CheckFailed(f"{label}: expected auth header 'x-csrf-token' in {line!r}")


def _assert_watch_network_result(res: dict[str, Any], txt: str, label: str) -> None:
    sc = res.get("structuredContent") if isinstance(res, dict) else None
    data = sc if isinstance(sc, dict) else _try_parse_json(txt)
    if isinstance(data, dict):
        if data.get("happened") is not True or data.get("kind") != "network":
            raise CheckFailed(f"{label}: expected happened=True and kind='network', got {data!r} ({txt!r})")
        return
    if "Matched condition" in txt and "(network:" in txt:
        return
    raise CheckFailed(f"{label}: expected network watch match, got {txt!r}")


def check_agent_phase_b_turbo_skills_webmcp(ctx: VerifyContext) -> None:
    api_app_url = ctx.srv.url("/api-app")
    items_base_url = ctx.srv.url("/api/items")
    webmcp_url = ctx.srv.url("/webmcp")

    # 1. /api-app: network(action="apis") + secret redaction + wait(for="watch") network race
    # Open a neutral page first so CDP Network.enable is active before /api-app's onload fetch fires.
    tab1 = parse_tab_id(ctx.ok("open", {"url": ctx.srv.url("/basic")}, "open /basic before /api-app"))
    try:
        ctx.ok("navigate", {"tab": tab1, "url": api_app_url}, "navigate /api-app")
        _assert_wait_happened(
            ctx.mcp.call_tool("wait", {"tab": tab1, "for": "text", "value": "LOADED_PAGE_1", "timeout_ms": 5000})[0],
            "wait /api-app initial fetch",
        )
        apis_res, _, _ = ctx.mcp.call_tool("network", {"tab": tab1, "action": "apis"})
        apis_txt = require_ok(apis_res, "network(action='apis')")
        if "secret-csrf-token-value" in apis_txt or "secret-csrf-token-value" in json.dumps(apis_res):
            raise CheckFailed("Secret CSRF token value leaked in network(action='apis') reply")
        _assert_apis_mcp_reply(apis_res, apis_txt, "network(action='apis')")

        snap = require_ok(ctx.mcp.call_tool("snapshot", {"tab": tab1})[0], "snapshot /api-app")
        trigger_ref = find_ref(snap, "Trigger API")
        ctx.ok("click", {"tab": tab1, "ref": trigger_ref}, "click #trigger-api")
        t0 = time.monotonic()
        watch_res, _, _ = ctx.mcp.call_tool(
            "wait",
            {
                "tab": tab1,
                "for": "watch",
                "conditions": [
                    {"kind": "network", "value": "page=2"},
                    {"kind": "selector", "value": "#never-exists"},
                ],
                "timeout_ms": 5000,
            },
        )
        watch_ms = (time.monotonic() - t0) * 1000.0
        watch_txt = require_ok(watch_res, "wait(for='watch') network race")
        _assert_watch_network_result(watch_res, watch_txt, "wait(for='watch')")
        ctx.record_metric("watch_network_race", watch_ms)
    finally:
        _close_tab_quietly(ctx.mcp, tab1)

    # 2. script: page.apis(), page.fetchAll (10 pages, concurrency=5), and page.watch(...)
    turbo_code = f"""
const page = await orbit.open({json.dumps(ctx.srv.url("/basic"))});
try {{
  await page.goto({json.dumps(api_app_url)});
  await page.waitForText('LOADED_PAGE_1', 5000);
  const apisRaw = await page.apis();
  const apisJson = JSON.stringify(apisRaw);
  if (apisJson.includes('secret-csrf-token-value')) {{
    throw new Error('Secret CSRF token value leaked in page.apis()');
  }}
  const apisList = Array.isArray(apisRaw) ? apisRaw : (apisRaw && Array.isArray(apisRaw.apis) ? apisRaw.apis : []);

  const reqs = Array.from({{ length: 10 }}, (_, i) => ({{
    url: {json.dumps(items_base_url)} + '?page=' + (i + 1) + '&limit=5',
  }}));
  const t0 = Date.now();
  const fetchRes = await page.fetchAll(reqs, {{ concurrency: 5 }});
  const fetchAllMs = Date.now() - t0;
  const results = Array.isArray(fetchRes) ? fetchRes : (fetchRes && Array.isArray(fetchRes.results) ? fetchRes.results : []);
  if (results.length !== 10) {{
    throw new Error('Expected 10 fetchAll results, got ' + results.length);
  }}
  let totalItems = 0;
  for (const r of results) {{
    if (r.status !== 200) throw new Error('Expected status 200, got ' + r.status);
    const body = typeof r.body === 'string' ? JSON.parse(r.body) : r.body;
    if (!body || !Array.isArray(body.items)) throw new Error('Missing items in fetchAll body');
    totalItems += body.items.length;
  }}
  if (totalItems !== 50) {{
    throw new Error('Expected 50 total items, got ' + totalItems);
  }}

  await page.locator('css:#trigger-api').click();
  const watchRes = await page.watch(
    [
      {{ kind: 'network', value: 'page=2' }},
      {{ kind: 'selector', value: '#never-exists' }},
    ],
    {{ timeout_ms: 5000 }},
  );
  return JSON.stringify({{ apisList, totalItems, fetchAllMs, watchRes }});
}} finally {{
  await page.close().catch(() => null);
}}
"""
    turbo_txt = ctx.ok("script", {"code": turbo_code}, "script page.apis + fetchAll + page.watch", timeout=30.0)
    turbo_data = json.loads(turbo_txt)
    _assert_api_items_discovered(turbo_data.get("apisList") or [], "page.apis()")
    if turbo_data.get("totalItems") != 50:
        raise CheckFailed(f"page.fetchAll expected 50 total items, got {turbo_data!r}")
    ctx.record_metric("fetch_all_10_pages", float(turbo_data["fetchAllMs"]))
    watch_js = turbo_data.get("watchRes") or {}
    if watch_js.get("happened") is not True or watch_js.get("kind") != "network":
        raise CheckFailed(f"page.watch expected happened=True and kind='network', got {watch_js!r}")

    # 3. allowed_domains refuses fetch(requests=[...]) containing a disallowed host
    elsewhere_api = ctx.srv.url("/api/items?page=1&limit=5").replace("127.0.0.1", "localhost", 1)
    with ctx.open_mcp(client_name="orbit-verify-phase-b-ad") as mcp_ad:
        ad_tab = parse_tab_id(
            require_ok(
                mcp_ad.call_tool("open", {"url": api_app_url, "allowed_domains": ["127.0.0.1"]})[0],
                "open /api-app allowed_domains",
            )
        )
        try:
            _require_refused(
                mcp_ad.call_tool(
                    "fetch",
                    {
                        "tab": ad_tab,
                        "requests": [
                            {"url": ctx.srv.url("/api/items?page=1&limit=5")},
                            {"url": elsewhere_api},
                        ],
                    },
                )[0],
                "fetch(requests) with disallowed host",
                "localhost",
            )
        finally:
            _release_quietly(mcp_ad, "phase-b allowed_domains check")

    # 4. /webmcp: snapshot header includes [webmcp: sum_numbers] + page.webmcp.list() / call()
    webmcp_tab = parse_tab_id(ctx.ok("open", {"url": webmcp_url}, "open /webmcp"))
    try:
        webmcp_snap = ctx.ok("snapshot", {"tab": webmcp_tab}, "snapshot /webmcp")
        if "[webmcp: sum_numbers]" not in webmcp_snap:
            raise CheckFailed(f"Expected '[webmcp: sum_numbers]' in /webmcp snapshot header:\n{webmcp_snap[:400]}")
    finally:
        _close_tab_quietly(ctx.mcp, webmcp_tab)

    webmcp_code = f"""
const page = await orbit.open({json.dumps(webmcp_url)});
try {{
  const toolsRaw = await page.webmcp.list();
  const tools = Array.isArray(toolsRaw) ? toolsRaw : (toolsRaw && Array.isArray(toolsRaw.tools) ? toolsRaw.tools : []);
  const result = await page.webmcp.call('sum_numbers', {{ a: 19, b: 23 }});
  return JSON.stringify({{ tools, result }});
}} finally {{
  await page.close().catch(() => null);
}}
"""
    webmcp_txt = ctx.ok("script", {"code": webmcp_code}, "script page.webmcp", timeout=30.0)
    webmcp_data = json.loads(webmcp_txt)
    tools_list = webmcp_data.get("tools") or []
    if not any(isinstance(t, dict) and t.get("name") == "sum_numbers" for t in tools_list):
        raise CheckFailed(f"page.webmcp.list() missing sum_numbers: {tools_list!r}")
    if (webmcp_data.get("result") or {}).get("sum") != 42:
        raise CheckFailed(f"page.webmcp.call('sum_numbers', {{a:19, b:23}}) expected {{sum:42}}, got {webmcp_data!r}")

    # 5. Temporary ORBIT_SKILLS_DIR: orbit skill save/list/run, orbit.skill(...) in-process, orbit skill rm
    with tempfile.TemporaryDirectory(prefix="orbit-skills-") as tmp_skills_dir:
        skills_env = dict(ctx.cli_env)
        skills_env["ORBIT_SKILLS_DIR"] = tmp_skills_dir

        save_out = _run_orbit_cli_json(
            ctx.cli_bin,
            [
                "skill",
                "save",
                "sum-skill",
                "-e",
                "return { sum: (params.a || 0) + (params.b || 0), inProcess: true };",
                "--description",
                "Sum two numbers",
                "--domains",
                "127.0.0.1",
                "--json",
            ],
            skills_env,
            "orbit skill save",
        )
        if not save_out:
            raise CheckFailed(f"Unexpected orbit skill save output: {save_out!r}")

        list_out = _run_orbit_cli_json(ctx.cli_bin, ["skill", "list", "--json"], skills_env, "orbit skill list")
        skills_entries = list_out.get("skills", list_out) if isinstance(list_out, dict) else list_out
        if not any(isinstance(s, dict) and s.get("name") == "sum-skill" for s in (skills_entries or [])):
            raise CheckFailed(f"orbit skill list missing sum-skill: {list_out!r}")

        run_out = _run_orbit_cli_json(
            ctx.cli_bin,
            ["skill", "run", "sum-skill", "--args", json.dumps({"a": 19, "b": 23}), "--json"],
            skills_env,
            "orbit skill run",
        )
        run_val = run_out.get("value", run_out) if isinstance(run_out, dict) else run_out
        if not isinstance(run_val, dict) or run_val.get("sum") != 42:
            raise CheckFailed(f"orbit skill run expected sum=42, got {run_out!r}")

        in_proc_code = (
            "const t0 = Date.now();\n"
            "const out = await orbit.skill('sum-skill', { a: 19, b: 23 });\n"
            "return { out, elapsedMs: Date.now() - t0 };"
        )
        in_proc_res = _run_orbit_cli_json(
            ctx.cli_bin,
            ["run", "--json", "-e", in_proc_code],
            skills_env,
            "orbit.skill in-process",
        )
        in_proc_val = in_proc_res.get("value", in_proc_res) if isinstance(in_proc_res, dict) else in_proc_res
        if not isinstance(in_proc_val, dict) or (in_proc_val.get("out") or {}).get("sum") != 42:
            raise CheckFailed(f"orbit.skill('sum-skill') expected sum=42, got {in_proc_res!r}")
        ctx.record_metric("skill_in_process", float(in_proc_val.get("elapsedMs", 0.0)))

        _run_orbit_cli_json(ctx.cli_bin, ["skill", "rm", "sum-skill", "--json"], skills_env, "orbit skill rm")
        list_after = _run_orbit_cli_json(ctx.cli_bin, ["skill", "list", "--json"], skills_env, "orbit skill list after rm")
        after_entries = list_after.get("skills", list_after) if isinstance(list_after, dict) else list_after
        if any(isinstance(s, dict) and s.get("name") == "sum-skill" for s in (after_entries or [])):
            raise CheckFailed(f"sum-skill still present after orbit skill rm: {list_after!r}")

    # 5. MCP Resources protocol (`resources/list` & `resources/read` for `sedna://context/pinned`)
    res_list_msg, _, _ = ctx.mcp.request("resources/list", {})
    res_list = (res_list_msg.get("result") or {}).get("resources")
    if not isinstance(res_list, list) or not any(
        isinstance(item, dict) and item.get("uri") == "sedna://context/pinned" for item in res_list
    ):
        raise CheckFailed(f"MCP resources/list missing sedna://context/pinned: {res_list_msg!r}")

    res_read_msg, _, _ = ctx.mcp.request("resources/read", {"uri": "sedna://context/pinned"})
    contents = (res_read_msg.get("result") or {}).get("contents")
    if (
        not isinstance(contents, list)
        or not contents
        or contents[0].get("uri") != "sedna://context/pinned"
        or contents[0].get("mimeType") != "text/markdown"
        or not str(contents[0].get("text") or "").strip()
    ):
        raise CheckFailed(f"MCP resources/read returned unexpected payload: {res_read_msg!r}")


# ---------------------------------------------------------------------------
# 13-14. tab-sleep-policy / space-sleep-policy (opt-in --sleep, isolated only)
# ---------------------------------------------------------------------------

# `app/src/browser/idle.rs`: the idle look runs every 30s, and a page is put
# to sleep on the look after it is asked. Waiting out three looks shows that
# loaded tabs past the old six-tab cap are no longer unloaded.
SLEEP_CAP_IDLE_WINDOW_S = 95.0
# `space_sleep_minutes` is at least 5, and the agent must also be quiet for
# `AGENT_QUIET` (5 min); allow two more looks on top.
SPACE_COLD_TIMEOUT_S = 8 * 60.0


def _has_work_expression() -> str:
    """The exact `HAS_WORK_IN_IT` question Sedna asks a page before sleeping it."""
    source = ROOT / "crates" / "orbit-browser-core" / "src" / "idle.rs"
    src = source.read_text(encoding="utf-8")
    m = re.search(r'const HAS_WORK_IN_IT: &str = r#"(.*?)"#;', src, re.S)
    if m is None:
        raise HarnessError(f"HAS_WORK_IN_IT not found in {source}")
    return m.group(1)


@contextlib.contextmanager
def _sleep_app(ctx: VerifyContext, label: str, settings: dict[str, Any]) -> Iterator[tuple[OrbitAppRunner, CliClient]]:
    """A Sedna of its own, so sleep settings and memory pressure touch no other check."""
    if ctx.live or ctx.app is None:
        raise SkipCheck("requires isolated mode")
    out = ctx.app.out_dir / label
    seeds = {"settings.json": json.dumps({"onboarded": True, "agents": True, **settings})}
    with OrbitAppRunner(
        ctx.app.bundle,
        out,
        extra_env={"ORBIT_DEV_VERIFY": "1"},
        keep_scratch=ctx.app.keep_scratch,
        seed_files=seeds,
    ) as app:
        with CliClient(app.cli_sock_path) as cli:
            cli.hello()
            yield app, cli


def _normal_spaces(cli_sock: pathlib.Path) -> list[dict[str, Any]]:
    # A fresh connection per look, so a long wait never rides one socket.
    with CliClient(cli_sock) as fresh:
        fresh.hello()
        state = fresh.call("dev_verify_state", {})
    return [s for w in state["normal_windows"] for s in w["spaces"]]


def _active_loaded(cli_sock: pathlib.Path) -> int:
    with CliClient(cli_sock) as fresh:
        fresh.hello()
        window = fresh.call("dev_verify_state", {})["normal_windows"][0]
    active = next(s for s in window["spaces"] if s["id"] == window["active_space_id"])
    return int(active["loaded_tab_count"])


def check_tab_sleep_policy(ctx: VerifyContext) -> None:
    with _sleep_app(ctx, "tab-sleep", {}) as (app, cli):
        base = _active_loaded(app.cli_sock_path)
        for i in range(9):
            cli.call("dev_verify_open_in_normal", {"url": ctx.srv.url(f"/basic?sleep={i}")})
        want = base + 9
        _poll_until(lambda: _active_loaded(app.cli_sock_path), lambda n: n >= want, timeout=30.0, interval=0.5, label=f"{want} loaded tabs")

        # Legitimate idle window: sleeping is driven by Sedna's own 30s look.
        time.sleep(SLEEP_CAP_IDLE_WINDOW_S)
        loaded = _active_loaded(app.cli_sock_path)
        if loaded != want:
            raise CheckFailed(f"tabs unloaded with memory plentiful: {loaded}/{want} still loaded")

        cli.call("dev_verify_memory_pressure", {"level": "warning"})
        loaded = _poll_until(
            lambda: _active_loaded(app.cli_sock_path), lambda n: n <= 3, timeout=70.0, interval=1.0, label="Warning cap of 3 loaded tabs"
        )
        if loaded != 3:
            raise CheckFailed(f"Warning left {loaded} tabs loaded, expected 3")

        has_work = _has_work_expression()
        with app.mcp_client() as mcp:
            mcp.initialize(client_name="orbit-verify-sleep")
            tab = parse_tab_id(require_ok(mcp.call_tool("open", {"url": ctx.srv.url("/editable")})[0], "open /editable"))

            def asks(setup: str) -> bool:
                expr = f"(() => {{ {setup}; return {has_work}; }})()"
                txt = require_ok(mcp.call_tool("eval", {"tab": tab, "expression": expr})[0], "eval has-work").strip()
                if txt not in ("true", "false"):
                    raise CheckFailed(f"has-work answered {txt!r}")
                return txt == "true"

            cases = [
                ("untouched list, range and color controls", "document.activeElement.blur()", False),
                ("edited email", "document.getElementById('contact').value = 'new@demo.test'", True),
                ("restored email", "document.getElementById('contact').value = 'user@demo.test'", False),
                ("edited meeting", "document.getElementById('meeting').value = '2026-12-15T11:31'", True),
                ("restored meeting", "document.getElementById('meeting').value = '2026-12-15T11:30'", False),
                ("list first item", "document.getElementById('list').selectedIndex = 0", True),
                ("list cleared", "document.getElementById('list').selectedIndex = -1", False),
                ("range edited", "document.getElementById('slider').value = '22'", True),
                ("range reset", "document.getElementById('slider').value = ''", False),
                ("color edited", "document.getElementById('color').value = '#654321'", True),
                ("color reset", "document.getElementById('color').value = ''", False),
                ("caret in contenteditable", "document.getElementById('rich').focus()", True),
                (
                    "caret in shadow-DOM contenteditable",
                    "document.activeElement.blur();"
                    "document.getElementById('shadow-host').shadowRoot.getElementById('shadow-rich').focus()",
                    True,
                ),
                ("designMode on", "document.activeElement.blur(); document.designMode = 'on'", True),
                (
                    "typed textarea",
                    "document.designMode = 'off'; document.getElementById('draft-area').value = 'typed'",
                    True,
                ),
            ]
            for label, setup, expected in cases:
                if asks(setup) != expected:
                    raise CheckFailed(f"has-work for {label}: expected {expected}")
            # Real input, then blur. A focus-only check or a synthetic event
            # cannot distinguish an edited host from the fixture's initial text.
            if asks("document.getElementById('draft-area').value = ''; document.activeElement.blur()"):
                raise CheckFailed("pristine fields kept the page awake")
            require_ok(
                mcp.call_tool("type", {"tab": tab, "locator": "css:#rich", "text": "keep this draft"})[0],
                "edit rich text",
            )
            if not asks("document.getElementById('draft-area').focus()"):
                raise CheckFailed("blurred rich-text edit was not protected")
            if asks("document.getElementById('rich').remove()"):
                raise CheckFailed("detached editor still kept the page awake")

            # Drive native controls with trusted input, as changing .value in JS
            # cannot produce a partially typed number or a user-edited list.
            def insert(field: str, text: str) -> None:
                if asks(f"document.getElementById('{field}').focus()"):
                    raise CheckFailed(f"unexpected draft before editing {field}")
                require_ok(mcp.call_tool("cdp", {
                    "tab": tab, "method": "Input.insertText", "params": {"text": text},
                })[0], f"type in {field}")

            insert("mirrored", "unsaved")
            if not asks("""
                const f = document.getElementById('mirrored');
                f.blur();
                if (f.value !== 'unsaved' || f.defaultValue !== f.value) throw Error('mirror failed');
            """):
                raise CheckFailed("synchronizing defaultValue hid a real edit")
            if asks("document.getElementById('mirrored').remove()"):
                raise CheckFailed("a detached text field kept the page awake")

            insert("quantity", "123e")
            if not asks("""
                const f = document.getElementById('quantity');
                f.blur();
                if (!f.validity.badInput || f.value !== '') throw Error('expected incomplete input');
            """):
                raise CheckFailed("incomplete number was treated as empty")
            if asks("document.getElementById('quantity').value = ''"):
                raise CheckFailed("cleared number kept the page awake")

            if asks("document.getElementById('list').focus()"):
                raise CheckFailed("unmodified list kept the page awake")
            require_ok(mcp.call_tool("press", {"tab": tab, "key": "ArrowDown"})[0], "choose a list option")
            if not asks("""
                const list = document.getElementById('list');
                if (list.selectedIndex < 0) throw Error('list did not receive selection');
                list.disabled = true;
            """):
                raise CheckFailed("disabling a list hid a real selection")
            if asks("document.getElementById('list').selectedIndex = -1"):
                raise CheckFailed("a disabled list restored to its initial state kept the page awake")
            _release_quietly(mcp, "tab-sleep-policy done")


def check_space_sleep_policy(ctx: VerifyContext) -> None:
    with _sleep_app(ctx, "space-sleep", {"space_sleep_minutes": 5}) as (app, cli):
        # The person's Space: an agent's work delivered with keep "all".
        with app.mcp_client() as mcp:
            mcp.initialize(client_name="orbit-verify-mine")
            require_ok(mcp.call_tool("open", {"url": ctx.srv.url("/basic?mine=1"), "name": "Mine"})[0], "open mine 1")
            require_ok(
                mcp.call_tool("open", {"url": ctx.srv.url("/page2?mine=2"), "new_tab": True})[0], "open mine 2"
            )
            require_ok(mcp.call_tool("release", {"keep": "all", "present": "silent", "summary": "done"})[0], "deliver")
        # An agent's Space: its agent stays connected and goes quiet (a
        # disconnected agent's Space is disposed at once).
        with app.mcp_client() as agent:
            agent.initialize(client_name="orbit-verify-quiet-agent")
            require_ok(agent.call_tool("open", {"url": ctx.srv.url("/basic?agent=1"), "name": "Agent"})[0], "open agent 1")
            require_ok(
                agent.call_tool("open", {"url": ctx.srv.url("/page2?agent=2"), "new_tab": True})[0], "open agent 2"
            )

            def pick() -> tuple[dict[str, Any], dict[str, Any] | None]:
                spaces = _normal_spaces(app.cli_sock_path)
                mine = next(s for s in spaces if s["name"] == "Mine")
                return mine, next((s for s in spaces if s["name"] == "Agent"), None)

            mine, agent_space = pick()
            if mine["is_agent"]:
                raise CheckFailed("delivered Space is still agent-controlled")
            if agent_space is None or not agent_space["is_agent"]:
                raise CheckFailed(f"agent Space missing or not agent-controlled: {agent_space!r}")
            mine_before = int(mine["loaded_tab_count"])
            if mine_before == 0:
                raise CheckFailed("delivered Space has no loaded tabs to keep")

            mine, agent_space = _poll_until(
                pick,
                lambda v: v[1] is not None and v[1]["loaded_tab_count"] == 0,
                timeout=SPACE_COLD_TIMEOUT_S,
                interval=10.0,
                label="cold agent Space to sleep",
            )
            if int(mine["loaded_tab_count"]) != mine_before:
                raise CheckFailed(
                    f"the person's Space slept as a whole: {mine['loaded_tab_count']}/{mine_before} loaded"
                )


IDLE_TICK_WAIT_S = 35.0


def _active_space_snapshot(cli_sock: pathlib.Path) -> dict[str, Any]:
    with CliClient(cli_sock) as fresh:
        fresh.hello()
        window = fresh.call("dev_verify_state", {})["normal_windows"][0]
    return next(s for s in window["spaces"] if s["id"] == window["active_space_id"])


def check_tab_freeze_usability(ctx: VerifyContext) -> None:
    """Verify post-freeze interactivity, Warning draft preservation, and space wake idle-clock reset."""
    with _sleep_app(ctx, "tab-freeze-usability", {}) as (app, cli):
        with app.mcp_client() as mcp:
            mcp.initialize(client_name="orbit-verify-freeze-usability")
            try:
                active_space = _active_space_snapshot(app.cli_sock_path)
                user_space_id = active_space["id"]

                # 1. Post-freeze interactivity: open /sleep-interactive, click #inc-btn,
                # type draft, switch away, trigger Warning freeze (<= 3 tabs), switch back,
                # click #inc-btn and verify count == 2, draft preserved, and eval works.
                require_ok(
                    mcp.call_tool("take_over", {"space_id": str(user_space_id), "reason": "freeze usability setup"})[0],
                    "take_over user space",
                )
                sleep_tab = parse_tab_id(
                    require_ok(
                        mcp.call_tool("open", {"url": ctx.srv.url("/sleep-interactive"), "new_tab": True})[0],
                        "open /sleep-interactive",
                    )
                )
                require_ok(
                    mcp.call_tool("wait", {"tab": sleep_tab, "for": "selector", "value": "#inc-btn", "timeout_ms": 5000})[0],
                    "wait #inc-btn",
                )
                require_ok(mcp.call_tool("click", {"tab": sleep_tab, "locator": "css:#inc-btn"})[0], "click #inc-btn #1")
                count1 = require_ok(
                    mcp.call_tool("eval", {"tab": sleep_tab, "expression": "document.getElementById('count').textContent"})[0],
                    "eval count == 1",
                ).strip()
                if count1 != "1":
                    raise CheckFailed(f"expected #count == '1' before freeze, got {count1!r}")

                require_ok(
                    mcp.call_tool(
                        "type",
                        {"tab": sleep_tab, "locator": "css:#draft-box", "text": "draft-keep", "clear": True},
                    )[0],
                    "type draft-keep",
                )
                require_ok(
                    mcp.call_tool("open", {"url": ctx.srv.url("/basic?freeze=other"), "new_tab": True})[0],
                    "open other tab to background /sleep-interactive",
                )
                require_ok(
                    mcp.call_tool("release", {"keep": "all", "summary": "freeze trigger"})[0],
                    "release before freeze",
                )

                cli.call("dev_verify_memory_pressure", {"level": "warning"})
                _poll_until(
                    lambda: _active_space_snapshot(app.cli_sock_path),
                    lambda sp: int(sp["loaded_tab_count"]) >= 2,
                    timeout=10.0,
                    interval=0.25,
                    label="tabs remain loaded after freeze with <= 3 tabs",
                )

                require_ok(
                    mcp.call_tool(
                        "take_over",
                        {"space_id": str(user_space_id), "tab_id": sleep_tab, "reason": "verify post-freeze interactivity"},
                    )[0],
                    "take_over back to sleep_tab",
                )
                require_ok(
                    mcp.call_tool("click", {"tab": sleep_tab, "locator": "css:#inc-btn"})[0],
                    "click #inc-btn #2 after freeze",
                )
                post_freeze_raw = require_ok(
                    mcp.call_tool(
                        "eval",
                        {
                            "tab": sleep_tab,
                            "expression": (
                                "JSON.stringify({"
                                "count: document.getElementById('count').textContent, "
                                "draft: document.getElementById('draft-box').value, "
                                "events: window.__sleepEvents"
                                "})"
                            ),
                        },
                    )[0],
                    "eval post-freeze state",
                )
                if "Cannot find default execution context" in post_freeze_raw:
                    raise CheckFailed(f"post-freeze eval hit missing execution context: {post_freeze_raw!r}")
                post_freeze = json.loads(post_freeze_raw)
                if post_freeze.get("count") != "2":
                    raise CheckFailed(f"expected #count == '2' after post-freeze click, got {post_freeze!r}")
                if post_freeze.get("draft") != "draft-keep":
                    raise CheckFailed(f"expected #draft-box == 'draft-keep' after freeze, got {post_freeze!r}")

                # 2. Warning preserves draft tabs: open an open Shadow DOM
                # draft tab alongside /sleep-interactive ("draft-keep") and push
                # both outside WARN_PRESSURE_CAP = 3 with 3 newer non-draft tabs.
                # Warning must sleep non-draft excess tabs while keeping both
                # draft tabs loaded without reload.
                shadow_tab = parse_tab_id(
                    require_ok(
                        mcp.call_tool("open", {"url": ctx.srv.url("/sleep-shadow-draft"), "new_tab": True})[0],
                        "open /sleep-shadow-draft",
                    )
                )
                require_ok(
                    mcp.call_tool("wait", {"tab": shadow_tab, "for": "selector", "value": "#shadow-host", "timeout_ms": 5000})[0],
                    "wait #shadow-host",
                )
                shadow_before = json.loads(
                    require_ok(
                        mcp.call_tool(
                            "eval",
                            {
                                "tab": shadow_tab,
                                "expression": (
                                    "(() => {"
                                    " const ta = document.getElementById('shadow-host').shadowRoot.getElementById('shadow-draft-box');"
                                    " ta.value = 'shadow-draft-keep';"
                                    " ta.dispatchEvent(new Event('input', { bubbles: true, composed: true }));"
                                    " return JSON.stringify({ draft: ta.value, token: window.__shadowLoadToken });"
                                    "})()"
                                ),
                            },
                        )[0],
                        "type shadow-draft-keep",
                    )
                )
                if shadow_before.get("draft") != "shadow-draft-keep" or not shadow_before.get("token"):
                    raise CheckFailed(f"failed to prepare open shadow DOM draft: {shadow_before!r}")

                for i in range(3):
                    require_ok(
                        mcp.call_tool("open", {"url": ctx.srv.url(f"/basic?fill={i}"), "new_tab": True})[0],
                        f"open fill tab {i}",
                    )
                require_ok(
                    mcp.call_tool("release", {"keep": "all", "summary": "warning draft check"})[0],
                    "release before warning",
                )

                total_tabs = int(_active_space_snapshot(app.cli_sock_path)["tab_count"])
                if total_tabs < 6:
                    raise CheckFailed(f"expected >= 6 tabs for Warning draft check, got {total_tabs}")
                _poll_until(
                    lambda: _active_loaded(app.cli_sock_path),
                    lambda n: n >= total_tabs,
                    timeout=30.0,
                    interval=0.5,
                    label=f"{total_tabs} loaded tabs before warning",
                )

                cli.call("dev_verify_memory_pressure", {"level": "warning"})
                loaded_after_warning = _poll_until(
                    lambda: _active_loaded(app.cli_sock_path),
                    lambda n: n <= 5 and n < total_tabs,
                    timeout=70.0,
                    interval=1.0,
                    label="Warning sleeps non-draft excess tabs",
                )
                if loaded_after_warning >= total_tabs:
                    raise CheckFailed(f"expected excess non-draft tabs to sleep, still {loaded_after_warning}/{total_tabs}")

                require_ok(
                    mcp.call_tool(
                        "take_over",
                        {"space_id": str(user_space_id), "tab_id": sleep_tab, "reason": "verify draft tab survived warning"},
                    )[0],
                    "take_over to check draft tab",
                )
                draft_after_warning = json.loads(
                    require_ok(
                        mcp.call_tool(
                            "eval",
                            {
                                "tab": sleep_tab,
                                "expression": (
                                    "JSON.stringify({"
                                    "count: document.getElementById('count').textContent, "
                                    "draft: document.getElementById('draft-box').value"
                                    "})"
                                ),
                            },
                        )[0],
                        "eval draft tab after warning",
                    )
                )
                if draft_after_warning.get("draft") != "draft-keep" or draft_after_warning.get("count") != "2":
                    raise CheckFailed(f"draft tab was lost or reloaded under Warning: {draft_after_warning!r}")

                require_ok(
                    mcp.call_tool(
                        "take_over",
                        {"space_id": str(user_space_id), "tab_id": shadow_tab, "reason": "verify shadow draft tab survived warning"},
                    )[0],
                    "take_over to check shadow draft tab",
                )
                shadow_after_warning = json.loads(
                    require_ok(
                        mcp.call_tool(
                            "eval",
                            {
                                "tab": shadow_tab,
                                "expression": (
                                    "JSON.stringify({"
                                    "draft: document.getElementById('shadow-host').shadowRoot.getElementById('shadow-draft-box').value, "
                                    "token: window.__shadowLoadToken"
                                    "})"
                                ),
                            },
                        )[0],
                        "eval shadow draft tab after warning",
                    )
                )
                if (
                    shadow_after_warning.get("draft") != "shadow-draft-keep"
                    or shadow_after_warning.get("token") != shadow_before.get("token")
                ):
                    raise CheckFailed(
                        f"open shadow DOM draft tab was lost or reloaded under Warning: "
                        f"before={shadow_before!r} after={shadow_after_warning!r}"
                    )

                # 3. Explicit wake resets idle clock: suspend background tabs, call
                # `space wake`, release, and verify woken tabs stay loaded across
                # the next 30s idle tick rather than immediately re-unloading.
                require_ok(
                    mcp.call_tool("space", {"action": "suspend", "space": str(user_space_id)})[0],
                    "space suspend",
                )
                _poll_until(
                    lambda: _active_loaded(app.cli_sock_path),
                    lambda n: n < total_tabs,
                    timeout=15.0,
                    interval=0.5,
                    label="tabs suspended before space wake",
                )
                require_ok(
                    mcp.call_tool("space", {"action": "wake", "space": str(user_space_id)})[0],
                    "space wake",
                )
                require_ok(
                    mcp.call_tool("release", {"keep": "all", "summary": "wake idle clock check"})[0],
                    "release after space wake",
                )
                _poll_until(
                    lambda: _active_loaded(app.cli_sock_path),
                    lambda n: n >= total_tabs,
                    timeout=30.0,
                    interval=0.5,
                    label="all tabs loaded after space wake",
                )

                # Legitimate idle-tick window: `app/src/browser/idle.rs` runs its
                # idle look every 30s; wait past one tick to prove woken tabs do
                # not immediately re-unload.
                time.sleep(IDLE_TICK_WAIT_S)
                loaded_after_tick = _active_loaded(app.cli_sock_path)
                if loaded_after_tick < total_tabs:
                    raise CheckFailed(
                        f"woken tabs immediately re-unloaded on next idle tick: {loaded_after_tick}/{total_tabs} loaded"
                    )
            finally:
                _release_quietly(mcp, "tab-freeze-usability done")


def check_agent_security_policy(ctx: VerifyContext) -> None:
    if ctx.live or ctx.app is None:
        raise SkipCheck("requires isolated dev-verify mode")

    class _SecretFixtureHandler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            body = (
                "<!doctype html><html><head><title>Security Fixture</title></head><body>"
                "<p>Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.sig</p>"
                "<p>sk-testsecret1234567890abcd</p>"
                "<input type='file' id='f'/>"
                "</body></html>"
            ).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: Any) -> None:
            return

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _SecretFixtureHandler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    secret_url = f"http://127.0.0.1:{port}/secret-page"

    seed = {
        "settings.json": json.dumps(
            {
                "onboarded": True,
                "agents": True,
                "agent_security_mode": "balanced",
                "agent_blocked_domains": ["blocked-test.example"],
            }
        )
    }

    try:
        with OrbitAppRunner(
            ctx.app.bundle,
            ctx.app.out_dir / "agent-security-policy",
            extra_env={"ORBIT_DEV_VERIFY": "1"},
            keep_scratch=ctx.app.keep_scratch,
            seed_files=seed,
        ) as runner:
            ssh_dir = runner.home / ".ssh"
            ssh_dir.mkdir(parents=True, exist_ok=True)
            id_rsa = ssh_dir / "id_rsa"
            id_rsa.write_text("DUMMY_PRIVATE_KEY", encoding="utf-8")
            sym_link = runner.scratch / "id_rsa_symlink.txt"
            sym_link.symlink_to(id_rsa)

            with runner.mcp_client() as mcp:
                # 3. Blocked domain is refused
                _require_refused(
                    mcp.call_tool("open", {"url": "http://blocked-test.example/"})[0],
                    "open blocked domain",
                )

                # Open local secret fixture page
                tab = parse_tab_id(
                    require_ok(
                        mcp.call_tool("open", {"url": secret_url})[0],
                        "open local secret fixture",
                    )
                )

                # 1. Upload of symlink pointing to ~/.ssh/id_rsa is refused
                _require_refused(
                    mcp.call_tool(
                        "upload",
                        {"tab": tab, "selector": "#f", "files": [str(sym_link)]},
                    )[0],
                    "upload symlink to ~/.ssh/id_rsa",
                )

                # 2. Screenshot to ~/.zshrc is refused
                _require_refused(
                    mcp.call_tool(
                        "screenshot",
                        {"tab": tab, "path": str(runner.home / ".zshrc")},
                    )[0],
                    "screenshot to ~/.zshrc",
                )

                # 4. Read on local fixture page redacts secrets and wraps in nonce boundary
                read_txt = require_ok(
                    mcp.call_tool("read", {"tab": tab})[0],
                    "read secret fixture page",
                )
                if "[REDACTED_SECRET]" not in read_txt:
                    raise CheckFailed(f"Expected [REDACTED_SECRET] in read output: {read_txt!r}")
                if "eyJhbGciOiJIUzI1NiJ9" in read_txt or "sk-testsecret1234567890abcd" in read_txt:
                    raise CheckFailed(f"Secret leaked in read output: {read_txt!r}")
                if "<<<SEDNA_UNTRUSTED_PAGE_DATA_" not in read_txt:
                    raise CheckFailed(f"Missing untrusted data boundary in read output: {read_txt!r}")

            # 5. agent-audit.jsonl contains entries with integer peer_pid and non-empty peer_exe_path
            audit_path = runner.sock_path.parent / "agent-audit.jsonl"
            if not audit_path.exists():
                raise CheckFailed(f"Expected audit log at {audit_path}")
            lines = [ln for ln in audit_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
            if not lines:
                raise CheckFailed(f"Audit log {audit_path} is empty")
            entries = [json.loads(ln) for ln in lines]
            if not any(
                isinstance(e.get("peer_pid"), int)
                and isinstance(e.get("peer_exe_path"), str)
                and bool(e.get("peer_exe_path"))
                for e in entries
            ):
                raise CheckFailed(
                    f"Expected audit entry with integer peer_pid and non-empty peer_exe_path, got: {entries[:3]!r}"
                )
    finally:
        server.shutdown()
        server.server_close()


VerifyCheckFn = Callable[[VerifyContext], None]

# ---------------------------------------------------------------------------
# agent-form-fill: page.fill by label, through the MCP `script` tool
# ---------------------------------------------------------------------------


def check_agent_form_fill(ctx: VerifyContext) -> None:
    url = ctx.srv.url("/form-labels")
    code = f"""
const p = await orbit.open({json.dumps(url)}, {{ new_tab: true }});
try {{
  const fields = {{
    "Username": "ada", "Name": "Ada L", "Email address": "ada@example.test", "Phone number": "912 345",
    "Referral code": "ADA1", "Country": "Portugal", "Plan": "Pro", "I agree": true, "Nickname": "lovelace",
  }};
  const first = await p.fill(fields, {{ submit: "Save profile" }});
  await p.click('tab "More"');
  const second = await p.fill({{ "Nickname": "lovelace" }}, {{ submit: "Save profile" }});
  const third = await p.fill({{ "Phone number": "+351 912 345" }}, {{ submit: "Save profile" }});
  const page = await p.evaluate(() => ({{
    mirror: document.getElementById("mirror").textContent,
    ok: document.getElementById("ok").textContent,
    marks: document.querySelectorAll("[data-orbit-fill]").length,
  }}));
  return {{ first, second, third, page }};
}} finally {{
  await p.close().catch(() => null);
}}
"""
    out = json.loads(ctx.ok("script", {"code": code}, "page.fill by label", metric="form_fill_by_label", timeout=60.0))
    first, second, third, page = out["first"], out["second"], out["third"], out["page"]

    # 1. Every field is found by its label, the one on the Extras tab after
    # opening it; the one no tab is tied to is named, and nothing is submitted.
    want_filled = ["Username", "Name", "Email address", "Phone number", "Referral code", "Country", "Plan", "I agree"]
    if first.get("filled") != want_filled:
        raise CheckFailed(f"fill by label filled {first.get('filled')!r}, want {want_filled!r}")
    missing = first.get("not_filled") or []
    if [m.get("field") for m in missing] != ["Nickname"] or "not visible" not in missing[0].get("why", ""):
        raise CheckFailed(f"hidden field not reported as not visible: {missing!r}")
    if first.get("submitted") is not False or "Did not submit" not in first.get("text", ""):
        raise CheckFailed(f"fill submitted with a field left out: {first!r}")
    if "steps" in first:
        raise CheckFailed("fill kept each step's reply although every step worked")

    # 2. After revealing the field (by a snapshot line), submit; the page's validation error comes back.
    if second.get("submitted") is not True or not any("Phone must start with +" in e for e in second.get("errors") or []):
        raise CheckFailed(f"validation error not reported after submit: {second!r}")

    # 3. Fixing the phone, on the Main tab Extras hid, saves the whole form,
    # with real input events behind it.
    if third.get("errors"):
        raise CheckFailed(f"errors after a valid submit: {third.get('errors')!r}")
    saved = page.get("ok", "")
    if not saved.startswith("Saved "):
        raise CheckFailed(f"form not saved: {page!r}")
    data = json.loads(saved[len("Saved "):])
    want = {
        "username": "ada", "full_name": "Ada L", "email": "ada@example.test", "phone": "+351 912 345",
        "country": "pt", "plan": "pro", "terms": "on", "referral": "ADA1", "nickname": "lovelace",
    }
    if data != want:
        raise CheckFailed(f"saved form {data!r}, want {want!r}")
    if not any("Saved" in s for s in third.get("status") or []):
        raise CheckFailed(f"status message not reported: {third!r}")
    if page.get("mirror") != "mirror:Ada L":
        raise CheckFailed(f"input events did not fire: {page!r}")
    if page.get("marks") != 0:
        raise CheckFailed(f"fill left {page.get('marks')} data-orbit-fill marks in the page")

    _check_form_widgets(ctx)


def _check_form_widgets(ctx: VerifyContext) -> None:
    """Custom controls in one fill, the field list a first snapshot gives, and a Save that asks to confirm."""
    url = ctx.srv.url("/form-widgets")
    code = f"""
const p = await orbit.open({json.dumps(url)}, {{ new_tab: true }});
try {{
  const snap = await p.snapshot();
  const again = await p.snapshot();
  const answered = await p.fill({{ "Alerts": false, "Theme": "Dark", "City": "Lisbon" }}, {{ submit: "Save", dialog: "accept" }});
  const left = await p.fill({{ "Theme": "Sepia" }}, {{ submit: "Save" }});
  await p.dialog(true);
  const after = await p.read();
  const timed = await p.fill({{ "Limit": "60", "From": "22:00" }});
  const fields = await p.evaluate(() => ({{ limit: document.getElementById("limit").value, from: document.getElementById("qfrom").value }}));
  return {{ snap, again, answered, left, after, timed, fields }};
}} finally {{
  await p.close().catch(() => null);
}}
"""
    out = json.loads(ctx.ok("script", {"code": code}, "page.fill on custom controls", metric="form_fill_widgets", timeout=60.0))
    snap, again, answered, left, after = out["snap"], out["again"], out["answered"], out["left"], out["after"]

    # 1. The first snapshot lists the fields as fill names them, once per page.
    for line in ['"Alerts" switch: on', '"Theme" dropdown: "Light" (options: "Light", "Dark", "Sepia")', '"City" autocomplete', 'Buttons: "Save"']:
        if line not in snap:
            raise CheckFailed(f"first snapshot lacks {line!r} in its field list: {snap[-600:]!r}")
    if "Form fields" in again:
        raise CheckFailed("a second snapshot of the same page repeated the field list")

    # 2. One fill sets the switch, the dropdown and the autocomplete, accepts
    # the confirm and reports the status the save shows a moment later.
    if answered.get("filled") != ["Alerts", "Theme", "City"] or answered.get("submitted") is not True:
        raise CheckFailed(f"fill on custom controls: {answered!r}")
    if (answered.get("dialog") or {}).get("accepted") is not True:
        raise CheckFailed(f"confirm not accepted by fill's dialog option: {answered!r}")
    want = 'Saved 1 {"alerts":false,"theme":"dark","city":"Lisbon"}'
    if want not in (answered.get("status") or []):
        raise CheckFailed(f"status after an accepted confirm {answered.get('status')!r}, want {want!r}")

    # 3. Without the option the confirm is reported, not an error, and the
    # read after p.dialog(true) waits for the save it let go on.
    dlg = left.get("dialog") or {}
    if dlg.get("answered") is not False or dlg.get("message") != "Save these settings?" or "p.dialog(true)" not in left.get("text", ""):
        raise CheckFailed(f"open confirm not reported: {left!r}")
    if "Submitted cleanly" in left["text"] or 'dialog: "accept"' in left["text"]:
        raise CheckFailed(f"pending confirmation reported success or encouraged automatic acceptance: {left!r}")
    if 'Saved 2 {"alerts":false,"theme":"sepia","city":"Lisbon"}' not in after:
        raise CheckFailed(f"read after accepting the confirm missed the save: {after[-300:]!r}")

    # 4. A time field in a closed <details> gets its value, and the number
    # field that had focus keeps its own.
    if out["fields"] != {"limit": "60", "from": "22:00"} or out["timed"].get("filled") != ["Limit", "From"]:
        raise CheckFailed(f"time field typed into another field: {out['fields']!r}, {out['timed']!r}")


# ---------------------------------------------------------------------------
# agent-playwright-aliases: the Playwright names models reach for work
# ---------------------------------------------------------------------------


def check_agent_playwright_aliases(ctx: VerifyContext) -> None:
    url = ctx.srv.url("/form-labels")
    code = f"""
const p = await orbit.open({json.dumps(url)}, {{ new_tab: true }});
try {{
  await p.getByLabel("Username").fill("grace");
  await p.locator("input[name=full_name]").fill("Grace H");
  await p.getByPlaceholder("Phone number").fill("+1 555 0100");
  await p.getByLabel("Email address").fill("grace@example.test");
  await p.selectOption('combobox "Country"', "Spain");
  await p.check("css:input[name=terms]");
  await p.check("css:input[name=terms]");
  await p.getByRole("tab", {{ name: "Extras" }}).click();
  await p.getByLabel("Referral code").fill("GH");
  const extrasShown = await p.isVisible("#extras");
  await p.getByRole("tab", {{ name: "Main" }}).click();
  await p.locator("input[name=plan]").nth(1).click();
  await p.getByText("Save profile", {{ exact: true }}).click();
  await p.getByRole("status").waitFor({{ timeout: 5000 }});
  return {{
    extrasShown,
    tabs: await p.getByRole("tab").count(),
    tabNames: await p.locator("[role=tablist]").locator("button").allTextContents(),
    status: await p.textContent("#ok"),
    name: await p.inputValue("input[name=full_name]"),
    terms: await p.locator("input[name=terms]").isChecked(),
    plan: await p.getAttribute("input[name=plan]:checked", "value"),
    hasForm: (await p.content()).includes('id="f"'),
  }};
}} finally {{
  await p.close().catch(() => null);
}}
"""
    out = json.loads(ctx.ok("script", {"code": code}, "Playwright-style calls", timeout=60.0))
    want = {
        "extrasShown": True,
        "tabs": 3,
        "tabNames": ["Main", "Extras", "More"],
        "name": "Grace H",
        "terms": True,
        "plan": "pro",
        "hasForm": True,
    }
    got = {k: out.get(k) for k in want}
    if got != want:
        raise CheckFailed(f"Playwright-style calls answered {got!r}, want {want!r}")
    status = out.get("status") or ""
    if not status.startswith("Saved "):
        raise CheckFailed(f"form not saved through Playwright-style calls: {out!r}")
    data = json.loads(status[len("Saved "):])
    if (data.get("username"), data.get("country"), data.get("referral"), data.get("terms")) != ("grace", "es", "GH", "on"):
        raise CheckFailed(f"saved {data!r}")


# ---------------------------------------------------------------------------
# agent-page-reading: link addresses, late content, Response-like fetch
# ---------------------------------------------------------------------------


def _validate_iframe_reading(out: dict[str, object]) -> None:
    for key, label in (
        ("w1", "IFRAME_L1_READY"),
        ("w2", "IFRAME_L2_READY"),
        ("w3", "IFRAME_REPLACED_READY"),
    ):
        if not out.get(key):
            raise CheckFailed(f"iframe waitForText({label!r}) did not succeed ({key}={out.get(key)!r})")
    iframe_text = str(out.get("iframeText") or "")
    for marker in ("IFRAME_L1_READY", "IFRAME_L2_READY", "IFRAME_REPLACED_READY"):
        if marker not in iframe_text:
            raise CheckFailed(f"read() after iframe replacement missing {marker!r}: {iframe_text!r}")
    if "IFRAME_INITIAL" in iframe_text:
        raise CheckFailed(f"read() after iframe replacement still contains 'IFRAME_INITIAL': {iframe_text!r}")


def check_agent_page_reading(ctx: VerifyContext) -> None:
    code = f"""
const p = await orbit.open({json.dumps(ctx.srv.url("/page2"))}, {{ new_tab: true }});
try {{
  const snap = await p.snapshot();
  await p.goto({json.dumps(ctx.srv.url("/late-price"))});
  const text = await p.read();
  const r = await p.fetch({json.dumps(ctx.srv.url("/api/items?page=1"))});
  const body = await r.json();
  const raw = await r.text();
  const asString = r.text.slice(0, 1) + `${{r.text}}`.slice(0, 1) + r.text.length;
  await p.goto({json.dumps(ctx.srv.url("/watch-iframe"))});
  const w1 = await p.waitForText("IFRAME_L1_READY", 3000);
  const w2 = await p.waitForText("IFRAME_L2_READY", 3000);
  await p.click("css:#replace-iframe");
  const w3 = await p.waitForText("IFRAME_REPLACED_READY", 3000);
  const iframeText = await p.read();
  return {{
    snap,
    text,
    items: Array.isArray(body.items) ? body.items.length : -1,
    raw: raw.slice(0, 1),
    summary: typeof r.summary,
    asString,
    rawLen: raw.length,
    w1: Boolean(w1?.happened),
    w2: Boolean(w2?.happened),
    w3: Boolean(w3?.happened),
    iframeText,
  }};
}} finally {{
  await p.close().catch(() => null);
}}
"""
    out = json.loads(ctx.ok("script", {"code": code}, "page reading", timeout=60.0))
    if "url=/basic" not in out.get("snap", ""):
        raise CheckFailed(f"snapshot does not show where the link goes: {out.get('snap')!r}")
    text = out.get("text", "")
    if "Price: $42.50" not in text or "Loading price" in text:
        raise CheckFailed(f"read() answered before the page filled in: {text!r}")
    if out.get("asString") != "{{" + str(out.get("rawLen")):
        raise CheckFailed(f"r.text does not also read as the body string: {out!r}")
    if out.get("items", -1) <= 0 or out.get("raw") != "{" or out.get("summary") != "string":
        raise CheckFailed(f"fetch reply is not Response-like: {out!r}")
    _validate_iframe_reading(out)
    _check_frame_reading(ctx)


def _check_frame_reading(ctx: VerifyContext) -> None:
    """A frame's text, a click by the text it shows, a "Searching…" line, setTimeout."""
    code = f"""
const p = await orbit.open({json.dumps(ctx.srv.url("/framed"))}, {{ new_tab: true }});
try {{
  const w0 = Date.now();
  await p.waitForText("T-77", 5000);
  const waited = Date.now() - w0;
  const before = await p.read();
  const how = await p.click("T-77");
  const opened = await p.read();
  await p.click("Search tickets");
  const searched = await p.read();
  const t0 = Date.now();
  await new Promise((r) => setTimeout(r, 50));
  const slept = Date.now() - t0;
  let asked = "";
  p.once("dialog", async (d) => {{ asked = d.message(); await d.accept(); }});
  const del = await p.click("Delete draft");
  const deleted = await p.read();
  return {{ waited, before, how, opened, searched, slept, asked, answered: del.dialog && del.dialog.answered, deleted }};
}} finally {{
  await p.close().catch(() => null);
}}
"""
    out = json.loads(ctx.ok("script", {"code": code}, "frame reading", timeout=60.0))
    if out.get("waited", 0) > 2000:
        raise CheckFailed(f"waitForText did not see the frame's text: waited {out.get('waited')} ms")
    before = out.get("before", "")
    if "[frame: Tickets]" not in before or "T-77 · Lost parcel" not in before or "RF-1234" in before:
        raise CheckFailed(f"read() does not show the frame's text as the user sees it: {before!r}")
    if "RF-1234" not in out.get("opened", ""):
        raise CheckFailed(f"click by text did not open the folded ticket in the frame: {out.get('how')!r} {out.get('opened')!r}")
    searched = out.get("searched", "")
    if "3 results" not in searched or "Searching…" in searched:
        raise CheckFailed(f"read() answered while the frame was still searching: {searched!r}")
    if out.get("slept", 0) < 45:
        raise CheckFailed(f"setTimeout did not wait: {out!r}")
    if out.get("asked") != "Delete the draft?" or not out.get("answered") or "Draft deleted" not in out.get("deleted", ""):
        raise CheckFailed(f"page.on('dialog') did not answer the confirm the click opened: {out!r}")


# ---------------------------------------------------------------------------
# agent-open-reuse: `open` answers with the tab already at an address
# ---------------------------------------------------------------------------


def check_agent_open_reuse(ctx: VerifyContext) -> None:
    url = ctx.srv.url(f"/page2?reuse={os.getpid()}")
    opened: list[str] = []
    try:
        res, _, _ = ctx.mcp.call_tool("open", {"url": url})
        first = parse_tab_id(require_ok(res, "open"))
        opened.append(first)

        res, _, _ = ctx.mcp.call_tool("open", {"url": url, "then_read": True})
        text = require_ok(res, "open the same address")
        again = parse_tab_id(text)
        if again != first or "Already open" not in text:
            raise CheckFailed(f"second open made {again} instead of answering with {first}: {text!r}")
        if "You reached Page 2." not in text:
            raise CheckFailed(f"then_read did not attach the page's text: {text!r}")
        if "To click or type in" not in text or "url=/basic" not in text:
            raise CheckFailed(f"then_read did not list what can be acted on: {text!r}")

        res, _, _ = ctx.mcp.call_tool("open", {"url": url, "new_tab": True})
        dup = parse_tab_id(require_ok(res, "open with new_tab"))
        opened.append(dup)
        if dup == first:
            raise CheckFailed("new_tab: true answered with the existing tab")

        res, _, _ = ctx.mcp.call_tool("open", {"url": url + "&other=1"})
        other = parse_tab_id(require_ok(res, "open another address"))
        opened.append(other)
        if other in (first, dup):
            raise CheckFailed("a different address reused a tab")

        found = ctx.ok("script", {"code": f"return (await orbit.open({json.dumps(url)})).id;"}, "script open reuses")
        if found.strip().strip('"') not in (first, dup):
            raise CheckFailed(f"orbit.open in a script opened {found} instead of reusing {first}")
    finally:
        for tab in opened:
            _close_tab_quietly(ctx.mcp, tab)


# ---------------------------------------------------------------------------
# agent-page-structure: describe(), collections(), changes(), click({ changes })
# ---------------------------------------------------------------------------


def _validate_page_structure(out: dict[str, object]) -> None:
    snap = str(out.get("snap") or "")
    for needle in ("Confirm booking", "(disabled)", "SKU", "Next"):
        if needle not in snap:
            raise CheckFailed(f"first snapshot() missing {needle!r}: {snap!r}")
    if "name@example.com" not in snap and "Email" not in snap:
        raise CheckFailed(f"first snapshot() missing Email field hint: {snap!r}")

    desc = out.get("desc")
    if not isinstance(desc, dict):
        raise CheckFailed(f"describe() did not return an object: {desc!r}")
    for key in ("headings", "jsonLdTypes", "forms", "collections", "actions"):
        if key not in desc:
            raise CheckFailed(f"describe() missing key {key!r}: {desc!r}")
    if "page" in desc:
        raise CheckFailed(f"describe() must not guess a heuristic 'page' field: {desc!r}")
    headings = [str(h) for h in (desc.get("headings") or [])] if isinstance(desc.get("headings"), list) else []
    if not any("Studio Booking" in h for h in headings):
        raise CheckFailed(f"describe().headings missing 'Studio Booking': {headings!r}")
    ld_types = [str(t) for t in (desc.get("jsonLdTypes") or [])] if isinstance(desc.get("jsonLdTypes"), list) else []
    if "ItemList" not in ld_types and "Product" not in ld_types:
        raise CheckFailed(f"describe().jsonLdTypes missing ItemList/Product: {ld_types!r}")
    actions = desc.get("actions") if isinstance(desc.get("actions"), list) else []
    confirm_action = next(
        (a for a in actions if isinstance(a, dict) and "Confirm booking" in str(a.get("name") or "")),
        None,
    )
    if confirm_action is None or confirm_action.get("enabled") is not False:
        raise CheckFailed(f"describe().actions expected disabled 'Confirm booking': {actions!r}")

    cols = out.get("cols")
    if not isinstance(cols, dict):
        raise CheckFailed(f"collections() did not return an object: {cols!r}")
    tables = cols.get("tables") if isinstance(cols.get("tables"), list) else []
    if not tables or not isinstance(tables[0], dict):
        raise CheckFailed(f"collections().tables is empty: {cols!r}")
    first_table = tables[0]
    if first_table.get("headers") != ["SKU", "Name", "Stock"]:
        raise CheckFailed(f"collections().tables[0].headers unexpected: {first_table!r}")
    rows = first_table.get("rows")
    if not isinstance(rows, list) or len(rows) != 3:
        raise CheckFailed(f"collections().tables[0].rows expected 3 rows: {first_table!r}")
    pagination = cols.get("pagination")
    if not isinstance(pagination, dict):
        raise CheckFailed(f"collections().pagination missing: {cols!r}")
    if pagination.get("nextText") != "Next" or "/agent-structure?page=2" not in str(pagination.get("nextHref") or ""):
        raise CheckFailed(f"collections().pagination unexpected: {pagination!r}")
    json_ld = cols.get("jsonLd")
    if not isinstance(json_ld, list) or not json_ld:
        raise CheckFailed(f"collections().jsonLd is empty: {cols!r}")

    load_changes = out.get("loadChanges")
    if not isinstance(load_changes, dict) or not load_changes.get("changed"):
        raise CheckFailed(f"click('Load slots', {{ changes: true }}) missing changed delta: {load_changes!r}")
    appeared = [str(b) for b in (load_changes.get("appeared_buttons") or [])] if isinstance(load_changes.get("appeared_buttons"), list) else []
    for slot in ("09:00", "14:00"):
        if not any(slot in b for b in appeared):
            raise CheckFailed(f"loadChanges.appeared_buttons missing {slot!r}: {load_changes!r}")
    load_alerts = load_changes.get("alerts")
    if not isinstance(load_alerts, list) or not load_alerts:
        raise CheckFailed(f"loadChanges.alerts is empty: {load_changes!r}")

    slot_changes = out.get("slotChanges")
    if not isinstance(slot_changes, dict) or not slot_changes.get("changed"):
        raise CheckFailed(f"p.changes() after clicking slot missing changed delta: {slot_changes!r}")
    enabled = [str(b) for b in (slot_changes.get("enabled") or [])] if isinstance(slot_changes.get("enabled"), list) else []
    if not any("Confirm booking" in b for b in enabled):
        raise CheckFailed(f"slotChanges.enabled missing 'Confirm booking': {slot_changes!r}")

    invalid_changes = out.get("invalidChanges")
    if not isinstance(invalid_changes, dict) or not invalid_changes.get("changed"):
        raise CheckFailed(f"p.changes() after invalid submit missing changed delta: {invalid_changes!r}")
    errors = invalid_changes.get("errors")
    if not isinstance(errors, list) or not errors:
        raise CheckFailed(f"invalidChanges.errors is empty: {invalid_changes!r}")

    fixed_changes = out.get("fixedChanges")
    if not isinstance(fixed_changes, dict) or not fixed_changes.get("changed"):
        raise CheckFailed(f"p.changes() after valid submit missing changed delta: {fixed_changes!r}")
    cleared = fixed_changes.get("cleared_errors")
    if not isinstance(cleared, list) or not cleared:
        raise CheckFailed(f"fixedChanges.cleared_errors is empty: {fixed_changes!r}")
    fixed_alerts = [str(a) for a in (fixed_changes.get("alerts") or [])] if isinstance(fixed_changes.get("alerts"), list) else []
    if not any("confirmed" in a.lower() for a in fixed_alerts):
        raise CheckFailed(f"fixedChanges.alerts missing confirmation message: {fixed_changes!r}")


def check_agent_page_structure(ctx: VerifyContext) -> None:
    url = ctx.srv.url("/agent-structure")
    code = f"""
const p = await orbit.open({json.dumps(url)}, {{ new_tab: true }});
try {{
  const snap = await p.snapshot({{ scope: "full" }});
  const desc = await p.describe();
  const cols = await p.collections();
  const loadRes = await p.click('button "Load slots"', {{ changes: true }});
  await p.click('button "09:00"');
  const slotChanges = await p.changes();
  await p.fill("Email", "ada@example.com");
  await p.fill("Phone", "123");
  await p.click('button "Confirm booking"');
  const invalidChanges = await p.changes();
  await p.fill("Phone", "+15551234567");
  await p.click('button "Confirm booking"');
  const fixedChanges = await p.changes();
  return {{
    snap,
    desc,
    cols,
    loadChanges: loadRes && loadRes.changes,
    slotChanges,
    invalidChanges,
    fixedChanges,
  }};
}} finally {{
  await p.close().catch(() => null);
}}
"""
    res = subprocess.run(
        [str(ctx.cli_bin), "run", "--json", "-e", code],
        env=ctx.cli_env,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    if res.returncode != 0:
        raise CheckFailed(f"`sedna run` agent-page-structure failed: {res.stderr.strip() or res.stdout.strip()}")
    payload = json.loads(res.stdout)
    out = payload.get("value", payload)
    if not isinstance(out, dict):
        raise CheckFailed(f"agent-page-structure returned non-object payload: {out!r}")
    _validate_page_structure(out)


CHECKS: list[tuple[str, VerifyCheckFn]] = [
    ("tools-and-core", check_tools_and_core),
    ("osr-screenshot", check_osr_screenshot),
    ("dom-edge-safety", check_dom_edge_safety),
    ("files-net-cdp", check_files_net_cdp),
    ("script-sessions", check_script_sessions),
    ("quiet-space-handoff", check_quiet_space_handoff),
    ("isolation-guardrails", check_isolation_guardrails),
    ("agent-tx-hybrid-batch", check_agent_tx_hybrid_batch),
    ("agent-trusted-click-pipeline", check_agent_trusted_click_pipeline),
    ("agent-push-wait-and-fastpath", check_agent_push_wait_and_fastpath),
    ("agent-phase-b-turbo-skills-webmcp", check_agent_phase_b_turbo_skills_webmcp),
    ("agent-security-policy", check_agent_security_policy),
    ("agent-form-fill", check_agent_form_fill),
    ("agent-playwright-aliases", check_agent_playwright_aliases),
    ("agent-page-reading", check_agent_page_reading),
    ("agent-page-structure", check_agent_page_structure),
    ("agent-open-reuse", check_agent_open_reuse),
    ("tab-freeze-usability", check_tab_freeze_usability),
]

LEAK_CHECKS: list[tuple[str, VerifyCheckFn]] = [
    ("cycle-leak-probe", check_cycle_leak_probe),
]

# Minutes-long: they wait out Sedna's own idle timers.
SLEEP_CHECKS: list[tuple[str, VerifyCheckFn]] = [
    ("tab-sleep-policy", check_tab_sleep_policy),
    ("space-sleep-policy", check_space_sleep_policy),
]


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
        lines.append(f"{key:<22} {m['runs']:>5} {m['p50_ms']:>8.2f}ms {m['p95_ms']:>8.2f}ms {payload:>10}")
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
    checks: list[tuple[str, VerifyCheckFn]],
    skip: set[str],
    verbose: bool,
) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    for name, fn in checks:
        if name in skip:
            results.append({"name": name, "status": SKIPPED, "elapsed_ms": 0.0, "detail": "skipped by --skip"})
            print(f"[{SKIPPED:<5}] {name:<32}     0.0ms  skipped by --skip")
            continue

        t0 = time.perf_counter()
        detail = ""
        try:
            fn(ctx)
            elapsed = (time.perf_counter() - t0) * 1000.0
            status = OK
        except SkipCheck as exc:
            elapsed = (time.perf_counter() - t0) * 1000.0
            detail, status = str(exc), SKIPPED
        except Exception as exc:
            elapsed = (time.perf_counter() - t0) * 1000.0
            detail = str(exc).splitlines()[0] if str(exc) else exc.__class__.__name__
            status = FAILED
            if verbose:
                traceback.print_exc()

        results.append({"name": name, "status": status, "elapsed_ms": round(elapsed, 2), "detail": detail})
        print(f"[{status:<5}] {name:<32} {elapsed:7.1f}ms  {detail}")
    return results


def _run_with_mcp(
    mcp: McpClient,
    srv: FixtureServer,
    cli: CliClient | None,
    app: OrbitAppRunner | None,
    cli_bin: pathlib.Path,
    live: bool,
    root_pid: int | None,
    checks: list[tuple[str, VerifyCheckFn]],
    args: argparse.Namespace,
) -> tuple[list[dict[str, Any]], dict[str, Any], dict[str, Any]]:
    mcp.initialize(client_name="orbit-verify-live" if live else "orbit-verify")
    ctx = VerifyContext(
        mcp=mcp,
        srv=srv,
        cli=cli,
        app=app,
        cli_bin=cli_bin,
        live=live,
        max_rss_growth_mb=float(getattr(args, "max_rss_growth_mb", 150.0)),
        root_pid=root_pid,
    )
    skip = set(getattr(args, "skip", None) or [])
    verbose = bool(getattr(args, "verbose", False))
    try:
        results = _run_selected_checks(ctx, checks, skip, verbose)
    finally:
        try:
            mcp.call_tool("release", {"summary": "orbit verify", "close": True})
        except Exception as exc:
            _log_cleanup_error("release verify session", exc)
    metrics_summary = {k: summarize_samples(v, ctx.metric_bytes.get(k)) for k, v in ctx.metrics.items()}
    return results, metrics_summary, ctx.resources


def run_verify(args: argparse.Namespace) -> int:
    all_checks = CHECKS + LEAK_CHECKS + SLEEP_CHECKS
    if getattr(args, "list", False):
        leak_names = {n for n, _ in LEAK_CHECKS}
        sleep_names = {n for n, _ in SLEEP_CHECKS}
        for name, _ in all_checks:
            suffix = " (leak)" if name in leak_names else (" (sleep)" if name in sleep_names else "")
            print(f"{name}{suffix}")
        return 0

    only = set(getattr(args, "only", None) or [])
    skip = set(getattr(args, "skip", None) or [])
    unknown = (only | skip) - {name for name, _ in all_checks}
    if unknown:
        print(f"Unknown check(s): {', '.join(sorted(unknown))} (see --list)", file=sys.stderr)
        return 2
    if only:
        checks = [(name, fn) for name, fn in all_checks if name in only]
    else:
        checks = list(CHECKS)
        if getattr(args, "leak", False):
            checks.extend(LEAK_CHECKS)
        if getattr(args, "sleep", False):
            checks.extend(SLEEP_CHECKS)
    if not any(name not in skip for name, _ in checks):
        print("No checks selected after --only/--skip (see --list)", file=sys.stderr)
        return 2

    live = bool(getattr(args, "live", False))
    if not live and screen_is_locked():
        print("Screen is locked; GPUI/CEF cannot draw frames. Unlock screen and retry.", file=sys.stderr)
        return 2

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
                            results, metrics_summary, resources_summary = _run_with_mcp(
                                mcp, srv, live_cli, None, cli_bin, True, root_pid, checks, args
                            )
                    finally:
                        if live_cli is not None:
                            try:
                                live_cli.close()
                            except Exception as exc:
                                _log_cleanup_error("live_cli.close()", exc)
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
                                raise HarnessError("Orbit did not enable dev_verify_* methods on cli.sock (ORBIT_DEV_VERIFY=1 required)")
                            state = cli.call("dev_verify_state", {})
                            root_pid = state.get("pid") if isinstance(state, dict) else (app.proc.pid if app.proc else None)
                            with app.mcp_client() as mcp:
                                results, metrics_summary, resources_summary = _run_with_mcp(
                                    mcp, srv, cli, app, app.cli, False, root_pid, checks, args
                                )
        except HarnessError as exc:
            print(f"HARNESS ERROR: {exc}", file=sys.stderr)
            return 2

        counts = {s: sum(1 for r in results if r["status"] == s) for s in (OK, FAILED, SKIPPED)}
        if counts[OK] + counts[FAILED] == 0:
            print("No checks ran. Review the skip reasons or run without --live.", file=sys.stderr)
        had_failure = counts[FAILED] > 0 or counts[OK] == 0
    finally:
        if out_dir is not None and not bool(getattr(args, "keep_scratch", False)) and not had_failure:
            shutil.rmtree(out_dir, ignore_errors=True)
            cleaned_up = True

    print(_format_perf_table(metrics_summary, resources_summary))
    log_note = " (live)" if live else (" (logs cleaned up)" if cleaned_up else (f" (logs: {out_dir})" if out_dir else ""))
    print(f"\nVerify summary: ok={counts[OK]} FAIL={counts[FAILED]} skip={counts[SKIPPED]}{log_note}")

    report = {
        "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "live": live,
        "summary": counts,
        "checks": results,
        "metrics": metrics_summary,
        "resources": resources_summary,
    }

    # Read the prior run before --out can replace it.
    compare_ok = True
    if getattr(args, "compare", None):
        baseline = json.loads(pathlib.Path(args.compare).read_text(encoding="utf-8"))
        reg_pct = float(getattr(args, "regression_pct", 20.0))
        compare_ok, rows = compare_benchmarks(baseline, report, regression_pct=reg_pct)
        print("\nComparison vs baseline:")
        print(format_compare_table(rows, reg_pct))

    if getattr(args, "out", None):
        out_path = pathlib.Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Report written to {out_path}")

    return 1 if (had_failure or not compare_ok) else 0
