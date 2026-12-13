"""MCP client, Orbit app runner, and snapshot/tab parsing utilities."""

from __future__ import annotations

import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any, BinaryIO

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from _harness_common import (  # noqa: E402
    PROXY_ENV_VARS,
    clean_proxy_env,
    end_process_group,
    isolated_home_env,
    new_session_kwargs,
    poll_until,
    support_dir_for,
)

ROOT = SCRIPTS_DIR.parent
if sys.platform == "darwin":
    SUPPORT_DIR = pathlib.Path("Library/Application Support/Sedna")
elif sys.platform == "win32":
    SUPPORT_DIR = pathlib.Path("AppData/Local/Sedna")
else:
    SUPPORT_DIR = pathlib.Path(".local/share/sedna")
DEFAULT_BUNDLE = ROOT / "target/bundle/orbit-browser.app"

_TAB_ID_RE = re.compile(r"\b((?:w\d+-)?t\d+)\b")
_PROXY_ENV_VARS = PROXY_ENV_VARS
_end_process_group = end_process_group


class CheckFailed(Exception):
    """Raised when an E2E check fails an assertion."""


class HarnessError(Exception):
    """Raised on startup or infrastructure failure (exit code 2)."""


class McpClient:
    """Persistent newline-delimited JSON-RPC 2.0 client for `orbit mcp`."""

    def __init__(self, cmd: list[str], env: dict[str, str] | None = None) -> None:
        self._cmd = cmd
        self._env = env
        self._proc: subprocess.Popen[bytes] | None = None
        self._next_id = 1
        self._lock = threading.Lock()
        self._pending: dict[int, tuple[threading.Event, list[Any]]] = {}
        self._reader_thread: threading.Thread | None = None
        self._stderr_thread: threading.Thread | None = None
        self._closed = False
        self._stderr_chunks: list[bytes] = []

    def start(self) -> "McpClient":
        try:
            self._proc = subprocess.Popen(
                self._cmd,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=self._env,
            )
            self._reader_thread = threading.Thread(target=self._read_loop, daemon=True)
            self._stderr_thread = threading.Thread(target=self._drain_stderr, daemon=True)
            self._reader_thread.start()
            self._stderr_thread.start()
        except Exception:
            self.close()
            raise
        return self

    def _drain_stderr(self) -> None:
        proc = self._proc
        if proc is None or proc.stderr is None:
            return
        try:
            while True:
                chunk = proc.stderr.read(4096)
                if not chunk:
                    break
                self._stderr_chunks.append(chunk)
        except (ValueError, OSError):
            pass

    def _read_loop(self) -> None:
        proc = self._proc
        if proc is None or proc.stdout is None:
            return
        try:
            for raw_line in proc.stdout:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line.decode("utf-8"))
                except Exception:
                    continue
                msg_id = msg.get("id")
                if msg_id is None:
                    continue
                with self._lock:
                    entry = self._pending.pop(msg_id, None)
                if entry is not None:
                    ev, box = entry
                    box.append((msg, len(line)))
                    ev.set()
        except (ValueError, OSError):
            pass
        finally:
            # Wake any remaining waiters if stdout closed early.
            with self._lock:
                self._closed = True
                for ev, _ in self._pending.values():
                    ev.set()
                self._pending.clear()

    def request(
        self,
        method: str,
        params: dict[str, Any] | None = None,
        timeout: float = 30.0,
    ) -> tuple[dict[str, Any], float, int]:
        if self._proc is None or self._proc.stdin is None:
            raise HarnessError("McpClient not started")
        t0 = time.perf_counter()
        with self._lock:
            if self._closed:
                raise HarnessError(f"McpClient already closed (stderr: {self.stderr_text()})")
            req_id = self._next_id
            self._next_id += 1
            ev = threading.Event()
            box: list[Any] = []
            self._pending[req_id] = (ev, box)

            payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
            if params is not None:
                payload["params"] = params
            wire = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")

            try:
                self._proc.stdin.write(wire)
                self._proc.stdin.flush()
            except OSError as exc:
                self._pending.pop(req_id, None)
                raise HarnessError(f"Failed writing to MCP stdin: {exc}") from exc

        if not ev.wait(timeout=timeout):
            with self._lock:
                self._pending.pop(req_id, None)
            raise TimeoutError(f"MCP request {method} timed out after {timeout}s")
        elapsed_ms = (time.perf_counter() - t0) * 1000.0

        if not box:
            raise HarnessError(f"MCP server exited before answering {method}: {self.stderr_text()}")
        msg, raw_bytes = box[0]
        return msg, elapsed_ms, raw_bytes

    def initialize(self, client_name: str = "orbit-harness", timeout: float = 15.0) -> dict[str, Any]:
        msg, _, _ = self.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": client_name, "version": "0.1.0"},
            },
            timeout=timeout,
        )
        if "error" in msg:
            raise HarnessError(f"MCP initialize error: {msg['error']}")
        return msg["result"]

    def list_tools(self, timeout: float = 15.0) -> list[dict[str, Any]]:
        msg, _, _ = self.request("tools/list", {}, timeout=timeout)
        if "error" in msg:
            raise HarnessError(f"MCP tools/list error: {msg['error']}")
        return msg["result"]["tools"]

    def call_tool(
        self,
        name: str,
        arguments: dict[str, Any] | None = None,
        timeout: float = 30.0,
    ) -> tuple[dict[str, Any], float, int]:
        msg, elapsed_ms, raw_bytes = self.request(
            "tools/call",
            {"name": name, "arguments": arguments or {}},
            timeout=timeout,
        )
        if "error" in msg:
            return {"isError": True, "rpcError": msg["error"], "content": []}, elapsed_ms, raw_bytes
        return msg["result"], elapsed_ms, raw_bytes

    def stderr_text(self) -> str:
        return b"".join(self._stderr_chunks).decode("utf-8", errors="replace").strip()

    def close(self) -> None:
        proc = self._proc
        if proc is None:
            self._closed = True
            return
        try:
            if proc.stdin and not proc.stdin.closed:
                proc.stdin.close()
        except OSError:
            pass
        try:
            proc.wait(timeout=3.0)
        except subprocess.TimeoutExpired:
            proc.kill()
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                pass
        # Join reader and stderr threads BEFORE closing pipes to avoid
        # `ValueError: read of closed file` tracebacks on background threads.
        current = threading.current_thread()
        for thread in (self._reader_thread, self._stderr_thread):
            if thread is not None and thread is not current:
                thread.join(timeout=2.0)
        self._reader_thread = None
        self._stderr_thread = None
        for stream in (proc.stdout, proc.stderr):
            try:
                if stream and not stream.closed:
                    stream.close()
            except OSError:
                pass
        self._proc = None
        with self._lock:
            self._closed = True

    def __enter__(self) -> "McpClient":
        return self.start()

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


