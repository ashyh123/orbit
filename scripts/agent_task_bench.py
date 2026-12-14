#!/usr/bin/env python3
"""Open-ended agent tasks: Sedna against EgoLite, as a real agent spends them.

A Claude Code agent is given a goal and a start URL, never the steps, and
works through it with one browser: Sedna over `sedna mcp`, or EgoLite through
`ego-browser nodejs` (as a one-tool MCP server, `agent_task_cli_mcp.py`; `--browsers sedna-cli` runs `sedna run` the same way) and the
usage guide `ego-browser skill` prints. The same
model, prompt and limits go to both. What it measures, per run, from the
agent's own stream-json log:

  success      checked by code against the page's data or the server's state
  tokens       input, cache creation, cache read and output, kept apart
  turns        model requests (`num_turns`)
  tool calls   tool_use blocks, and the bytes the browser sent back to the model
  time         wall clock, and how much of it the model spent (`duration_api_ms`)

    ANTHROPIC_API_KEY=... python3 scripts/agent_task_bench.py \
        --bundle target/release-bundle/Sedna.app --out docs/benchmarks/agent/<name>.json

The agent runs `claude -p --bare`: no user settings, hooks, plugins, CLAUDE.md
or keychain, and only ANTHROPIC_API_KEY for auth. Each Sedna run starts its own
Sedna on a throwaway HOME; EgoLite runs in the user's running ego-browser, as
in `--vs-egolite`. Tasks live in `agent_task_fixtures.py`.

One trial (the default) is a pilot: a single run a side per task shows only
large differences. Use `--trials 5` or more for numbers to keep.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from typing import Any

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS_DIR))

from _harness_common import end_process_group, new_session_kwargs, screen_is_locked  # noqa: E402
from agent_harness_pkg.client import ROOT, HarnessError, OrbitAppRunner  # noqa: E402
from agent_task_fixtures import TaskFixtureServer, TaskSpec, check, extract_answer, select_tasks  # noqa: E402

BROWSERS = ("sedna", "egolite")
KNOWN_BROWSERS = ("sedna", "sedna-cli", "egolite")
DEFAULT_BUNDLE = ROOT / "target/release-bundle/Sedna.app"

PROMPT = """Use the web browser available to you to do this task.

Start URL: {url}
Task: {goal}

