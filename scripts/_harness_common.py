"""Shared infrastructure helpers for Orbit Python harnesses and evals.

Standard library only. Consolidates proxy env stripping, process-group
termination, bounded polling, and macOS screen-lock detection per
`.agents/rules/testing-and-harness.md` §3.
"""

from __future__ import annotations

import os
import signal
import subprocess
import sys
import time
from typing import Any, Callable, Mapping, TypeVar

T = TypeVar("T")

PROXY_ENV_VARS: tuple[str, ...] = (
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
)


def clean_proxy_env(env: Mapping[str, str] | None = None) -> dict[str, str]:
    """Return a copy of `env` (default `os.environ`) with proxy variables removed."""
    source = os.environ if env is None else env
    return {k: v for k, v in source.items() if k not in PROXY_ENV_VARS}


def end_process_group(proc: subprocess.Popen[Any] | None, grace: float = 3.0) -> None:
    """Terminate `proc`'s process group with SIGTERM, escalating to SIGKILL after `grace`s."""
    if proc is None:
        return
    try:
        pgid = os.getpgid(proc.pid)
    except OSError:
        return
    if proc.poll() is None:
        try:
            os.killpg(pgid, signal.SIGTERM)
        except OSError:
            pass
        try:
            proc.wait(timeout=grace)
        except subprocess.TimeoutExpired:
            pass
    try:
        os.killpg(pgid, signal.SIGKILL)
    except OSError:
        pass
    try:
        proc.wait(timeout=2.0)
    except subprocess.TimeoutExpired:
        pass


def poll_until(
    fn: Callable[[], T],
    predicate: Callable[[T], bool],
    timeout: float = 10.0,
    interval: float = 0.05,
    label: str = "condition",
    error_cls: type[Exception] = TimeoutError,
) -> T:
    """Poll `fn()` until `predicate(val)` is True or `timeout` seconds elapse."""
    deadline = time.monotonic() + timeout
    last_val: Any = None
    while time.monotonic() < deadline:
        last_val = fn()
        if predicate(last_val):
            return last_val
        time.sleep(interval)
    raise error_cls(f"Timed out waiting for {label} (last={last_val!r})")


def screen_is_locked() -> bool:
    """Return True when the macOS display session is locked.

    When locked, GPUI/CEF do not draw frames, so window/OSR checks would fail
    with misleading timeouts.
    """
    if sys.platform != "darwin":
        return False
    try:
        listed = subprocess.run(
            ["ioreg", "-n", "Root", "-d1"],
            capture_output=True,
            text=True,
            timeout=10,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return False
    return '"CGSSessionScreenIsLocked"=Yes' in listed