def result_text(res: dict[str, Any]) -> str:
    parts = []
    for item in res.get("content", []):
        if item.get("type") == "text":
            parts.append(item.get("text", ""))
    return "\n".join(parts)


def result_image_b64(res: dict[str, Any]) -> tuple[str | None, str | None]:
    for item in res.get("content", []):
        if item.get("type") == "image":
            return item.get("data"), item.get("mimeType")
    return None, None


def require_ok(res: dict[str, Any], label: str) -> str:
    if res.get("isError"):
        raise CheckFailed(f"{label} returned error: {result_text(res) or res.get('rpcError')}")
    return result_text(res)


def find_ref(snapshot_text: str, needle: str, role: str | None = None) -> str:
    """Find `ref=eN` in Orbit snapshot text matching `needle` (and optional role)."""
    for line in snapshot_text.splitlines():
        if needle not in line:
            continue
        if role is not None and f"- {role} " not in line and f"{role} " not in line:
            continue
        m = re.search(r"\bref=(e\d+)\b", line)
        if m:
            return m.group(1)
    raise CheckFailed(f"Ref not found for {needle!r} (role={role!r}) in snapshot:\n{snapshot_text[:800]}")


def parse_tab_id(open_text: str) -> str:
    """Extract tab id (e.g. `t1` or `w1-t1`) from `open` tool text output."""
    m = _TAB_ID_RE.search(open_text)
    if not m:
        raise CheckFailed(f"Could not parse tab id from open output: {open_text!r}")
    return m.group(1)


def ensure_tab(mcp: McpClient, url: str) -> str:
    """Ensure an agent tab exists and is navigated to `url`, returning its tab id.

    Makes every E2E check self-contained when run via `--only <check>`.
    """
    tabs_res, _, _ = mcp.call_tool("tabs")
    if not tabs_res.get("isError"):
        tabs_txt = result_text(tabs_res)
        m = _TAB_ID_RE.search(tabs_txt)
        if m:
            tab_id = m.group(1)
            nav_res, _, _ = mcp.call_tool("navigate", {"tab": tab_id, "url": url})
            require_ok(nav_res, f"navigate {url}")
            return tab_id
    open_res, _, _ = mcp.call_tool("open", {"url": url})
    open_txt = require_ok(open_res, f"open {url}")
    return parse_tab_id(open_txt)