Work only in the browser. When you are finished, close or release any tabs or spaces you opened.
End your final message with exactly one line of the form:
ANSWER: <your answer>"""

BASELINE_PROMPT = "Do not use any tools. Reply with exactly one line: ANSWER: ok"


# ---------------------------------------------------------------- the agent's log


def phases(lines: list[str], arrived: list[float], wall: float) -> dict[str, float]:
    """Where a run's wall time went, from when each stream-json line arrived.

    start   launch until claude's first line (its own start, MCP servers included)
    model   a turn's request: from the line before an assistant message to it
    tool    from the assistant message asking for a tool to the result's line
    end     the last line until the process exited
    """
    out = {"start": 0.0, "model": 0.0, "tool": 0.0, "end": 0.0}
    if not arrived:
        out["start"] = round(wall, 2)
        return out
    kinds = []
    for raw in lines[: len(arrived)]:
        try:
            kinds.append(json.loads(raw).get("type"))
        except (json.JSONDecodeError, AttributeError):
            kinds.append(None)
    out["start"] = arrived[0]
    for i in range(1, len(arrived)):
        gap = arrived[i] - arrived[i - 1]
        if kinds[i] == "user":
            out["tool"] += gap
        else:
            out["model"] += gap
    out["end"] = max(wall - arrived[-1], 0.0)
    return {k: round(v, 2) for k, v in out.items()}


def parse_stream(lines: list[str]) -> dict[str, Any]:
    """Totals from a `claude -p --output-format stream-json --verbose` log."""
    tool_calls: dict[str, int] = {}
    result_bytes = 0
    result: dict[str, Any] = {}
    final_text = ""
    for raw in lines:
        raw = raw.strip()
        if not raw.startswith("{"):
            continue
        try:
            ev = json.loads(raw)
        except json.JSONDecodeError:
            continue
        kind = ev.get("type")
        msg = ev.get("message") or {}
        if kind == "assistant":
            texts = []
            for block in msg.get("content") or []:
                if block.get("type") == "tool_use":
                    name = block.get("name", "?")
                    tool_calls[name] = tool_calls.get(name, 0) + 1
                elif block.get("type") == "text":
                    texts.append(block.get("text", ""))
            if texts:
                final_text = "\n".join(texts)
        elif kind == "user":
            for block in msg.get("content") or [] if isinstance(msg.get("content"), list) else []:
                if block.get("type") == "tool_result":
                    result_bytes += _content_bytes(block.get("content"))
        elif kind == "result":
            result = ev
    usage = result.get("usage") or {}
    inp = int(usage.get("input_tokens") or 0)
    cache_w = int(usage.get("cache_creation_input_tokens") or 0)
    cache_r = int(usage.get("cache_read_input_tokens") or 0)
    out = int(usage.get("output_tokens") or 0)
    return {
        "final_text": result.get("result") or final_text,
        "is_error": bool(result.get("is_error")) if result else True,
        "subtype": result.get("subtype", "no result"),
        "terminal_reason": result.get("terminal_reason"),
        "num_turns": int(result.get("num_turns") or 0),
        "duration_ms": int(result.get("duration_ms") or 0),
        "duration_api_ms": int(result.get("duration_api_ms") or 0),
        "cost_usd_reported": result.get("total_cost_usd"),
        "models": sorted((result.get("modelUsage") or {}).keys()),
        "tokens": {
            "input": inp,
            "cache_creation": cache_w,
            "cache_read": cache_r,
            "output": out,
            "context_total": inp + cache_w + cache_r,
            "all": inp + cache_w + cache_r + out,
        },
        "tool_calls": sum(tool_calls.values()),
        "tool_calls_by_name": tool_calls,
        "tool_result_bytes": result_bytes,
    }


def _content_bytes(content: Any) -> int:
    if isinstance(content, str):
        return len(content.encode("utf-8"))
    if isinstance(content, list):
        total = 0
        for part in content:
            if isinstance(part, dict):
                if part.get("type") == "text":
                    total += len(str(part.get("text", "")).encode("utf-8"))
                elif part.get("type") == "image":
                    total += len(str((part.get("source") or {}).get("data", "")))
        return total
    return 0


# ---------------------------------------------------------------- running one agent


GUIDE_NOTE = """

## Running scripts here

