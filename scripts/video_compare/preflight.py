#!/usr/bin/env python3
"""Preflight environment checker for Orbit vs Ego-Lite video comparison."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import urllib.error
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_TASKS_FILE = REPO_ROOT / "scripts" / "video_compare" / "tasks.json"

ORBIT_CLI_PRIMARY = Path("/Applications/Orbit Browser.app/Contents/MacOS/orbit")
ORBIT_CLI_FALLBACK = (
    REPO_ROOT / "target" / "bundle" / "orbit-browser.app" / "Contents" / "MacOS" / "orbit"
)

CJK_FONT_CANDIDATES = [
    Path("/System/Library/Fonts/Hiragino Sans GB.ttc"),
    Path("/System/Library/Fonts/STHeiti Medium.ttc"),
    Path("/Library/Fonts/Arial Unicode.ttf"),
]
MONO_FONT_PATH = Path("/System/Library/Fonts/Menlo.ttc")

ORBIT_AGENT_HINT = "请在 Orbit Browser 中打开 Settings › Experimental › Let agents use Orbit"


@dataclass
class CheckResult:
    name: str
    status: str  # "PASS" | "WARN" | "FAIL"
    detail: str


def find_orbit_cli() -> Path | None:
    for candidate in (ORBIT_CLI_PRIMARY, ORBIT_CLI_FALLBACK):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    return None


def check_orbit_cli() -> tuple[CheckResult, Path | None]:
    cli = find_orbit_cli()
    if cli is not None:
        return CheckResult("Orbit CLI", "PASS", str(cli)), cli
    return (
        CheckResult(
            "Orbit CLI",
            "FAIL",
            f"Not found at {ORBIT_CLI_PRIMARY} or {ORBIT_CLI_FALLBACK}",
        ),
        None,
    )


def check_orbit_connectivity(orbit_cli: Path | None) -> CheckResult:
    if orbit_cli is None:
        return CheckResult(
            "Orbit Agent",
            "WARN",
            f"Skipped (Orbit CLI missing). {ORBIT_AGENT_HINT}",
        )
    try:
        proc = subprocess.run(
            [str(orbit_cli), "call", "spaces"],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except subprocess.TimeoutExpired:
        return CheckResult(
            "Orbit Agent",
            "WARN",
            f"`orbit call spaces` timed out (5s). {ORBIT_AGENT_HINT}",
        )
    except OSError as exc:
        return CheckResult(
            "Orbit Agent",
            "WARN",
            f"Failed to invoke Orbit CLI: {exc}. {ORBIT_AGENT_HINT}",
        )

    if proc.returncode == 0:
        return CheckResult("Orbit Agent", "PASS", "`orbit call spaces` succeeded")

    err_snippet = (proc.stderr or proc.stdout or "").strip().splitlines()
    reason = err_snippet[0] if err_snippet else f"exit code {proc.returncode}"
    return CheckResult(
        "Orbit Agent",
        "WARN",
        f"Not connected ({reason}). {ORBIT_AGENT_HINT}",
    )


def check_egolite_cli(check_run: bool = False) -> list[CheckResult]:
    results: list[CheckResult] = []
    ego_bin = shutil.which("ego-browser")
    if not ego_bin:
        results.append(CheckResult("Ego-Lite CLI", "FAIL", "`ego-browser` not found in PATH"))
        return results

    try:
        proc = subprocess.run(
            [ego_bin, "--version"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        ver = (proc.stdout or proc.stderr or "").strip().splitlines()
        ver_str = ver[0] if ver else f"exit {proc.returncode}"
        if proc.returncode == 0:
            results.append(CheckResult("Ego-Lite CLI", "PASS", f"{ego_bin} ({ver_str})"))
        else:
            results.append(
                CheckResult("Ego-Lite CLI", "FAIL", f"`ego-browser --version` failed: {ver_str}")
            )
    except (subprocess.TimeoutExpired, OSError) as exc:
        results.append(CheckResult("Ego-Lite CLI", "FAIL", f"Failed to run --version: {exc}"))

    if check_run:
        try:
            proc = subprocess.run(
                [ego_bin, "nodejs", "-e", 'console.log("ok")'],
                capture_output=True,
                text=True,
                timeout=15,
            )
            out = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip()
            if proc.returncode == 0 and "ok" in out:
                results.append(CheckResult("Ego-Lite Run", "PASS", "`ego-browser nodejs` returned ok"))
            else:
                err = (proc.stderr or out or f"exit {proc.returncode}").strip()
                results.append(CheckResult("Ego-Lite Run", "FAIL", f"nodejs check failed: {err}"))
        except (subprocess.TimeoutExpired, OSError) as exc:
            results.append(CheckResult("Ego-Lite Run", "FAIL", f"nodejs check error: {exc}"))

    return results


def check_video_toolchain() -> list[CheckResult]:
    results: list[CheckResult] = []

    for tool in ("ffmpeg", "ffprobe"):
        path = shutil.which(tool)
        if path:
            results.append(CheckResult(f"Tool: {tool}", "PASS", path))
        else:
            results.append(CheckResult(f"Tool: {tool}", "FAIL", f"`{tool}` not found in PATH"))

    sc_path = shutil.which("screencapture") or (
        "/usr/sbin/screencapture" if Path("/usr/sbin/screencapture").is_file() else None
    )
    if sc_path:
        results.append(CheckResult("Tool: screencapture", "PASS", sc_path))
    else:
        results.append(CheckResult("Tool: screencapture", "FAIL", "screencapture not found"))

    try:
        import PIL  # type: ignore[import-not-found]

        pil_ver = getattr(PIL, "__version__", "installed")
        results.append(CheckResult("Python PIL", "PASS", f"Pillow {pil_ver}"))
    except Exception as exc:
        results.append(CheckResult("Python PIL", "FAIL", f"`import PIL` failed: {exc}"))

    found_cjk = [str(p) for p in CJK_FONT_CANDIDATES if p.is_file()]
    if found_cjk:
        results.append(CheckResult("CJK Font", "PASS", found_cjk[0]))
    else:
        checked = ", ".join(str(p) for p in CJK_FONT_CANDIDATES)
        results.append(CheckResult("CJK Font", "FAIL", f"None found ({checked})"))

    if MONO_FONT_PATH.is_file():
        results.append(CheckResult("Mono Font", "PASS", str(MONO_FONT_PATH)))
    else:
        results.append(CheckResult("Mono Font", "FAIL", f"Missing {MONO_FONT_PATH}"))

    return results


def probe_url(url: str, timeout: float = 8.0) -> tuple[bool, str]:
    curl_bin = shutil.which("curl")
    if curl_bin:
        try:
            proc = subprocess.run(
                [
                    curl_bin,
                    "-sL",
                    "-o",
                    "/dev/null",
                    "-w",
                    "%{http_code}",
                    "--max-time",
                    str(int(timeout)),
                    "-A",
                    "Mozilla/5.0",
                    url,
                ],
                capture_output=True,
                text=True,
                timeout=timeout + 2.0,
            )
            code_str = (proc.stdout or "").strip()
            if proc.returncode == 0 and code_str.isdigit():
                code = int(code_str)
                if 200 <= code <= 399:
                    return True, f"HTTP {code} (curl)"
                return False, f"HTTP {code} (curl)"
            err = (proc.stderr or code_str or f"exit {proc.returncode}").strip()
            return False, f"curl failed: {err}"
        except (subprocess.TimeoutExpired, OSError) as exc:
            return False, f"curl error: {exc}"

    headers = {"User-Agent": "Mozilla/5.0"}
    last_error = ""
    for method in ("HEAD", "GET"):
        req = urllib.request.Request(url, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                code = resp.getcode()
                if 200 <= code <= 399:
                    return True, f"HTTP {code} ({method})"
                last_error = f"HTTP {code} ({method})"
        except urllib.error.HTTPError as exc:
            if 200 <= exc.code <= 399:
                return True, f"HTTP {exc.code} ({method})"
            last_error = f"HTTP {exc.code} ({method})"
            if method == "HEAD":
                continue
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            last_error = str(exc)
            if method == "HEAD":
                continue
        break
    return False, last_error or "unreachable"


def check_network(tasks_file: Path) -> list[CheckResult]:
    if not tasks_file.is_file():
        return [
            CheckResult(
                "Network Probes",
                "WARN",
                f"tasks.json not found at {tasks_file}; skipping URL probes",
            )
        ]

    try:
        data: dict[str, Any] = json.loads(tasks_file.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return [CheckResult("Network Probes", "FAIL", f"Failed to read {tasks_file}: {exc}")]

    tasks = data.get("tasks", [])
    urls: list[str] = []
    seen: set[str] = set()
    for task in tasks:
        url = task.get("probe_url") or task.get("start_url")
        if isinstance(url, str) and url.strip() and url not in seen:
            seen.add(url)
            urls.append(url.strip())

    if not urls:
        return [CheckResult("Network Probes", "WARN", f"No probe_url entries in {tasks_file}")]

    results: list[CheckResult] = []
    for url in urls:
        ok, detail = probe_url(url)
        label = f"Net: {url}"
        if len(label) > 42:
            label = label[:39] + "..."
        results.append(CheckResult(label, "PASS" if ok else "FAIL", detail))
    return results


def format_report(results: list[CheckResult]) -> str:
    name_width = max((len(r.name) for r in results), default=16)
    lines = []
    for r in results:
        lines.append(f"[{r.status:<4}] {r.name:<{name_width}}  {r.detail}")

    pass_n = sum(1 for r in results if r.status == "PASS")
    warn_n = sum(1 for r in results if r.status == "WARN")
    fail_n = sum(1 for r in results if r.status == "FAIL")
    lines.append("-" * min(max(name_width + 24, 48), 80))
    lines.append(f"Summary: PASS={pass_n}  WARN={warn_n}  FAIL={fail_n}")
    return "\n".join(lines)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Preflight environment checks for Orbit vs Ego-Lite video comparison."
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero on WARN as well as FAIL.",
    )
    parser.add_argument(
        "--skip-network",
        action="store_true",
        help="Skip HTTP reachability checks for tasks.json probe_url entries.",
    )
    parser.add_argument(
        "--check-ego-run",
        action="store_true",
        help="Also run `ego-browser nodejs -e 'console.log(\"ok\")'`.",
    )
    parser.add_argument(
        "--tasks-file",
        type=Path,
        default=DEFAULT_TASKS_FILE,
        help=f"Path to tasks.json (default: {DEFAULT_TASKS_FILE})",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    results: list[CheckResult] = []

    orbit_res, orbit_cli = check_orbit_cli()
    results.append(orbit_res)
    results.append(check_orbit_connectivity(orbit_cli))
    results.extend(check_egolite_cli(check_run=args.check_ego_run))
    results.extend(check_video_toolchain())

    if not args.skip_network:
        results.extend(check_network(args.tasks_file))

    print(format_report(results))

    fail_n = sum(1 for r in results if r.status == "FAIL")
    warn_n = sum(1 for r in results if r.status == "WARN")
    if fail_n > 0:
        return 1
    if args.strict and warn_n > 0:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