class OrbitAppRunner:
    """Manages an isolated throwaway-HOME Orbit Browser process for agent testing."""

    def __init__(
        self,
        bundle: pathlib.Path,
        out_dir: pathlib.Path,
        extra_env: dict[str, str] | None = None,
        keep_scratch: bool = False,
        seed_files: dict[str, str] | None = None,
    ) -> None:
        self.bundle = bundle.resolve()
        exe_name = "orbit-browser.exe" if sys.platform == "win32" else "orbit-browser"
        cli_name = "sedna.exe" if sys.platform == "win32" else "sedna"
        if self.bundle.is_file() or self.bundle.name == exe_name:
            base_dir = self.bundle.parent
            self.executable = self.bundle
        elif (self.bundle / "Contents/MacOS" / exe_name).exists():
            base_dir = self.bundle / "Contents/MacOS"
            self.executable = base_dir / exe_name
        else:
            base_dir = self.bundle
            self.executable = base_dir / exe_name
        self.cli = base_dir / cli_name
        if not self.cli.exists():
            fallback = ROOT / "target/debug" / cli_name
            if fallback.exists():
                self.cli = fallback
        if not self.executable.exists():
            raise HarnessError(f"Orbit executable not found at {self.executable}. Run `just bundle` first.")
        if not self.cli.exists():
            raise HarnessError(f"Orbit CLI not found at {self.cli}. Run `just bundle` first.")

        self.out_dir = out_dir
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.keep_scratch = keep_scratch
        # CRITICAL on macOS: realpath avoids /tmp -> /private/tmp symlink rejection in socket.rs!
        self.scratch = pathlib.Path(os.path.realpath(tempfile.mkdtemp(prefix="orbit-ag-")))
        self.sock_dir = self.scratch / "s"
        self.sock_dir.mkdir(mode=0o700)
        os.chmod(self.sock_dir, 0o700)
        self.sock_path = self.sock_dir / "a.sock"
        self.cli_sock_path = self.sock_dir / "cli.sock"
        for label, path in (("Agent socket", self.sock_path), ("CLI socket", self.cli_sock_path)):
            if len(str(path).encode("utf-8")) > 103:
                if not self.keep_scratch:
                    shutil.rmtree(self.scratch, ignore_errors=True)
                raise HarnessError(f"{label} path too long (>103 bytes): {path}")

        self.home = self.scratch / "h"
        self.profile = self.home / support_dir_for(self.executable, SUPPORT_DIR)
        self.profile.mkdir(parents=True, exist_ok=True)
        (self.profile / "settings.json").write_text(
            json.dumps({"onboarded": True, "agents": True, "agent_security_mode": "unrestricted"}),
            encoding="utf-8",
        )
        if seed_files:
            for rel_name, content in seed_files.items():
                dest = self.profile / rel_name
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_text(content, encoding="utf-8")
        self.downloads = self.scratch / "Downloads"
        self.downloads.mkdir()

        base_env = clean_proxy_env()
        self.env = dict(
            base_env,
            **isolated_home_env(self.home),
            ORBIT_DEV_BACKGROUND="1",
            ORBIT_DEV_AGENT_SOCKET=str(self.sock_path),
            ORBIT_DEV_CLI_SOCKET=str(self.cli_sock_path),
            ORBIT_DOWNLOAD_DIR=str(self.downloads),
            GPUI_CEF_LOG=str(self.out_dir / "cef.log"),
            RUST_LOG=os.environ.get("RUST_LOG", "info"),
            RUST_BACKTRACE="1",
        )
        if extra_env:
            self.env.update(extra_env)

        self.log_file: BinaryIO | None = None
        self.proc: subprocess.Popen[bytes] | None = None

    def start(self, timeout: float = 45.0) -> "OrbitAppRunner":
        try:
            self.log_file = open(self.out_dir / "app.log", "wb")
            self.proc = subprocess.Popen(
                [str(self.executable), "--no-proxy-server"],
                env=self.env,
                stdout=self.log_file,
                stderr=subprocess.STDOUT,
                **new_session_kwargs(),
            )

            def _check_ready() -> bool:
                assert self.proc is not None
                if self.proc.poll() is not None:
                    raise HarnessError(
                        f"Orbit exited prematurely with code {self.proc.returncode}. See {self.out_dir / 'app.log'}"
                    )
                if sys.platform == "win32":
                    log_path = self.out_dir / "app.log"
                    if not log_path.exists():
                        return False
                    return "agents: listening at " in log_path.read_text(
                        encoding="utf-8", errors="replace"
                    )
                return self.sock_path.exists()

            poll_until(
                _check_ready,
                bool,
                timeout=timeout,
                interval=0.05,
                label=f"agent socket {self.sock_path} (see {self.out_dir / 'app.log'})",
                error_cls=HarnessError,
            )
            return self
        except BaseException:
            self.stop()
            raise

    def cli_env(self) -> dict[str, str]:
        return dict(
            clean_proxy_env(),
            **isolated_home_env(self.home),
            ORBIT_DEV_AGENT_SOCKET=str(self.sock_path),
            ORBIT_DEV_CLI_SOCKET=str(self.cli_sock_path),
        )

    def mcp_client(self) -> McpClient:
        return McpClient([str(self.cli), "mcp"], env=self.cli_env())

    def stop(self) -> None:
        end_process_group(self.proc)
        self.proc = None
        if self.log_file is not None:
            if not self.log_file.closed:
                self.log_file.close()
            self.log_file = None
        if not self.keep_scratch:
            shutil.rmtree(self.scratch, ignore_errors=True)

    def __enter__(self) -> "OrbitAppRunner":
        return self.start()

    def __exit__(self, exc_type, exc, tb) -> None:
        self.stop()
