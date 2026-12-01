"""E2E correctness checks (`--mode test`) for Orbit Agent."""

from __future__ import annotations

import argparse
import base64
import concurrent.futures
import datetime
import json
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import traceback
from typing import Callable

from agent_fixtures import FixtureServer

from .client import (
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

OK = "ok"
FAILED = "FAIL"
SKIPPED = "skip"

EXPECTED_V0_TOOLS = {
    "open",
    "tabs",
    "navigate",
    "close_tab",
    "snapshot",
    "read",
    "click",
    "type",
    "press",
    "scroll",
    "select",
    "hover",
    "wait",
    "screenshot",
    "batch",
    "eval",
    "fetch",
    "console",
    "network",
    "dialog",
    "spaces",
    "switch_space",
    "take_over",
    "paste",
    "hand_off",
    "wait_for_control",
    "script",
    "release",
}

PNG_MAGIC = b"\x89PNG\r\n\x1a\n"
JPEG_MAGIC = b"\xff\xd8\xff"


def _close_tab_quietly(mcp: McpClient, tab_id: str) -> None:
    try:
        mcp.call_tool("close_tab", {"tab": tab_id})
    except Exception:
        pass


def check_mcp_handshake(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    tools = mcp.list_tools()
    names = {t["name"] for t in tools}
    missing = EXPECTED_V0_TOOLS - names
    if missing:
        raise CheckFailed(f"Missing expected tools: {sorted(missing)}")


def check_open_and_tabs(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    had_tabs = not mcp.call_tool("tabs")[0].get("isError")
    res, _, _ = mcp.call_tool("open", {"url": srv.url("/basic")})
    txt = require_ok(res, "open /basic")
    tab_id = parse_tab_id(txt)
    try:
        tabs_res, _, _ = mcp.call_tool("tabs")
        tabs_txt = require_ok(tabs_res, "tabs")
        if tab_id not in tabs_txt or "/basic" not in tabs_txt:
            raise CheckFailed(f"tabs output missing {tab_id} or /basic:\n{tabs_txt}")
    finally:
        if had_tabs:
            _close_tab_quietly(mcp, tab_id)


def check_snapshot_basic(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    snap_res, _, _ = mcp.call_tool("snapshot")
    snap = require_ok(snap_res, "snapshot /basic")
    for needle in ("Name", "Email", "Role", "Submit Form"):
        find_ref(snap, needle)


def check_form_interaction(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic")
    ref_name = find_ref(snap, "Name")
    ref_email = find_ref(snap, "Email")
    ref_role = find_ref(snap, "Role")
    ref_submit = find_ref(snap, "Submit Form")

    require_ok(mcp.call_tool("type", {"ref": ref_name, "text": "Ada", "clear": True})[0], "type name")
    require_ok(mcp.call_tool("type", {"ref": ref_email, "text": "ada@orbit.dev", "clear": True})[0], "type email")
    require_ok(mcp.call_tool("select", {"ref": ref_role, "values": ["admin"]})[0], "select role")
    require_ok(mcp.call_tool("click", {"ref": ref_submit})[0], "click submit")

    read_txt = require_ok(mcp.call_tool("read")[0], "read after submit")
    if "Submitted: Ada | ada@orbit.dev | admin" not in read_txt:
        raise CheckFailed(f"Form submit result missing in read output:\n{read_txt}")


def check_press_and_keys(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic")
    ref_name = find_ref(snap, "Name")

    require_ok(mcp.call_tool("type", {"ref": ref_name, "text": "Ada", "clear": True})[0], "type name")
    require_ok(mcp.call_tool("press", {"key": "A", "modifiers": ["shift"]})[0], "press Shift+A")
    require_ok(mcp.call_tool("press", {"key": "Tab"})[0], "press Tab to Email")
    active_id = require_ok(
        mcp.call_tool("eval", {"expression": "document.activeElement && document.activeElement.id"})[0],
        "check activeElement after Tab",
    ).strip().strip('"')
    if active_id != "email":
        raise CheckFailed(f"Expected Tab to focus #email, got activeElement.id={active_id!r}")

    require_ok(mcp.call_tool("type", {"text": "key@orbit.dev", "clear": True})[0], "type focused email")
    require_ok(mcp.call_tool("press", {"key": "Enter"})[0], "press Enter to submit")

    read_txt = require_ok(mcp.call_tool("read")[0], "read after Enter submit")
    if "Submitted: AdaA | key@orbit.dev | viewer" not in read_txt:
        raise CheckFailed(f"Expected Enter submit with Shift+a and Tabbed email, got:\n{read_txt}")


def check_hover_and_scroll(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic")
    hover_ref = find_ref(snap, "Hover Target")
    require_ok(mcp.call_tool("hover", {"ref": hover_ref})[0], "hover target")
    read_txt = require_ok(mcp.call_tool("read")[0], "read after hover")
    if "Hovered OK" not in read_txt:
        raise CheckFailed(f"Hover did not update status:\n{read_txt}")

    ensure_tab(mcp, srv.url("/long"))
    require_ok(mcp.call_tool("scroll", {"direction": "down", "amount": 800})[0], "scroll down")


def check_navigate_and_stale_ref(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    open_txt = require_ok(mcp.call_tool("open", {"url": srv.url("/basic")})[0], "open extra tab")
    extra_tab = parse_tab_id(open_txt)
    try:
        snap = require_ok(mcp.call_tool("snapshot", {"tab": extra_tab})[0], "snapshot extra tab")
        old_ref = find_ref(snap, "Submit Form")

        require_ok(mcp.call_tool("navigate", {"tab": extra_tab, "url": srv.url("/page2")})[0], "navigate /page2")
        click_res, _, _ = mcp.call_tool("click", {"ref": old_ref})
        if not click_res.get("isError"):
            raise CheckFailed(f"Expected stale_ref error after navigation, got: {result_text(click_res)}")
    finally:
        require_ok(mcp.call_tool("close_tab", {"tab": extra_tab})[0], "close extra tab")


def check_wait_and_spa(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/spa"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /spa")
    load_ref = find_ref(snap, "Load Async")
    require_ok(mcp.call_tool("click", {"ref": load_ref})[0], "click Load Async")
    wait_txt = require_ok(
        mcp.call_tool("wait", {"for": "text", "value": "Ready Now", "timeout_ms": 5000})[0],
        "wait Ready Now",
    )
    if "false" in wait_txt.lower() and "true" not in wait_txt.lower():
        raise CheckFailed(f"wait for Ready Now did not succeed: {wait_txt}")


def check_screenshot_viewport(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    res, _, _ = mcp.call_tool("screenshot")
    if res.get("isError"):
        raise CheckFailed(f"screenshot error: {result_text(res)}")
    b64, mime = result_image_b64(res)
    if not b64:
        raise CheckFailed(f"screenshot returned no image content: {res}")
    raw = base64.b64decode(b64)
    if not (raw.startswith(PNG_MAGIC) or raw.startswith(JPEG_MAGIC)):
        raise CheckFailed(f"screenshot bytes are neither PNG nor JPEG (mime={mime}, head={raw[:8]!r})")


def check_screenshot_options(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic for screenshot ref")
    submit_ref = find_ref(snap, "Submit Form")

    # 1. PNG format
    res_png, _, _ = mcp.call_tool("screenshot", {"format": "png"})
    require_ok(res_png, "screenshot format=png")
    b64_png, mime_png = result_image_b64(res_png)
    raw_png = base64.b64decode(b64_png) if b64_png else b""
    if not raw_png.startswith(PNG_MAGIC) or len(raw_png) < 24:
        raise CheckFailed(f"Expected PNG bytes for format=png (mime={mime_png})")
    vp_width, vp_height = struct.unpack(">II", raw_png[16:24])

    # 2. JPEG format with quality=60
    res_jpg, _, _ = mcp.call_tool("screenshot", {"format": "jpeg", "quality": 60})
    require_ok(res_jpg, "screenshot format=jpeg quality=60")
    b64_jpg, mime_jpg = result_image_b64(res_jpg)
    if not b64_jpg or not base64.b64decode(b64_jpg).startswith(JPEG_MAGIC):
        raise CheckFailed(f"Expected JPEG bytes for format=jpeg (mime={mime_jpg})")

    # 3. scale="device"
    res_dev, _, _ = mcp.call_tool("screenshot", {"scale": "device"})
    require_ok(res_dev, "screenshot scale=device")
    b64_dev, _ = result_image_b64(res_dev)
    if not b64_dev:
        raise CheckFailed("Expected image content for scale=device")

    # 4. full_page=True
    res_full, _, _ = mcp.call_tool("screenshot", {"full_page": True, "format": "jpeg"})
    require_ok(res_full, "screenshot full_page=true")
    b64_full, _ = result_image_b64(res_full)
    if not b64_full or not base64.b64decode(b64_full).startswith(JPEG_MAGIC):
        raise CheckFailed("Expected JPEG bytes for full_page=true")

    # 5. Element ref screenshot (must crop on Renderer SHM fast path, not return full viewport)
    res_ref, _, _ = mcp.call_tool("screenshot", {"ref": submit_ref, "format": "png"})
    require_ok(res_ref, "screenshot ref")
    b64_ref, _ = result_image_b64(res_ref)
    raw_ref = base64.b64decode(b64_ref) if b64_ref else b""
    if not raw_ref.startswith(PNG_MAGIC) or len(raw_ref) < 24:
        raise CheckFailed("Expected PNG bytes for ref screenshot")
    ref_width, ref_height = struct.unpack(">II", raw_ref[16:24])
    if not (0 < ref_width < vp_width and 0 < ref_height < vp_height):
        raise CheckFailed(
            f"Expected element-crop PNG ({ref_width}x{ref_height}) to be strictly smaller "
            f"than full-viewport PNG ({vp_width}x{vp_height})"
        )

    # 6. Save to disk via path
    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-ss-"))
    try:
        out_path = tmp_dir / "capture.png"
        res_path, _, _ = mcp.call_tool("screenshot", {"format": "png", "path": str(out_path)})
        require_ok(res_path, "screenshot path")
        if not out_path.exists():
            raise CheckFailed(f"Expected screenshot saved at {out_path}")
        disk_bytes = out_path.read_bytes()
        if not disk_bytes.startswith(PNG_MAGIC):
            raise CheckFailed(f"Saved screenshot at {out_path} lacks PNG magic bytes (head={disk_bytes[:8]!r})")
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)


def check_spaces_isolation(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    require_ok(mcp.call_tool("spaces")[0], "spaces")
    sw_res, _, _ = mcp.call_tool("switch_space", {"space": "nonexistent-space-xyz", "reason": "test"})
    if not sw_res.get("isError"):
        raise CheckFailed("Expected error switching to nonexistent space")
    for bad_url in ("file:///etc/hosts", "orbit://settings", "javascript:alert(1)"):
        bad_res, _, _ = mcp.call_tool("navigate", {"url": bad_url})
        if not bad_res.get("isError"):
            raise CheckFailed(f"Expected illegal URL {bad_url!r} to be refused")


def check_secret_fields_baseline(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/secrets"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /secrets")
    for secret in ("s3cr3t-pass", "987654", "4111222233334444"):
        if secret in snap:
            raise CheckFailed(f"Secret value {secret!r} leaked into snapshot:\n{snap}")


def check_cli_orbit_tools(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    for sub in ("tools", "--version"):
        done = subprocess.run(
            [str(app.cli), sub],
            capture_output=True,
            text=True,
            timeout=10,
        )
        if done.returncode != 0:
            raise CheckFailed(f"`orbit {sub}` exited {done.returncode}: {done.stderr}")


def check_cli_import_list(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    done = subprocess.run(
        [str(app.cli), "import", "list", "--json"],
        env=app.cli_env(),
        capture_output=True,
        text=True,
        timeout=15,
    )
    if done.returncode != 0:
        raise CheckFailed(
            f"`orbit import list --json` exited {done.returncode}: "
            f"stdout={done.stdout!r} stderr={done.stderr!r}"
        )
    try:
        data = json.loads(done.stdout)
    except Exception as exc:
        raise CheckFailed(f"`orbit import list --json` returned invalid JSON: {done.stdout!r}") from exc
    if not isinstance(data, dict) or not isinstance(data.get("sources"), list) or not isinstance(data.get("spaces"), list):
        raise CheckFailed(
            f"`orbit import list --json` expected {{'sources': [...], 'spaces': [...]}}, got: {data!r}"
        )


def check_toctou_click(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/toctou"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /toctou")
    ref = find_ref(snap, "Real Target")
    # Hover arms the 150ms shift; wait 220ms so #moving-btn has already moved and
    # #decoy-btn occupies the old coordinates, then click ref to verify click_node
    # re-reads fresh geometry and hits HIT_REAL (never HIT_DECOY).
    require_ok(mcp.call_tool("hover", {"ref": ref})[0], "hover /toctou")
    time.sleep(0.22)
    require_ok(mcp.call_tool("click", {"ref": ref})[0], "click /toctou")
    txt = require_ok(mcp.call_tool("read")[0], "read /toctou")
    if "HIT_REAL" not in txt or "HIT_DECOY" in txt:
        raise CheckFailed(f"TOCTOU click failed (expected HIT_REAL only): {txt!r}")


def check_viewport_snapshot_scope(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/long"))
    snap = require_ok(mcp.call_tool("snapshot", {"scope": "viewport"})[0], "snapshot viewport")
    if "Top Action" not in snap or "Bottom Action" in snap:
        raise CheckFailed("Viewport snapshot should include Top Action and exclude Bottom Action")


def check_snapshot_subtree_and_shadow(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/iframe-shadow"))
    snap_all = require_ok(
        mcp.call_tool("snapshot", {"interactive": False})[0],
        "snapshot /iframe-shadow interactive=false",
    )
    if "Iframe & Shadow DOM Fixture" not in snap_all:
        raise CheckFailed(f"interactive=false snapshot missing heading:\n{snap_all}")
    if "Shadow Action" not in snap_all:
        raise CheckFailed(f"Shadow DOM button 'Shadow Action' missing from snapshot:\n{snap_all}")
    if "Same Origin Iframe" not in snap_all:
        raise CheckFailed(f"Same-origin iframe button 'Same Origin Iframe' missing from snapshot:\n{snap_all}")

    ensure_tab(mcp, srv.url("/basic"))
    basic_snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic for subtree")
    role_ref = find_ref(basic_snap, "Role")
    sub_snap = require_ok(
        mcp.call_tool("snapshot", {"scope": "subtree", "root": role_ref})[0],
        "snapshot scope=subtree root=role_ref",
    )
    if "Role" not in sub_snap or "Hover Target" in sub_snap:
        raise CheckFailed(
            f"Subtree snapshot should include 'Role' and exclude 'Hover Target':\n{sub_snap}"
        )


def check_eval_and_fetch(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/spa"))
    eval_txt = require_ok(mcp.call_tool("eval", {"expression": "1 + 2 * 3"})[0], "eval 1+2*3")
    if "7" not in eval_txt:
        raise CheckFailed(f"eval(1 + 2 * 3) did not return 7: {eval_txt!r}")
    fetch_txt = require_ok(
        mcp.call_tool("fetch", {"url": srv.url("/api/data.json")})[0],
        "fetch /api/data.json",
    )
    if "orbit-fixture" not in fetch_txt:
        raise CheckFailed(f"fetch(/api/data.json) missing orbit-fixture: {fetch_txt!r}")


def check_console_and_network(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/spa"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /spa")
    btn_ref = find_ref(snap, "Trigger Console And Fetch")
    require_ok(mcp.call_tool("click", {"ref": btn_ref})[0], "click #log-console")
    require_ok(
        mcp.call_tool("wait", {"for": "text", "value": "Fetched: orbit-fixture", "timeout_ms": 5000})[0],
        "wait Fetched: orbit-fixture",
    )
    con_txt = require_ok(mcp.call_tool("console")[0], "console")
    if "ORBIT_CONSOLE_PROBE" not in con_txt:
        raise CheckFailed(f"console output missing ORBIT_CONSOLE_PROBE: {con_txt!r}")
    net_txt = require_ok(mcp.call_tool("network")[0], "network")
    if "/api/data.json" not in net_txt:
        raise CheckFailed(f"network output missing /api/data.json: {net_txt!r}")


def check_batch_form_flow(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic")
    ref_name = find_ref(snap, "Name")
    ref_email = find_ref(snap, "Email")
    ref_role = find_ref(snap, "Role")
    ref_submit = find_ref(snap, "Submit Form")
    require_ok(
        mcp.call_tool(
            "batch",
            {
                "steps": [
                    {"tool": "type", "args": {"ref": ref_name, "text": "BatchUser", "clear": True}},
                    {"tool": "type", "args": {"ref": ref_email, "text": "batch@orbit.dev", "clear": True}},
                    {"tool": "select", "args": {"ref": ref_role, "values": ["admin"]}},
                    {"tool": "click", "args": {"ref": ref_submit}},
                ],
                "then_snapshot": True,
            },
        )[0],
        "batch form flow",
    )
    read_txt = require_ok(mcp.call_tool("read")[0], "read after batch")
    if "Submitted: BatchUser | batch@orbit.dev | admin" not in read_txt:
        raise CheckFailed(f"Batch form submit result missing in read output:\n{read_txt}")


def check_dialog_handling(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/traps"))
    # Schedule alert asynchronously so eval returns immediately before the dialog pauses JS.
    require_ok(
        mcp.call_tool(
            "eval",
            {
                "expression": (
                    "setTimeout(() => {"
                    "  window.alert('TRAP_ALERT');"
                    "  document.getElementById('trap-out').textContent = 'ALERT_DONE';"
                    "}, 20); true"
                )
            },
        )[0],
        "schedule alert",
    )
    time.sleep(0.15)
    require_ok(mcp.call_tool("dialog", {"accept": True})[0], "accept dialog")
    require_ok(
        mcp.call_tool("wait", {"for": "text", "value": "ALERT_DONE", "timeout_ms": 5000})[0],
        "wait ALERT_DONE",
    )
    read_txt = require_ok(mcp.call_tool("read")[0], "read /traps after alert")
    if "ALERT_DONE" not in read_txt:
        raise CheckFailed(f"Expected ALERT_DONE after handling dialog: {read_txt!r}")


def check_file_chooser_guard(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/traps"))
    # Reveal the `<input type="file">` element and verify its snapshot role is `button` (not `textbox`).
    require_ok(
        mcp.call_tool(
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
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /traps")
    file_line = next((line for line in snap.splitlines() if "Direct File Input" in line), "")
    if not file_line or "textbox" in file_line:
        raise CheckFailed(
            f"Expected <input type='file'> with button role (not textbox), got line={file_line!r}\n{snap}"
        )
    find_ref(snap, "Direct File Input", role="button")

    pick_ref = find_ref(snap, "Pick File")
    require_ok(mcp.call_tool("click", {"ref": pick_ref}, timeout=10.0)[0], "click Pick File")
    eval_txt = require_ok(mcp.call_tool("eval", {"expression": "1 + 1"}, timeout=10.0)[0], "eval after file chooser")
    if "2" not in eval_txt:
        raise CheckFailed(f"eval(1+1) after file chooser click failed: {eval_txt!r}")


def check_oopif_snapshot(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/iframe-shadow"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /iframe-shadow")
    if "Cross Origin OOPIF" not in snap:
        raise CheckFailed("Cross-origin OOPIF button missing from snapshot")


def check_concurrent_4_tabs(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    pages = [
        ("/basic", "Orbit Basic Fixture"),
        ("/page2", "Orbit Page 2"),
        ("/spa", "Orbit SPA Fixture"),
        ("/long", "Orbit Long Page Fixture"),
    ]
    base_tab = ensure_tab(mcp, srv.url(pages[0][0]))
    extra_tabs: list[str] = []
    try:
        for path, _ in pages[1:]:
            open_txt = require_ok(mcp.call_tool("open", {"url": srv.url(path)})[0], f"open {path}")
            extra_tabs.append(parse_tab_id(open_txt))
        tab_ids = [base_tab, *extra_tabs]

        def snap_one(tab_id: str) -> str:
            res, _, _ = mcp.call_tool("snapshot", {"tab": tab_id})
            return require_ok(res, f"concurrent snapshot {tab_id}")

        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            futures = [pool.submit(snap_one, tid) for tid in tab_ids]
            outputs = [f.result(timeout=30.0) for f in futures]

        for (path, expected_title), out in zip(pages, outputs):
            if expected_title not in out:
                raise CheckFailed(
                    f"Concurrent snapshot for {path} missing title {expected_title!r}: {out[:300]!r}"
                )
    finally:
        for tid in extra_tabs:
            _close_tab_quietly(mcp, tid)


def check_paste_native(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    require_ok(mcp.call_tool("snapshot")[0], "snapshot /basic")
    require_ok(
        mcp.call_tool("eval", {"expression": "document.getElementById('name').focus(); true"})[0],
        "focus #name",
    )
    require_ok(mcp.call_tool("paste", {"text": "PastedByOrbit"})[0], "paste PastedByOrbit")
    val_txt = require_ok(
        mcp.call_tool("eval", {"expression": "document.getElementById('name').value"})[0],
        "read #name value",
    )
    if val_txt.strip() != "PastedByOrbit":
        raise CheckFailed(f"Expected #name value 'PastedByOrbit', got {val_txt!r}")


def check_snapshot_diff_flow(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/spa"))
    snap = require_ok(mcp.call_tool("snapshot", {"scope": "full"})[0], "full snapshot /spa")
    load_ref = find_ref(snap, "Load Async")
    require_ok(mcp.call_tool("click", {"ref": load_ref})[0], "click Load Async")
    require_ok(
        mcp.call_tool("wait", {"for": "text", "value": "Ready Now", "timeout_ms": 5000})[0],
        "wait Ready Now",
    )
    diff_txt = require_ok(
        mcp.call_tool("snapshot", {"scope": "full", "diff": True})[0],
        "diff snapshot /spa",
    )
    if "[diff:" not in diff_txt or "Ready Now" not in diff_txt:
        raise CheckFailed(f"Expected '[diff:' and 'Ready Now' in diff snapshot, got:\n{diff_txt}")


def check_renderer_tamper_proof(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/tamper"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /tamper")
    if "Survive Tamper" not in snap:
        raise CheckFailed(f"Expected 'Survive Tamper' in /tamper snapshot:\n{snap}")
    if "top-secret-999" in snap:
        raise CheckFailed(f"Secret password value leaked in /tamper snapshot:\n{snap}")
    btn_ref = find_ref(snap, "Survive Tamper")
    require_ok(mcp.call_tool("click", {"ref": btn_ref})[0], "click Survive Tamper")
    read_txt = require_ok(mcp.call_tool("read")[0], "read /tamper after click")
    if "TAMPER_CLICKED" not in read_txt:
        raise CheckFailed(f"Expected 'TAMPER_CLICKED' in /tamper read output:\n{read_txt}")


def check_snapshot_cache_hit(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/large"))
    res1, _, _ = mcp.call_tool("snapshot")
    snap1 = require_ok(res1, "snapshot /large #1")
    res2, ms2, _ = mcp.call_tool("snapshot")
    snap2 = require_ok(res2, "snapshot /large #2")
    if snap1 != snap2:
        raise CheckFailed("Second consecutive snapshot on unchanged /large differed from first")
    if ms2 >= 50.0:
        raise CheckFailed(f"Cached snapshot on /large took {ms2:.2f}ms (expected < 50ms)")
    diff_txt = require_ok(
        mcp.call_tool("snapshot", {"diff": True})[0],
        "snapshot /large diff=True",
    )
    if "(no changes since last snapshot)" not in diff_txt:
        raise CheckFailed(f"Expected '(no changes since last snapshot)' on cached diff, got:\n{diff_txt}")


def check_hand_off_and_release(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    with app.mcp_client() as mcp2:
        mcp2.initialize(client_name="orbit-harness-handoff")
        require_ok(mcp2.call_tool("open", {"url": srv.url("/basic")})[0], "handoff open /basic")
        snap = require_ok(mcp2.call_tool("snapshot")[0], "handoff snapshot /basic")
        submit_ref = find_ref(snap, "Submit Form")

        require_ok(
            mcp2.call_tool("hand_off", {"reason": "test handoff"})[0],
            "hand_off",
        )
        click_res, _, _ = mcp2.call_tool("click", {"ref": submit_ref})
        if not click_res.get("isError"):
            raise CheckFailed(f"Expected paused error after hand_off, got: {result_text(click_res)!r}")
        if "paused" not in result_text(click_res).lower():
            raise CheckFailed(f"Expected 'paused' in error after hand_off, got: {result_text(click_res)!r}")

    with app.mcp_client() as mcp3:
        mcp3.initialize(client_name="orbit-harness-release")
        require_ok(mcp3.call_tool("open", {"url": srv.url("/basic")})[0], "release open /basic")
        require_ok(mcp3.call_tool("release", {"summary": "done"})[0], "release")


def check_script_control_flow(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    basic_url = srv.url("/basic")
    spa_url = srv.url("/spa")
    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-script-fs-"))
    json_path = str(tmp_dir / "state.json")
    try:
        code = f"""
const basicUrl = {json.dumps(basic_url)};
const spaUrl = {json.dumps(spa_url)};
const jsonPath = {json.dumps(json_path)};
const page = await orbit.open(basicUrl);
const visited = [];
let caught = false;
let errorCode = "";
let isOrbitError = false;
let formSubmitted = "";
let spaInfo = null;
let fsRoundtrip = null;
try {{
  for (const target of [
    {{ path: "/basic", url: basicUrl }},
    {{ path: "/spa", url: spaUrl }},
  ]) {{
    await page.goto(target.url);
    visited.push(target.path);
    const snap = await page.snapshot();
    if (target.path === "/basic") {{
      const refName = findRef(snap, "Name");
      const refEmail = findRef(snap, "Email");
      const refRole = findRef(snap, "Role");
      const refSubmit = findRef(snap, "Submit Form");
      await page.fill(refName, "ScriptUser");
      await page.fill(refEmail, "script@orbit.dev");
      await page.select(refRole, ["admin"]);
      await page.click(refSubmit);
      formSubmitted = await page.read();
    }} else {{
      try {{
        await page.click("e999999");
      }} catch (err) {{
        caught = true;
        isOrbitError = err instanceof OrbitError;
        errorCode = (err && err.code) ? String(err.code) : "";
      }}
      spaInfo = await page.eval(
        (prefix) => ({{
          title: document.title,
          tag: prefix + ":" + document.querySelectorAll("button").length,
        }}),
        "spa"
      );
    }}
  }}
  fs.writeJson(jsonPath, {{ ok: true, visited }});
  fsRoundtrip = fs.readJson(jsonPath);
  return {{ formSubmitted, caught, isOrbitError, errorCode, visited, spaInfo, fsRoundtrip }};
}} finally {{
  const tabs = await orbit.tabs();
  if (tabs.length > 1) {{
    await page.close();
  }}
}}
"""
        txt = require_ok(mcp.call_tool("script", {"code": code})[0], "script-control-flow")
        try:
            data = json.loads(txt)
        except Exception as exc:
            raise CheckFailed(f"script-control-flow did not return JSON: {txt!r}") from exc
        if "Submitted: ScriptUser | script@orbit.dev | admin" not in data.get("formSubmitted", ""):
            raise CheckFailed(f"Unexpected formSubmitted: {data!r}")
        if data.get("caught") is not True or data.get("isOrbitError") is not True or not data.get("errorCode"):
            raise CheckFailed(f"Expected OrbitError with non-empty code on invalid ref: {data!r}")
        if data.get("visited") != ["/basic", "/spa"]:
            raise CheckFailed(f"Unexpected visited paths: {data!r}")
        spa_info = data.get("spaInfo") or {}
        if spa_info.get("title") != "Orbit SPA Fixture" or not str(spa_info.get("tag", "")).startswith("spa:"):
            raise CheckFailed(f"Unexpected spaInfo from page.eval(fn): {data!r}")
        if data.get("fsRoundtrip") != {"ok": True, "visited": ["/basic", "/spa"]}:
            raise CheckFailed(f"Unexpected fs.writeJson/readJson roundtrip: {data!r}")
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)


def check_script_parallel_tabs(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    urls = [srv.url(p) for p in ("/basic", "/page2", "/spa", "/long")]
    code = f"""
const urls = {json.dumps(urls)};
const pages = [];
try {{
  for (const url of urls) {{
    pages.push(await orbit.open(url));
  }}
  const snaps = await Promise.all(pages.map((p) => p.snapshot()));
  return {{
    count: snaps.length,
    distinct: new Set(snaps).size,
    hasBasic: snaps[0].includes("Orbit Basic Fixture"),
    hasPage2: snaps[1].includes("Orbit Page 2"),
    hasSpa: snaps[2].includes("Orbit SPA Fixture"),
    hasLong: snaps[3].includes("Orbit Long Page Fixture"),
  }};
}} finally {{
  for (const p of pages) {{
    const tabs = await orbit.tabs();
    if (tabs.length > 1) {{
      await p.close();
    }}
  }}
}}
"""
    txt = require_ok(mcp.call_tool("script", {"code": code})[0], "script-parallel-tabs")
    try:
        data = json.loads(txt)
    except Exception as exc:
        raise CheckFailed(f"script-parallel-tabs did not return JSON: {txt!r}") from exc
    if (
        data.get("count") != 4
        or data.get("distinct") != 4
        or not data.get("hasBasic")
        or not data.get("hasPage2")
        or not data.get("hasSpa")
        or not data.get("hasLong")
    ):
        raise CheckFailed(f"Unexpected parallel tabs result: {data!r}")


def check_script_session_persist(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/basic"))
    basic_url = srv.url("/basic")
    opened_tab: str | None = None
    try:
        code1 = f"""
const p = await orbit.open({json.dumps(basic_url)});
const count = 41;
({{ tab: p.id, count }})
"""
        txt1 = require_ok(
            mcp.call_tool("script", {"code": code1, "session": "e2e-persist"})[0],
            "script-session-persist #1",
        )
        data1 = json.loads(txt1)
        opened_tab = data1.get("tab")
        if data1.get("count") != 41 or not opened_tab:
            raise CheckFailed(f"Unexpected session call #1 result: {data1!r}")

        code2 = """
const snap = await p.snapshot();
({ next: count + 1, hasName: snap.includes("Name") })
"""
        txt2 = require_ok(
            mcp.call_tool("script", {"code": code2, "session": "e2e-persist"})[0],
            "script-session-persist #2",
        )
        data2 = json.loads(txt2)
        if data2.get("next") != 42 or data2.get("hasName") is not True:
            raise CheckFailed(f"Unexpected session call #2 result: {data2!r}")

        txt3 = require_ok(
            mcp.call_tool(
                "script",
                {"code": "({ typeOfCount: typeof count })", "session": "e2e-persist", "reset": True},
            )[0],
            "script-session-persist reset",
        )
        data3 = json.loads(txt3)
        if data3.get("typeOfCount") != "undefined":
            raise CheckFailed(f"Expected count to be undefined after reset, got: {data3!r}")
    finally:
        if opened_tab:
            _close_tab_quietly(mcp, opened_tab)


def check_script_timeout_loop(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    res, elapsed_ms, _ = mcp.call_tool(
        "script",
        {"code": "while (true) {}", "session": "e2e-timeout", "timeout_ms": 400},
        timeout=10.0,
    )
    if not res.get("isError"):
        raise CheckFailed(f"Expected infinite loop to fail with timeout, got: {result_text(res)!r}")
    err_txt = result_text(res).lower()
    if "timed out" not in err_txt and "timeout" not in err_txt:
        raise CheckFailed(f"Expected timeout error message, got: {result_text(res)!r}")
    if elapsed_ms >= 2500.0:
        raise CheckFailed(f"Timeout abort took {elapsed_ms:.1f}ms (expected < 2500ms)")

    rec_res, _, _ = mcp.call_tool(
        "script",
        {"code": "1 + 1", "session": "e2e-timeout"},
        timeout=10.0,
    )
    rec_txt = require_ok(rec_res, "script-timeout-loop recovery")
    if rec_txt.strip() != "2":
        raise CheckFailed(f"Expected recovery call to return 2, got: {rec_txt!r}")


def check_script_cli_run(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    env = app.cli_env()

    # 1. Inline -e expression
    one_shot = subprocess.run(
        [str(app.cli), "run", "-e", "1 + 2"],
        env=env,
        capture_output=True,
        text=True,
        timeout=15,
    )
    if one_shot.returncode != 0 or "3" not in one_shot.stdout:
        raise CheckFailed(
            f"`orbit run -e '1 + 2'` failed (rc={one_shot.returncode}): "
            f"stdout={one_shot.stdout!r} stderr={one_shot.stderr!r}"
        )

    # 2. File execution: `orbit run <file>`
    tmp_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-cli-run-"))
    try:
        script_file = tmp_dir / "calc.js"
        script_file.write_text("const a = 6; a * 7\n", encoding="utf-8")
        from_file = subprocess.run(
            [str(app.cli), "run", str(script_file)],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if from_file.returncode != 0 or "42" not in from_file.stdout:
            raise CheckFailed(
                f"`orbit run <file>` failed (rc={from_file.returncode}): "
                f"stdout={from_file.stdout!r} stderr={from_file.stderr!r}"
            )
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)

    # 3. Stdin pipe: `orbit run`
    from_stdin = subprocess.run(
        [str(app.cli), "run"],
        input="20 + 22\n",
        env=env,
        capture_output=True,
        text=True,
        timeout=15,
    )
    if from_stdin.returncode != 0 or "42" not in from_stdin.stdout:
        raise CheckFailed(
            f"`orbit run` stdin pipe failed (rc={from_stdin.returncode}): "
            f"stdout={from_stdin.stdout!r} stderr={from_stdin.stderr!r}"
        )

    # 4. Persistent session + `orbit session list --json` + `orbit call script` with session
    close_done: subprocess.CompletedProcess[str] | None = None
    try:
        s1 = subprocess.run(
            [str(app.cli), "run", "--session", "cli-e2e", "-e", "const x = 10; x"],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if s1.returncode != 0 or "10" not in s1.stdout:
            raise CheckFailed(
                f"`orbit run --session cli-e2e` #1 failed (rc={s1.returncode}): "
                f"stdout={s1.stdout!r} stderr={s1.stderr!r}"
            )
        s2 = subprocess.run(
            [str(app.cli), "run", "--session", "cli-e2e", "-e", "x + 5"],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if s2.returncode != 0 or "15" not in s2.stdout:
            raise CheckFailed(
                f"`orbit run --session cli-e2e` #2 failed (rc={s2.returncode}): "
                f"stdout={s2.stdout!r} stderr={s2.stderr!r}"
            )

        listed = subprocess.run(
            [str(app.cli), "session", "list", "--json"],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if listed.returncode != 0:
            raise CheckFailed(
                f"`orbit session list --json` failed (rc={listed.returncode}): {listed.stderr!r}"
            )
        try:
            sessions_json = json.loads(listed.stdout)
        except Exception as exc:
            raise CheckFailed(f"`orbit session list --json` returned invalid JSON: {listed.stdout!r}") from exc
        if "cli-e2e" not in json.dumps(sessions_json):
            raise CheckFailed(f"`orbit session list --json` missing 'cli-e2e': {sessions_json!r}")

        call_script = subprocess.run(
            [
                str(app.cli),
                "call",
                "script",
                json.dumps({"code": "x + 20", "session": "cli-e2e"}),
            ],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if call_script.returncode != 0 or "30" not in call_script.stdout:
            raise CheckFailed(
                f"`orbit call script` with session failed (rc={call_script.returncode}): "
                f"stdout={call_script.stdout!r} stderr={call_script.stderr!r}"
            )
    finally:
        close_done = subprocess.run(
            [str(app.cli), "session", "close", "cli-e2e"],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
    if close_done is None or close_done.returncode != 0:
        raise CheckFailed(
            f"`orbit session close cli-e2e` failed: "
            f"rc={close_done.returncode if close_done else None} stderr={close_done.stderr if close_done else ''!r}"
        )


def check_stealth_integrity(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    ensure_tab(mcp, srv.url("/stealth"))
    snap = require_ok(mcp.call_tool("snapshot")[0], "snapshot /stealth")
    btn_ref = find_ref(snap, "Run Stealth Action")
    require_ok(mcp.call_tool("click", {"ref": btn_ref})[0], "click Run Stealth Action")
    require_ok(
        mcp.call_tool("wait", {"for": "text", "value": "STEALTH_ACTION_OK", "timeout_ms": 5000})[0],
        "wait STEALTH_ACTION_OK",
    )
    read_txt = require_ok(mcp.call_tool("read")[0], "read /stealth")
    if "STEALTH_ACTION_OK" not in read_txt:
        raise CheckFailed(f"Expected 'STEALTH_ACTION_OK' in /stealth read output:\n{read_txt}")

    audit_txt = require_ok(
        mcp.call_tool("eval", {"expression": "window.runStealthAudit()"})[0],
        "eval window.runStealthAudit()",
    )
    try:
        audit = json.loads(audit_txt)
    except Exception as exc:
        raise CheckFailed(f"window.runStealthAudit() did not return valid JSON: {audit_txt!r}") from exc
    if not isinstance(audit, dict):
        raise CheckFailed(f"Expected JSON object from window.runStealthAudit(), got: {audit!r}")

    if audit.get("webdriver") is not False:
        raise CheckFailed(f"Expected webdriver=False, got: {audit!r}")
    if audit.get("leakPrepare") is not False:
        raise CheckFailed(f"Error.prepareStackTrace leak detected: {audit!r}")
    if audit.get("leakErrorStack") is not False:
        raise CheckFailed(f"Error.stack getter leak detected: {audit!r}")
    if audit.get("suspectGlobals") != []:
        raise CheckFailed(f"Unexpected suspect globals on window: {audit.get('suspectGlobals')!r}")

    screen = audit.get("screen") or {}
    win = audit.get("win") or {}
    if screen.get("colorDepth") != 24:
        raise CheckFailed(f"Expected screen.colorDepth == 24, got: {screen!r}")
    if not (
        isinstance(screen.get("availH"), (int, float))
        and isinstance(screen.get("h"), (int, float))
        and screen["availH"] < screen["h"]
    ):
        raise CheckFailed(f"Expected screen.availH < screen.h, got: {screen!r}")
    if not (
        isinstance(screen.get("w"), (int, float))
        and isinstance(win.get("innerW"), (int, float))
        and screen["w"] >= win["innerW"]
        and isinstance(screen.get("h"), (int, float))
        and isinstance(win.get("innerH"), (int, float))
        and screen["h"] >= win["innerH"]
    ):
        raise CheckFailed(
            f"Expected screen.w >= win.innerW and screen.h >= win.innerH, got screen={screen!r} win={win!r}"
        )
    if not (
        isinstance(win.get("outerH"), (int, float))
        and isinstance(win.get("innerH"), (int, float))
        and win["outerH"] > win["innerH"]
    ):
        raise CheckFailed(f"Expected win.outerH > win.innerH, got: {win!r}")
    if not (isinstance(audit.get("pluginsLen"), int) and audit["pluginsLen"] > 0):
        raise CheckFailed(f"Expected pluginsLen > 0, got: {audit!r}")
    if not (isinstance(audit.get("languagesLen"), int) and audit["languagesLen"] > 0):
        raise CheckFailed(f"Expected languagesLen > 0, got: {audit!r}")
    if audit.get("hasChrome") is not True:
        raise CheckFailed(f"Expected hasChrome is True, got: {audit!r}")

    con_txt = require_ok(mcp.call_tool("console")[0], "console /stealth")
    if "STEALTH_CONSOLE_OK" not in con_txt:
        raise CheckFailed(f"console output missing STEALTH_CONSOLE_OK: {con_txt!r}")


def _default_space_id(profile_dir: pathlib.Path) -> str:
    for filename in ("ui-preferences.json", "prefs.json"):
        path = profile_dir / filename
        if not path.exists():
            continue
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            continue
        if not isinstance(data, dict):
            continue
        spaces = data.get("spaces")
        if isinstance(spaces, list) and spaces:
            idx = data.get("current_space", 0)
            if isinstance(idx, int) and 0 <= idx < len(spaces):
                entry = spaces[idx]
                if isinstance(entry, dict) and entry.get("id") is not None:
                    return str(entry["id"])
            first = spaces[0]
            if isinstance(first, dict) and first.get("id") is not None:
                return str(first["id"])
    return "1"


def check_take_over_human_window(app: OrbitAppRunner, mcp: McpClient, srv: FixtureServer) -> None:
    profile_dir = app.home / "Library/Application Support/Orbit Browser"
    space_id = _default_space_id(profile_dir)

    # Step 1: default NoAccess space must refuse take_over.
    with app.mcp_client() as mcp_refuse:
        mcp_refuse.initialize(client_name="orbit-harness-takeover-refuse")
        refuse_res, _, _ = mcp_refuse.call_tool(
            "take_over", {"reason": "Verify refusal on NoAccess space"}
        )
        refuse_txt = result_text(refuse_res)
        if not refuse_res.get("isError") or "refused" not in refuse_txt.lower():
            raise CheckFailed(
                f"Expected take_over refusal on NoAccess space, got isError={refuse_res.get('isError')!r} text={refuse_txt!r}"
            )

    # Step 2: allow the default space in a throwaway agent-access.json and verify full native NSView lifecycle.
    access_path = profile_dir / "agent-access.json"
    had_access = access_path.exists()
    prev_access = access_path.read_bytes() if had_access else None
    try:
        access_payload = {"version": 1, "spaces": {space_id: "allowed"}}
        access_path.write_text(json.dumps(access_payload, indent=2), encoding="utf-8")
        # Bump mtime forward slightly so AccessCache always sees a distinct mtime.
        now = time.time() + 2.0
        os.utime(access_path, (now, now))

        with app.mcp_client() as mcp_take:
            mcp_take.initialize(client_name="orbit-harness-takeover")
            require_ok(
                mcp_take.call_tool("take_over", {"reason": "Inspect native NSView window"})[0],
                "take_over allowed space",
            )

            tabs_txt = require_ok(mcp_take.call_tool("tabs")[0], "take_over tabs")
            pre_existing_tabs = list(dict.fromkeys(re.findall(r"\b((?:w\d+-)?t\d+)\b", tabs_txt)))

            open_txt = require_ok(
                mcp_take.call_tool("open", {"url": srv.url("/basic"), "new_tab": True})[0],
                "take_over open /basic",
            )
            agent_tab = parse_tab_id(open_txt)

            # Snapshot (Renderer SHM on native NSView) + form interaction + read.
            snap = require_ok(
                mcp_take.call_tool("snapshot", {"tab": agent_tab})[0],
                "take_over snapshot /basic",
            )
            ref_name = find_ref(snap, "Name")
            ref_email = find_ref(snap, "Email")
            ref_role = find_ref(snap, "Role")
            ref_submit = find_ref(snap, "Submit Form")

            require_ok(
                mcp_take.call_tool("type", {"ref": ref_name, "text": "Ada", "clear": True})[0],
                "take_over type name",
            )
            require_ok(
                mcp_take.call_tool("type", {"ref": ref_email, "text": "ada@orbit.dev", "clear": True})[0],
                "take_over type email",
            )
            require_ok(
                mcp_take.call_tool("select", {"ref": ref_role, "values": ["admin"]})[0],
                "take_over select role",
            )
            require_ok(
                mcp_take.call_tool("click", {"ref": ref_submit})[0],
                "take_over click submit",
            )
            read_txt = require_ok(
                mcp_take.call_tool("read", {"tab": agent_tab})[0],
                "take_over read after submit",
            )
            if "Submitted: Ada | ada@orbit.dev | admin" not in read_txt:
                raise CheckFailed(
                    f"take_over form submit result missing in read output:\n{read_txt}"
                )

            # Screenshot (CDP fallback on native NSView).
            ss_res, _, _ = mcp_take.call_tool("screenshot", {"tab": agent_tab})
            require_ok(ss_res, "take_over screenshot")
            b64, mime = result_image_b64(ss_res)
            if not b64:
                raise CheckFailed(f"take_over screenshot returned no image content: {ss_res}")
            raw = base64.b64decode(b64)
            if not (raw.startswith(PNG_MAGIC) or raw.startswith(JPEG_MAGIC)):
                raise CheckFailed(
                    f"take_over screenshot bytes are neither PNG nor JPEG (mime={mime}, head={raw[:8]!r})"
                )

            # switch_space must be refused on a borrowed human window.
            sw_res, _, _ = mcp_take.call_tool(
                "switch_space", {"space": "agents", "reason": "should refuse"}
            )
            sw_txt = result_text(sw_res)
            if not sw_res.get("isError") or "refused" not in sw_txt.lower():
                raise CheckFailed(
                    f"Expected switch_space refusal on taken-over window, got isError={sw_res.get('isError')!r} text={sw_txt!r}"
                )

            # Opening a popup/new tab via window.open inside the borrowed human window
            # must appear in `tabs` and be closeable as an agent-owned tab.
            tabs_before_popup_txt = require_ok(
                mcp_take.call_tool("tabs")[0], "take_over tabs before popup"
            )
            tabs_before_popup = set(re.findall(r"\b((?:w\d+-)?t\d+)\b", tabs_before_popup_txt))
            popup_url = srv.url("/page2")
            require_ok(
                mcp_take.call_tool(
                    "eval",
                    {
                        "tab": agent_tab,
                        "expression": f"Boolean(window.open({json.dumps(popup_url)}, '_blank'))",
                    },
                )[0],
                "take_over window.open popup",
            )
            popup_tab: str | None = None
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                tabs_after_txt = require_ok(
                    mcp_take.call_tool("tabs")[0], "take_over tabs after popup"
                )
                new_tabs = [
                    t
                    for t in dict.fromkeys(re.findall(r"\b((?:w\d+-)?t\d+)\b", tabs_after_txt))
                    if t not in tabs_before_popup
                ]
                if new_tabs:
                    popup_tab = new_tabs[0]
                    break
                time.sleep(0.05)
            if not popup_tab:
                raise CheckFailed(
                    f"Expected window.open({popup_url!r}, '_blank') inside taken-over window "
                    "to create a new tab visible in `tabs`"
                )
            require_ok(
                mcp_take.call_tool("close_tab", {"tab": popup_tab})[0],
                "take_over close popup tab",
            )

            # Pre-existing human tabs must be protected from close_tab.
            human_tabs = [t for t in pre_existing_tabs if t != agent_tab]
            if human_tabs:
                human_tab = human_tabs[0]
                close_human_res, _, _ = mcp_take.call_tool("close_tab", {"tab": human_tab})
                close_human_txt = result_text(close_human_res)
                if not close_human_res.get("isError") or "refused" not in close_human_txt.lower():
                    raise CheckFailed(
                        f"Expected close_tab refusal on human tab {human_tab}, got isError={close_human_res.get('isError')!r} text={close_human_txt!r}"
                    )

            # Agent-opened tab can be closed.
            require_ok(
                mcp_take.call_tool("close_tab", {"tab": agent_tab})[0],
                "take_over close agent tab",
            )

            # Release detaches without closing the human window.
            require_ok(
                mcp_take.call_tool("release", {"summary": "done"})[0],
                "take_over release",
            )

        # Second fresh MCP client proves the human Space returned to User ownership
        # and stayed open with its pre-existing user tabs intact after release.
        with app.mcp_client() as mcp_verify:
            mcp_verify.initialize(client_name="orbit-harness-takeover-verify")
            require_ok(
                mcp_verify.call_tool(
                    "take_over", {"reason": "Verify human window stayed open"}
                )[0],
                "take_over second attach",
            )
            verify_tabs_txt = require_ok(
                mcp_verify.call_tool("tabs")[0], "take_over second tabs"
            )
            for human_tab in human_tabs:
                if human_tab not in verify_tabs_txt:
                    raise CheckFailed(
                        f"Expected pre-existing user tab {human_tab} to survive release, "
                        f"got tabs:\n{verify_tabs_txt}"
                    )
            require_ok(
                mcp_verify.call_tool("release", {"summary": "verified"})[0],
                "take_over second release",
            )
    finally:
        if had_access and prev_access is not None:
            access_path.write_bytes(prev_access)
        else:
            try:
                access_path.unlink()
            except FileNotFoundError:
                pass


CheckFn = Callable[[OrbitAppRunner, McpClient, FixtureServer], None]

ALL_CHECKS: list[tuple[str, CheckFn]] = [
    ("mcp-handshake", check_mcp_handshake),
    ("open-and-tabs", check_open_and_tabs),
    ("snapshot-basic", check_snapshot_basic),
    ("form-interaction", check_form_interaction),
    ("press-and-keys", check_press_and_keys),
    ("hover-and-scroll", check_hover_and_scroll),
    ("navigate-and-stale-ref", check_navigate_and_stale_ref),
    ("wait-and-spa", check_wait_and_spa),
    ("screenshot-viewport", check_screenshot_viewport),
    ("screenshot-options", check_screenshot_options),
    ("spaces-isolation", check_spaces_isolation),
    ("secret-fields-baseline", check_secret_fields_baseline),
    ("cli-orbit-tools", check_cli_orbit_tools),
    ("cli-import-list", check_cli_import_list),
    ("toctou-click", check_toctou_click),
    ("viewport-snapshot-scope", check_viewport_snapshot_scope),
    ("snapshot-subtree-and-shadow", check_snapshot_subtree_and_shadow),
    ("eval-and-fetch", check_eval_and_fetch),
    ("console-and-network", check_console_and_network),
    ("batch-form-flow", check_batch_form_flow),
    ("dialog-handling", check_dialog_handling),
    ("file-chooser-guard", check_file_chooser_guard),
    ("oopif-snapshot", check_oopif_snapshot),
    ("concurrent-4-tabs", check_concurrent_4_tabs),
    ("paste-native", check_paste_native),
    ("snapshot-diff-flow", check_snapshot_diff_flow),
    ("renderer-tamper-proof", check_renderer_tamper_proof),
    ("snapshot-cache-hit", check_snapshot_cache_hit),
    ("hand-off-and-release", check_hand_off_and_release),
    ("script-control-flow", check_script_control_flow),
    ("script-parallel-tabs", check_script_parallel_tabs),
    ("script-session-persist", check_script_session_persist),
    ("script-timeout-loop", check_script_timeout_loop),
    ("script-cli-run", check_script_cli_run),
    ("stealth-integrity", check_stealth_integrity),
    ("take-over-human-window", check_take_over_human_window),
]


def run_tests(args: argparse.Namespace) -> int:
    if args.list:
        for name, _ in ALL_CHECKS:
            print(name)
        return 0

    only = set(args.only or [])
    skip = set(args.skip or [])
    keep_scratch = bool(getattr(args, "keep_scratch", False))
    verbose = bool(getattr(args, "verbose", False))
    created_temp_out = not bool(args.out)
    if args.out:
        out_dir = pathlib.Path(args.out)
        out_dir.mkdir(parents=True, exist_ok=True)
    else:
        out_dir = pathlib.Path(tempfile.mkdtemp(prefix="orbit-agent-test-"))

    results: list[tuple[str, str, float, str]] = []
    had_failure = True
    cleaned_up = False
    try:
        try:
            with FixtureServer() as srv, OrbitAppRunner(args.bundle, out_dir, keep_scratch=keep_scratch) as app:
                with app.mcp_client() as mcp:
                    mcp.initialize()
                    for name, fn in ALL_CHECKS:
                        if only and name not in only:
                            continue
                        if name in skip:
                            results.append((name, SKIPPED, 0.0, "skipped by --skip"))
                            continue
                        t0 = time.perf_counter()
                        detail = ""
                        try:
                            fn(app, mcp, srv)
                            elapsed = (time.perf_counter() - t0) * 1000.0
                            status = OK
                        except Exception as exc:
                            elapsed = (time.perf_counter() - t0) * 1000.0
                            detail = str(exc).splitlines()[0] if str(exc) else exc.__class__.__name__
                            status = FAILED
                            if verbose:
                                traceback.print_exc()
                        results.append((name, status, elapsed, detail))
                        print(f"[{status:<5}] {name:<28} {elapsed:7.1f}ms  {detail}")
        except HarnessError as exc:
            print(f"HARNESS ERROR: {exc}", file=sys.stderr)
            return 2

        counts = {s: sum(1 for _, st, _, _ in results if st == s) for s in (OK, FAILED, SKIPPED)}
        had_failure = counts[FAILED] > 0

        report = {
            "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "mode": "test",
            "summary": counts,
            "checks": [
                {
                    "name": name,
                    "status": status,
                    "elapsed_ms": round(elapsed, 2),
                    "detail": detail,
                }
                for name, status, elapsed, detail in results
            ],
        }
        (out_dir / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    finally:
        if created_temp_out and not keep_scratch and not had_failure:
            shutil.rmtree(out_dir, ignore_errors=True)
            cleaned_up = True

    log_note = " (logs cleaned up)" if cleaned_up else f" (logs: {out_dir})"
    print(
        f"\nSummary: ok={counts[OK]} FAIL={counts[FAILED]} "
        f"skip={counts[SKIPPED]}{log_note}"
    )
    if counts[FAILED] > 0:
        return 1
    return 0