In this session there is no shell. Run every script with the `run` tool of the `{server}` MCP server: pass the
script body as `script`{session}. It runs exactly as `{cli} <<'EOF' ... EOF` does.
"""


def env_delta(env: dict[str, str], base: dict[str, str] | None = None) -> dict[str, str]:
    """The variables in `env` that `base` (this process's environment) lacks or sets differently."""
    base = os.environ if base is None else base
    return {k: v for k, v in env.items() if base.get(k) != v}

class Arm:
    """One browser as the agent sees it: the claude flags, and what to start around a run.

    sedna      `sedna mcp` (`--sedna-mode`: slim by default, as `sedna setup` installs it)
    sedna-cli  `sedna run` scripts, with the guide `sedna skill` prints
    egolite    `ego-browser nodejs` scripts, with the guide `ego-browser skill` prints

    The two script arms go through `agent_task_cli_mcp.py`, one tool that hands the script to the CLI.
    """

    def __init__(self, name: str, args: argparse.Namespace, scratch: pathlib.Path) -> None:
        self.name, self.args, self.scratch = name, args, scratch
        self.app: OrbitAppRunner | None = None
        self.guide: pathlib.Path | None = None
        if name == "egolite":
            self.guide = self._guide(["ego-browser", "skill"], "ego-browser", "", "ego-browser nodejs")
        elif name == "sedna-cli":
            self.guide = self._guide([str(sedna_cli(args.bundle)), "skill"], "sedna-cli",
                                     " (and `session` to keep variables, as `sedna run --session <id>` does)",
                                     "sedna run")

    def _guide(self, cmd: list[str], server: str, session: str, cli: str) -> pathlib.Path:
        text = subprocess.run(cmd, capture_output=True, text=True, timeout=30).stdout
        if not text.strip():
            raise HarnessError(f"`{' '.join(cmd)}` printed nothing")
        path = self.scratch / f"{self.name}-guide.md"
        path.write_text(text + GUIDE_NOTE.format(server=server, session=session, cli=cli), encoding="utf-8")
        return path

    def before(self, run_dir: pathlib.Path) -> list[str]:
        # mcp.json is written to disk and kept with --keep-scratch: it names
        # only what differs from this process's environment (the app's home
        # and sockets), never the API key or other secrets the server inherits.
        cfg = run_dir / "mcp.json"
        if self.name in ("sedna", "sedna-cli"):
            self.app = OrbitAppRunner(self.args.bundle, run_dir, keep_scratch=self.args.keep_scratch).start()
        if self.name == "sedna":
            mode_args = {"full": ["--full"], "slim": ["--slim"], "micro": ["--micro"]}[self.args.sedna_mode]
            server = {"sedna": {"command": str(self.app.cli), "args": ["mcp", *mode_args],
                                "env": env_delta(self.app.cli_env())}}
            cfg.write_text(json.dumps({"mcpServers": server}), encoding="utf-8")
            return ["--mcp-config", str(cfg), "--tools", "", "--allowedTools", "mcp__sedna"]
        wrapper = str(SCRIPTS_DIR / "agent_task_cli_mcp.py")
        times = {"CLI_MCP_TIMES": str(run_dir / "cli-times.jsonl")}
        if self.name == "sedna-cli":
            server = {"sedna-cli": {"command": sys.executable, "args": [wrapper, "sedna"],
                                    "env": dict(env_delta(self.app.cli_env()), SEDNA_CLI=str(self.app.cli), **times)}}
        else:
            server = {"ego-browser": {"command": sys.executable, "args": [wrapper, "ego"], "env": times}}
        cfg.write_text(json.dumps({"mcpServers": server}), encoding="utf-8")
        (name,) = server
        return ["--mcp-config", str(cfg), "--tools", "", "--allowedTools", f"mcp__{name}",
                "--append-system-prompt-file", str(self.guide)]

    def after(self) -> None:
        if self.app is not None:
            self.app.stop()
            self.app = None


def sedna_cli(bundle: pathlib.Path) -> pathlib.Path:
    return bundle / "Contents/MacOS/sedna"


def run_agent(arm: Arm, prompt: str, run_dir: pathlib.Path, args: argparse.Namespace) -> dict[str, Any]:
    run_dir.mkdir(parents=True, exist_ok=True)
    work = run_dir / "cwd"
    work.mkdir(exist_ok=True)
    try:
        flags = arm.before(run_dir)
        cmd = ["claude", "-p", prompt, "--bare", "--output-format", "stream-json", "--verbose",
               "--model", args.model, "--max-turns", str(args.max_turns), "--permission-mode", "dontAsk",
               "--strict-mcp-config", "--no-session-persistence", *flags]
        log_path = run_dir / "stream.jsonl"
        t0 = time.perf_counter()
        timed_out = False
        arrived: list[float] = []
        with open(log_path, "w", encoding="utf-8") as log, open(run_dir / "stderr.txt", "w") as err:
            # stdin closed: `claude -p` otherwise waits 3 s for piped input, inside the timed run.
            proc = subprocess.Popen(cmd, cwd=work, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=err,
                                    text=True, **new_session_kwargs())

            def copy() -> None:
                # Each line's arrival time splits the run into model, tool and claude's own time.
                for line in proc.stdout:
                    arrived.append(time.perf_counter() - t0)
                    log.write(line)

            reader = threading.Thread(target=copy, daemon=True)
            reader.start()
            try:
                proc.wait(timeout=args.timeout)
            except subprocess.TimeoutExpired:
                timed_out = True
                end_process_group(proc)
            reader.join(timeout=5)
        wall = time.perf_counter() - t0
        lines = log_path.read_text(encoding="utf-8", errors="replace").splitlines()
        stats = parse_stream(lines)
        stats["phases_s"] = phases(lines, arrived, wall)
        stats["wall_s"] = round(wall, 2)
        stats["timed_out"] = timed_out
        stats["exit_code"] = proc.returncode
        if stats["subtype"] == "no result":
            stats["stderr_tail"] = (run_dir / "stderr.txt").read_text(errors="replace")[-600:]
        return stats
    finally:
        arm.after()


# ---------------------------------------------------------------- the whole run


def out_path(raw: str) -> pathlib.Path:
    """`--out`, kept inside the checkout."""
    base = os.path.realpath(str(ROOT))
    resolved = os.path.realpath(raw)
    if not resolved.startswith(base + os.sep):
        raise argparse.ArgumentTypeError(f"--out must be inside {base}, not {raw}")
    return pathlib.Path(resolved)


def run(args: argparse.Namespace) -> int:
    if args.out is not None:
        args.out = out_path(str(args.out))
    if not os.environ.get("ANTHROPIC_API_KEY"):
        print("ANTHROPIC_API_KEY is not set: `claude --bare` uses only that key.", file=sys.stderr)
        return 2
    if not shutil.which("claude"):
        print("claude is not on PATH", file=sys.stderr)
        return 2
    browsers = [b for b in args.browsers.split(",") if b]
    if "egolite" in browsers and not shutil.which("ego-browser"):
        print("ego-browser is not on PATH", file=sys.stderr)
        return 2
    if screen_is_locked():
        print("Screen is locked; browsers do not draw hidden windows. Unlock and retry.", file=sys.stderr)
        return 2
    unknown_b = [b for b in browsers if b not in KNOWN_BROWSERS]
    if unknown_b:
        print(f"unknown browser(s): {', '.join(unknown_b)}; known: {', '.join(KNOWN_BROWSERS)}", file=sys.stderr)
        return 2
    uses_sedna = any(b.startswith("sedna") for b in browsers)
    if uses_sedna and not args.bundle.exists():
        print(f"no Sedna bundle at {args.bundle} (build one with `just release`)", file=sys.stderr)
        return 2

    scratch = pathlib.Path(os.path.realpath(tempfile.mkdtemp(prefix="orbit-tasks-")))
    runs: list[dict[str, Any]] = []
    started = time.time()
    try:
        arms = {b: Arm(b, args, scratch) for b in browsers}
        with TaskFixtureServer(seed=args.seed) as fx:
            names = select_tasks(fx.specs, args.tasks)
            unknown = [t for t in names if t not in fx.specs]
            if unknown:
                print(f"unknown task(s): {', '.join(unknown)}; known: {', '.join(fx.specs)}", file=sys.stderr)
                return 2

            plan: list[tuple[str, str, int]] = []
            if not args.no_baseline:
                plan += [("baseline", b, 0) for b in browsers]
            for trial in range(1, args.trials + 1):
                for i, task in enumerate(names):
                    # Alternate which browser goes first, task by task and trial by trial.
                    order = browsers if (i + trial) % 2 else list(reversed(browsers))
                    plan += [(task, b, trial) for b in order]

            for n, (task, browser, trial) in enumerate(plan, 1):
                fx.reset_state()
                run_dir = scratch / f"{n:02d}-{task}-{browser}-t{trial}"
                spec: TaskSpec | None = fx.specs.get(task)
                prompt = BASELINE_PROMPT if spec is None else PROMPT.format(url=fx.url(spec.path), goal=spec.goal)
                print(f"[{n}/{len(plan)}] {task:<8} {browser:<7} trial {trial} …", end=" ", flush=True)
                stats = run_agent(arms[browser], prompt, run_dir, args)
                answer = extract_answer(stats["final_text"] or "")
                if spec is None:
                    ok, why = (answer or "").strip().lower() == "ok", ""
                else:
                    ok, why = check(spec, answer, fx.state(task))
                if stats["timed_out"]:
                    ok, why = False, f"timed out after {args.timeout}s"
                elif stats["subtype"] not in ("success",) and not ok:
                    why = f"{stats['subtype']} {stats.get('terminal_reason') or ''} {why}".strip()
                row = {"task": task, "browser": browser, "trial": trial, "success": ok, "why": why,
                       "answer": answer, **{k: v for k, v in stats.items() if k != "final_text"}}
                runs.append(row)
                if args.out:
                    # Each run as it ends, so a failure later in the run loses nothing.
                    args.out.parent.mkdir(parents=True, exist_ok=True)
                    with open(args.out.with_suffix(".runs.jsonl"), "a", encoding="utf-8") as f:
                        f.write(json.dumps(row, ensure_ascii=False) + "\n")
                t = stats["tokens"]
                print(f"{'OK ' if ok else 'FAIL'} {stats['wall_s']:>6.1f}s  turns {stats['num_turns']:>2}  "
                      f"calls {stats['tool_calls']:>2}  ctx {t['context_total']:>7,}  out {t['output']:>5,}"
                      + (f"  ({why})" if why else ""), flush=True)
                if stats["subtype"] == "no result":
                    print(f"    agent printed no result: {stats.get('stderr_tail', '').strip()[-300:]}", flush=True)
    finally:
        if args.keep_scratch:
            print(f"kept {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)

    report = {"meta": meta(args, browsers, started), "runs": runs, "summary": summarize(runs, browsers)}
    print()
    print(format_summary(report["summary"], browsers))
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
        print(f"\nReport written to {args.out}")
    return 0 if runs and all(r["subtype"] != "no result" for r in runs) else 1


def meta(args: argparse.Namespace, browsers: list[str], started: float) -> dict[str, Any]:
    def sh(cmd: list[str]) -> str:
        """First line a command prints, on stdout or stderr (`ego-browser --version` uses stderr)."""
        try:
            done = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
        except Exception:
            return ""
        lines = (done.stdout.strip() or done.stderr.strip()).splitlines()
        return lines[0].strip() if lines else ""

    return {
        "started": time.strftime("%Y-%m-%d %H:%M", time.localtime(started)),
        "minutes": round((time.time() - started) / 60, 1),
        "git_sha": sh(["git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"]),
        "claude_version": sh(["claude", "--version"]),
        "model_arg": args.model,
        # Where the agent's requests went (an Anthropic-compatible endpoint), host only.
        "api_base": urllib.parse.urlsplit(os.environ.get("ANTHROPIC_BASE_URL") or "https://api.anthropic.com").netloc,
        "max_turns": args.max_turns,
        "timeout_s": args.timeout,
        "trials": args.trials,
        "seed": args.seed,
        "bundle": str(args.bundle) if any(b.startswith("sedna") for b in browsers) else None,
        "sedna_mcp_mode": args.sedna_mode if "sedna" in browsers else None,
        "sedna_version": (sh([str(sedna_cli(args.bundle)), "--version"])
                          if any(b.startswith("sedna") for b in browsers) else None),
        "egolite_version": sh(["ego-browser", "--version"]) if "egolite" in browsers else None,
        "os": f"macOS {platform.mac_ver()[0]}",
        "cpu": sh(["sysctl", "-n", "machdep.cpu.brand_string"]),
        "power": "ac" if "AC Power" in sh(["pmset", "-g", "batt"]) else "battery",
    }


def _med(xs: list[float]) -> float | None:
    return round(statistics.median(xs), 1) if xs else None


def summarize(runs: list[dict[str, Any]], browsers: list[str]) -> dict[str, Any]:
    out: dict[str, Any] = {"per_task": {}, "overall": {}}
    tasks = sorted({r["task"] for r in runs}, key=lambda t: (t != "baseline", t))
    for task in tasks:
        out["per_task"][task] = {}
        for b in browsers:
            rs = [r for r in runs if r["task"] == task and r["browser"] == b]
            if not rs:
                continue
            out["per_task"][task][b] = {
                "runs": len(rs),
                "successes": sum(r["success"] for r in rs),
                "wall_s": _med([r["wall_s"] for r in rs]),
                "model_s": _med([r["duration_api_ms"] / 1000 for r in rs]),
                "turns": _med([r["num_turns"] for r in rs]),
                "tool_calls": _med([r["tool_calls"] for r in rs]),
                "context_tokens": _med([r["tokens"]["context_total"] for r in rs]),
                "output_tokens": _med([r["tokens"]["output"] for r in rs]),
                "tool_result_kb": _med([r["tool_result_bytes"] / 1024 for r in rs]),
            }
    for b in browsers:
        rs = [r for r in runs if r["browser"] == b and r["task"] != "baseline"]
        ok = [r for r in rs if r["success"]]
        if not rs:
            continue
        tok = sum(r["tokens"]["all"] for r in rs)
        wall = sum(r["wall_s"] for r in rs)
        out["overall"][b] = {
            "runs": len(rs),
            "successes": len(ok),
            "success_rate": round(len(ok) / len(rs), 3),
            "tokens_total": tok,
            "output_tokens_total": sum(r["tokens"]["output"] for r in rs),
            "wall_s_total": round(wall, 1),
            "turns_total": sum(r["num_turns"] for r in rs),
            "tool_calls_total": sum(r["tool_calls"] for r in rs),
            # Everything spent, failures included, divided by what got done.
            "tokens_per_success": round(tok / len(ok)) if ok else None,
            "wall_s_per_success": round(wall / len(ok), 1) if ok else None,
        }
    return out


def format_summary(summary: dict[str, Any], browsers: list[str]) -> str:
    lines = [f"{'Task':<9} {'Browser':<8} {'OK':>5} {'Wall s':>7} {'Model s':>8} {'Turns':>6} {'Calls':>6} "
             f"{'Ctx tok':>9} {'Out tok':>8} {'Tool KB':>8}", "-" * 86]
    for task, by in summary["per_task"].items():
        for b in browsers:
            s = by.get(b)
            if not s:
                continue
            lines.append(f"{task:<9} {b:<8} {s['successes']}/{s['runs']:<3} {s['wall_s']:>7} {s['model_s']:>8} "
                         f"{s['turns']:>6} {s['tool_calls']:>6} {s['context_tokens']:>9,.0f} "
                         f"{s['output_tokens']:>8,.0f} {s['tool_result_kb']:>8}")
    lines += ["", f"{'Overall':<9} {'Browser':<8} {'Success':>8} {'Tokens':>10} {'Tok/success':>12} "
              f"{'Wall s':>8} {'s/success':>10} {'Turns':>6} {'Calls':>6}", "-" * 86]
    for b in browsers:
        o = summary["overall"].get(b)
        if not o:
            continue
        lines.append(f"{'':<9} {b:<8} {o['successes']}/{o['runs']:<6} {o['tokens_total']:>10,} "
                     f"{o['tokens_per_success'] or '-':>12} {o['wall_s_total']:>8} {o['wall_s_per_success'] or '-':>10} "
                     f"{o['turns_total']:>6} {o['tool_calls_total']:>6}")
    lines.append("\nCtx tok = input + cache creation + cache read, summed over the run's requests. "
                 "Tok/success and s/success divide everything spent, failed runs included, by tasks done.")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--bundle", type=pathlib.Path, default=DEFAULT_BUNDLE, help="Sedna .app (a release bundle)")
    p.add_argument("--browsers", default=",".join(BROWSERS), help="any of sedna, sedna-cli, egolite")
    p.add_argument("--tasks", default="", help="comma-separated task or group names; default core (orders,shop,signup,thread,news,compare,returns); "
                   "groups: core, heldout (catalog,settings,booking,help), web (ghrelease,ghpr,ghdocs: live GitHub pages), "
                   "blind (checkout,alerts)")
    p.add_argument("--trials", type=int, default=1, help="runs a side per task; 5+ for numbers to keep")
    p.add_argument("--sedna-mode", choices=("slim", "full", "micro"), default="slim",
                   help="`sedna mcp` surface: slim (3 tools, what `sedna setup` installs), full (43), micro (1)")
    p.add_argument("--model", default="sonnet")
    p.add_argument("--max-turns", type=int, default=20)
    p.add_argument("--timeout", type=float, default=180.0, help="seconds per run")
    p.add_argument("--seed", type=int, default=7)
    p.add_argument("--no-baseline", action="store_true", help="skip the no-tool runs that show each side's fixed cost")
    p.add_argument("--out", type=out_path, help="report path, inside the checkout")
    p.add_argument("--keep-scratch", action="store_true", help="keep each run's stream-json log and app logs")
    return run(p.parse_args(argv))


if __name__ == "__main__":
    sys.exit(main())
