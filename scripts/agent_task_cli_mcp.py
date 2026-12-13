#!/usr/bin/env python3
"""A one-tool MCP server that runs a browser's script CLI, for `agent_task_bench.py`.

Both agent browsers have a script runner an agent drives from a shell:
`ego-browser nodejs` (Node) and `sedna run` (QuickJS-NG). Headless Claude Code
(`--permission-mode dontAsk`) refuses some of those shell commands on the
shape of the heredoc alone, which a user would simply allow, and each refusal
would be billed to the browser as a wasted turn. This hands the script to the
CLI on stdin, exactly as `<cli> <<'EOF' ... EOF` does, and nothing else: no
shell is involved, and the agent cannot run any other command.

    agent_task_cli_mcp.py ego      ->  ego-browser nodejs
    agent_task_cli_mcp.py sedna    ->  $SEDNA_CLI run [--session <session>]
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time

TIMEOUT_S = 120


def profile(name: str) -> dict:
    if name == "ego":
        return {
            "server": "ego-browser",
            "cmd": ["ego-browser", "nodejs"],
            "session_flag": None,
            "description": (
                "Run a JavaScript (ESM) script with `ego-browser nodejs`, exactly as "
                "`ego-browser nodejs <<'EOF' ... EOF` does, and return what it prints. Write the script body "
                "only; the ego-browser guide in your instructions applies unchanged."
            ),
        }
    if name == "sedna":
        return {
            "server": "sedna-cli",
            "cmd": [os.environ.get("SEDNA_CLI", "sedna"), "run"],
            "session_flag": "--session",
            "description": (
                "Run a JavaScript workflow with `sedna run` (QuickJS-NG), exactly as "
                "`sedna run [--session <session>] <<'EOF' ... EOF` does, and return what it prints. Pass "
                "`session` to keep top-level variables and Page handles across calls. Write the script body "
                "only; the Sedna guide in your instructions applies unchanged."
            ),
        }
    raise SystemExit(f"unknown profile {name!r} (ego, sedna)")


def tool_schema(p: dict) -> dict:
    props = {"script": {"type": "string", "description": "the script to run"}}
    if p["session_flag"]:
        props["session"] = {"type": "string", "description": "optional session id to persist state across calls"}
    return {"name": "run", "description": p["description"],
            "inputSchema": {"type": "object", "properties": props, "required": ["script"]}}


def handle(p: dict, req: dict) -> dict | None:
    method, rid = req.get("method"), req.get("id")
    if rid is None:  # a notification
        return None
    if method == "initialize":
        result = {"protocolVersion": req.get("params", {}).get("protocolVersion", "2025-06-18"),
                  "capabilities": {"tools": {}}, "serverInfo": {"name": p["server"], "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [tool_schema(p)]}
    elif method == "tools/call":
        args = req.get("params", {}).get("arguments") or {}
        cmd = list(p["cmd"])
        if p["session_flag"] and args.get("session"):
            cmd += [p["session_flag"], str(args["session"])]
        started = time.perf_counter()
        try:
            done = subprocess.run(cmd, input=args.get("script", ""), capture_output=True, text=True,
                                  timeout=TIMEOUT_S)
            text = (done.stdout or "") + (("\n" + done.stderr) if done.stderr else "")
            is_error = done.returncode != 0
        except subprocess.TimeoutExpired:
            text, is_error = f"{' '.join(p['cmd'])} timed out after {TIMEOUT_S}s", True
        if os.environ.get("CLI_MCP_TIMES"):
            # How long the CLI itself took, for the bench to set against the tool's turn.
            with open(os.environ["CLI_MCP_TIMES"], "a", encoding="utf-8") as f:
                f.write(json.dumps({"s": round(time.perf_counter() - started, 3)}) + "\n")
        result = {"content": [{"type": "text", "text": text.strip() or "(no output)"}], "isError": is_error}
    elif method == "ping":
        result = {}
    else:
        return {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": f"unknown method {method}"}}
    return {"jsonrpc": "2.0", "id": rid, "result": result}


def main() -> None:
    p = profile(sys.argv[1] if len(sys.argv) > 1 else "")
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            reply = handle(p, json.loads(line))
        except Exception as exc:  # malformed request: answer, never die
            reply = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": str(exc)}}
        if reply is not None:
            sys.stdout.write(json.dumps(reply) + "\n")
            sys.stdout.flush()


if __name__ == "__main__":
    main()
