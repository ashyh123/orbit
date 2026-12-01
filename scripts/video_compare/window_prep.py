#!/usr/bin/env python3
"""Window inspection and positioning helper for Orbit Browser and Ego-Lite on macOS.

Uses native macOS Accessibility (AXUIElement) + AppKit via a cached Swift helper binary
so it works cleanly whenever AXIsProcessTrusted() is true (without requiring osascript
AppleEvents permission to System Events).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

PROCESS_MAP: dict[str, str] = {
    "orbit": "orbit-browser",
    "egolite": "ego lite",
}

APP_MATCH_NAMES: dict[str, list[str]] = {
    "orbit": ["orbit-browser", "orbit browser"],
    "egolite": ["ego lite"],
}

SINGLE_RECT: dict[str, int] = {"x": 0, "y": 40, "w": 960, "h": 920}
SPLIT_RECTS: dict[str, dict[str, int]] = {
    "orbit": {"x": 0, "y": 40, "w": 960, "h": 920},
    "egolite": {"x": 960, "y": 40, "w": 960, "h": 920},
}

ACCESSIBILITY_HINT = (
    "缺少 macOS 辅助功能权限（Accessibility）。"
    "请前往：系统设置 › 隐私与安全性 › 辅助功能，勾选当前终端或运行脚本的应用后重试。"
)

_SWIFT_HELPER_SRC = r'''
import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

struct WinInfo: Codable {
    var index: Int
    var title: String
    var x: Int
    var y: Int
    var w: Int
    var h: Int
    var fullscreen: Bool
}

func getAttr(_ elem: AXUIElement, _ attr: String) -> AnyObject? {
    var val: AnyObject?
    let err = AXUIElementCopyAttributeValue(elem, attr as CFString, &val)
    return err == .success ? val : nil
}

func getPoint(_ elem: AXUIElement, _ attr: String) -> CGPoint? {
    guard let raw = getAttr(elem, attr), CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    var pt = CGPoint.zero
    if AXValueGetValue(raw as! AXValue, .cgPoint, &pt) { return pt }
    return nil
}

func getSize(_ elem: AXUIElement, _ attr: String) -> CGSize? {
    guard let raw = getAttr(elem, attr), CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    var sz = CGSize.zero
    if AXValueGetValue(raw as! AXValue, .cgSize, &sz) { return sz }
    return nil
}

func setPoint(_ elem: AXUIElement, _ attr: String, _ pt: CGPoint) {
    var p = pt
    if let val = AXValueCreate(.cgPoint, &p) {
        AXUIElementSetAttributeValue(elem, attr as CFString, val)
    }
}

func setSize(_ elem: AXUIElement, _ attr: String, _ sz: CGSize) {
    var s = sz
    if let val = AXValueCreate(.cgSize, &s) {
        AXUIElementSetAttributeValue(elem, attr as CFString, val)
    }
}

func findApp(names: [String]) -> NSRunningApplication? {
    let lowered = Set(names.map { $0.lowercased() })
    let matches = NSWorkspace.shared.runningApplications.filter { app in
        let loc = (app.localizedName ?? "").lowercased()
        let exe = (app.executableURL?.lastPathComponent ?? "").lowercased()
        return lowered.contains(loc) || lowered.contains(exe)
    }
    if let reg = matches.first(where: { $0.activationPolicy == .regular }) {
        return reg
    }
    return matches.first
}

func getWindows(_ app: NSRunningApplication) -> [(AXUIElement, WinInfo)] {
    let axApp = AXUIElementCreateApplication(app.processIdentifier)
    guard let arr = getAttr(axApp, kAXWindowsAttribute) as? [AXUIElement] else { return [] }
    var out: [(AXUIElement, WinInfo)] = []
    for (i, w) in arr.enumerated() {
        let title = (getAttr(w, kAXTitleAttribute) as? String) ?? ""
        let pos = getPoint(w, kAXPositionAttribute) ?? .zero
        let sz = getSize(w, kAXSizeAttribute) ?? .zero
        let fs = (getAttr(w, "AXFullScreen") as? Bool) ?? false
        if sz.width < 50 || sz.height < 50 { continue }
        let info = WinInfo(
            index: out.count + 1,
            title: title,
            x: Int(pos.x.rounded()),
            y: Int(pos.y.rounded()),
            w: Int(sz.width.rounded()),
            h: Int(sz.height.rounded()),
            fullscreen: fs
        )
        _ = i
        out.append((w, info))
    }
    return out
}

func selectWindowViaMenu(_ app: NSRunningApplication, titleSub: String?) -> Bool {
    let needle = titleSub?.lowercased()
    let axApp = AXUIElementCreateApplication(app.processIdentifier)
    guard let mbObj = getAttr(axApp, kAXMenuBarAttribute),
          let menus = getAttr(mbObj as! AXUIElement, kAXChildrenAttribute) as? [AXUIElement] else {
        return false
    }
    for m in menus {
        let mTitle = (getAttr(m, kAXTitleAttribute) as? String) ?? ""
        if mTitle == "Window" || mTitle == "窗口" {
            guard let subArr = getAttr(m, kAXChildrenAttribute) as? [AXUIElement],
                  let menu = subArr.first,
                  let items = getAttr(menu, kAXChildrenAttribute) as? [AXUIElement] else {
                continue
            }
            if let needle = needle, !needle.isEmpty {
                for mi in items {
                    let it = (getAttr(mi, kAXTitleAttribute) as? String) ?? ""
                    if !it.isEmpty && it.lowercased().contains(needle) {
                        app.activate()
                        AXUIElementPerformAction(mi, kAXPressAction as CFString)
                        Thread.sleep(forTimeInterval: 0.8)
                        return true
                    }
                }
            }
            // Fallback: pick the last non-empty window item at bottom of Window menu
            for mi in items.reversed() {
                let it = (getAttr(mi, kAXTitleAttribute) as? String) ?? ""
                if !it.isEmpty && it != "Bring All to Front" && it != "前置全部窗口" && it != "从组中移除窗口" {
                    app.activate()
                    AXUIElementPerformAction(mi, kAXPressAction as CFString)
                    Thread.sleep(forTimeInterval: 0.8)
                    return true
                }
            }
        }
    }
    return false
}

func printJson<T: Encodable>(_ obj: T) {
    let enc = JSONEncoder()
    if let data = try? enc.encode(obj), let str = String(data: data, encoding: .utf8) {
        print(str)
    }
}

guard AXIsProcessTrusted() else {
    fputs("ERR_ACCESSIBILITY\n", stderr)
    exit(2)
}

let args = CommandLine.arguments
guard args.count >= 3 else {
    fputs("Usage: helper <list|position> <name1,name2> [args...]\n", stderr)
    exit(1)
}
let cmd = args[1]
let names = args[2].split(separator: ",").map { String($0) }

guard let app = findApp(names: names) else {
    if cmd == "list" {
        print("[]")
        exit(0)
    }
    fputs("ERR_NOT_RUNNING\n", stderr)
    exit(3)
}

let wins = getWindows(app)

if cmd == "list" {
    printJson(wins.map { $0.1 })
    exit(0)
}

if cmd == "position" {
    guard args.count >= 7,
          let tx = Int(args[3]),
          let ty = Int(args[4]),
          let tw = Int(args[5]),
          let th = Int(args[6]) else {
        fputs("Invalid position args\n", stderr)
        exit(1)
    }
    let titleSub = (args.count > 7 && !args[7].isEmpty) ? args[7].lowercased() : nil
    let winIndex = (args.count > 8 && !args[8].isEmpty) ? Int(args[8]) : nil
    let preferNewest = (args.count > 9 && args[9] == "1")
    let excludeSub = (args.count > 10 && !args[10].isEmpty) ? args[10].lowercased() : nil
    let activate = (args.count > 11) ? (args[11] != "0") : true

    var currentWins = wins
    if let sub = titleSub {
        if !currentWins.contains(where: { $0.1.title.lowercased().contains(sub) }) {
            if selectWindowViaMenu(app, titleSub: sub) {
                currentWins = getWindows(app)
            }
        }
    } else if currentWins.isEmpty {
        if selectWindowViaMenu(app, titleSub: nil) {
            currentWins = getWindows(app)
        } else {
            app.activate()
            Thread.sleep(forTimeInterval: 0.6)
            currentWins = getWindows(app)
        }
    }

    if currentWins.isEmpty {
        fputs("ERR_NO_WINDOWS\n", stderr)
        exit(4)
    }

    var chosen: (AXUIElement, WinInfo)? = nil
    if let idx = winIndex {
        chosen = currentWins.first { $0.1.index == idx }
    } else if let sub = titleSub {
        chosen = currentWins.first { $0.1.title.lowercased().contains(sub) }
    } else {
        let filtered = currentWins.filter { pair in
            if let ex = excludeSub, pair.1.title.lowercased().contains(ex) { return false }
            return true
        }
        let pool = filtered.isEmpty ? currentWins : filtered
        if preferNewest {
            // Prefer non-fullscreen windows first (e.g. newly spawned Agent / TaskSpace window)
            chosen = pool.first { !$0.1.fullscreen } ?? pool.first
        } else {
            chosen = pool.first
        }
    }

    guard let (axWin, info) = chosen else {
        fputs("ERR_NO_MATCH\n", stderr)
        exit(5)
    }

    if info.fullscreen {
        AXUIElementSetAttributeValue(axWin, "AXFullScreen" as CFString, kCFBooleanFalse)
        Thread.sleep(forTimeInterval: 0.7)
    }

    let pt = CGPoint(x: Double(tx), y: Double(ty))
    let sz = CGSize(width: Double(tw), height: Double(th))
    setPoint(axWin, kAXPositionAttribute, pt)
    setSize(axWin, kAXSizeAttribute, sz)
    Thread.sleep(forTimeInterval: 0.15)
    setPoint(axWin, kAXPositionAttribute, pt)
    setSize(axWin, kAXSizeAttribute, sz)
    AXUIElementPerformAction(axWin, kAXRaiseAction as CFString)
    if activate {
        app.activate(options: [.activateIgnoringOtherApps])
    }
    Thread.sleep(forTimeInterval: 0.15)

    let actualPos = getPoint(axWin, kAXPositionAttribute) ?? pt
    let actualSz = getSize(axWin, kAXSizeAttribute) ?? sz
    let actualTitle = (getAttr(axWin, kAXTitleAttribute) as? String) ?? info.title
    let actualFs = (getAttr(axWin, "AXFullScreen") as? Bool) ?? false
    let res = WinInfo(
        index: info.index,
        title: actualTitle,
        x: Int(actualPos.x.rounded()),
        y: Int(actualPos.y.rounded()),
        w: Int(actualSz.width.rounded()),
        h: Int(actualSz.height.rounded()),
        fullscreen: actualFs
    )
    printJson(res)
    exit(0)
}

fputs("Unknown command: \(cmd)\n", stderr)
exit(1)
'''


class AccessibilityPermissionError(RuntimeError):
    """Raised when macOS Accessibility permission is missing."""


def parse_rect(rect_str: str) -> dict[str, int]:
    """Parse 'x,y,w,h' into {'x': x, 'y': y, 'w': w, 'h': h} with positive w and h."""
    parts = [p.strip() for p in rect_str.split(",")]
    if len(parts) != 4:
        raise ValueError(f"Invalid rect '{rect_str}': expected 'x,y,w,h'")
    try:
        x, y, w, h = (int(p) for p in parts)
    except ValueError as exc:
        raise ValueError(f"Invalid rect '{rect_str}': coordinates must be integers") from exc
    if w <= 0 or h <= 0:
        raise ValueError(f"Invalid rect '{rect_str}': width and height must be positive")
    return {"x": x, "y": y, "w": w, "h": h}


def parse_window_list(raw: str) -> list[dict[str, Any]]:
    """Parse tab-separated AppleScript lines: '1\\tTitle\\t0,40\\t960,920'."""
    windows: list[dict[str, Any]] = []
    for line in raw.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) < 4:
            continue
        try:
            idx = int(parts[0].strip())
            title = "\t".join(parts[1:-2])
            pos_parts = parts[-2].split(",")
            size_parts = parts[-1].split(",")
            if len(pos_parts) != 2 or len(size_parts) != 2:
                continue
            x, y = int(pos_parts[0].strip()), int(pos_parts[1].strip())
            w, h = int(size_parts[0].strip()), int(size_parts[1].strip())
        except ValueError:
            continue
        windows.append({"index": idx, "title": title, "x": x, "y": y, "w": w, "h": h})
    return windows


def _resolve_process_name(browser: str) -> str:
    if browser not in PROCESS_MAP:
        valid = ", ".join(sorted(PROCESS_MAP))
        raise ValueError(f"Unknown browser '{browser}'. Expected one of: {valid}")
    return PROCESS_MAP[browser]


def _ensure_swift_helper() -> Path:
    digest = hashlib.sha256(_SWIFT_HELPER_SRC.encode("utf-8")).hexdigest()[:12]
    bin_path = Path(f"/tmp/orbit_video_winprep_{digest}")
    if bin_path.is_file() and os.access(bin_path, os.X_OK):
        return bin_path
    src_path = Path(f"/tmp/orbit_video_winprep_{digest}.swift")
    src_path.write_text(_SWIFT_HELPER_SRC, encoding="utf-8")
    proc = subprocess.run(
        ["swiftc", "-O", str(src_path), "-o", str(bin_path)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"Failed to compile Swift window helper: {proc.stderr.strip()}")
    return bin_path


def _run_helper(args: list[str], timeout: float = 15.0) -> str:
    helper = _ensure_swift_helper()
    proc = subprocess.run(
        [str(helper), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if proc.returncode != 0:
        stderr = (proc.stderr or "").strip()
        if "ERR_ACCESSIBILITY" in stderr:
            raise AccessibilityPermissionError(ACCESSIBILITY_HINT)
        raise RuntimeError(f"window helper failed ({proc.returncode}): {stderr or proc.stdout.strip()}")
    return proc.stdout.strip()


def list_windows(browser: str) -> list[dict[str, Any]]:
    """List open windows for the given browser key ('orbit' or 'egolite')."""
    _resolve_process_name(browser)
    names_arg = ",".join(APP_MATCH_NAMES[browser])
    out = _run_helper(["list", names_arg])
    if not out:
        return []
    return json.loads(out)


def position_window(
    browser: str,
    rect: dict[str, int],
    title_substr: str | None = None,
    window_index: int | None = None,
    *,
    prefer_newest: bool = False,
    exclude_title: str | None = None,
    activate: bool = True,
) -> dict[str, Any]:
    """Move, resize, and optionally raise/activate a browser window, returning actual bounds."""
    _resolve_process_name(browser)
    x, y, w, h = int(rect["x"]), int(rect["y"]), int(rect["w"]), int(rect["h"])
    if w <= 0 or h <= 0:
        raise ValueError(f"Invalid rect {rect}: width and height must be positive")
    if window_index is not None and window_index < 1:
        raise ValueError(f"window_index must be >= 1, got {window_index}")

    names_arg = ",".join(APP_MATCH_NAMES[browser])
    out = _run_helper(
        [
            "position",
            names_arg,
            str(x),
            str(y),
            str(w),
            str(h),
            title_substr or "",
            str(window_index) if window_index is not None else "",
            "1" if prefer_newest else "0",
            exclude_title or "",
            "1" if activate else "0",
        ]
    )
    return json.loads(out)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Inspect and position Orbit Browser / Ego-Lite windows on macOS."
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List open windows for orbit-browser and ego lite.",
    )
    parser.add_argument(
        "--browser",
        choices=("orbit", "egolite", "both"),
        default="both",
        help="Target browser (default: both).",
    )
    parser.add_argument(
        "--layout",
        choices=("single", "split"),
        default="single",
        help="Preset layout: single (0,40,960,920) or split (orbit left, egolite right).",
    )
    parser.add_argument(
        "--rect",
        type=str,
        default=None,
        help="Custom rect override as 'x,y,w,h'.",
    )
    parser.add_argument(
        "--window-title",
        type=str,
        default=None,
        help="Select window whose title contains this substring (case-insensitive).",
    )
    parser.add_argument(
        "--exclude-title",
        type=str,
        default=None,
        help="Exclude windows whose title contains this substring (case-insensitive).",
    )
    parser.add_argument(
        "--window-index",
        type=int,
        default=None,
        help="Select 1-based window index.",
    )
    parser.add_argument(
        "--prefer-newest",
        action="store_true",
        help="Prefer non-fullscreen / newly opened windows (useful for Agent / TaskSpace windows).",
    )
    parser.add_argument(
        "--no-activate",
        action="store_true",
        help="Do not bring the target application to the front.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Output machine-readable JSON.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    targets = ["orbit", "egolite"] if args.browser == "both" else [args.browser]

    try:
        if args.list:
            listing = {b: list_windows(b) for b in targets}
            if args.json:
                print(json.dumps(listing, ensure_ascii=False, indent=2))
            else:
                for b in targets:
                    print(f"=== {b} ({PROCESS_MAP[b]}) ===")
                    wins = listing[b]
                    if not wins:
                        print("  (no windows)")
                    for win in wins:
                        fs = " [FULLSCREEN]" if win.get("fullscreen") else ""
                        print(
                            f"  [{win['index']}] {win['x']},{win['y']},{win['w']},{win['h']}{fs}  "
                            f"{win['title']}"
                        )
            return 0

        custom_rect = parse_rect(args.rect) if args.rect else None
        results: dict[str, dict[str, Any]] = {}
        for b in targets:
            if custom_rect is not None:
                rect = custom_rect
            elif args.layout == "split":
                rect = SPLIT_RECTS[b]
            else:
                rect = SINGLE_RECT
            actual = position_window(
                b,
                rect,
                title_substr=args.window_title,
                window_index=args.window_index,
                prefer_newest=args.prefer_newest,
                exclude_title=args.exclude_title,
                activate=not args.no_activate,
            )
            results[b] = actual

        if args.json:
            payload: Any = results[targets[0]] if len(targets) == 1 else results
            print(json.dumps(payload, ensure_ascii=False, indent=2))
        else:
            for b, bounds in results.items():
                print(
                    f"[OK] {b} ({PROCESS_MAP[b]}) -> "
                    f"{bounds['x']},{bounds['y']},{bounds['w']},{bounds['h']}  "
                    f"({bounds.get('title', '')})"
                )
        return 0
    except AccessibilityPermissionError as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 1
    except (ValueError, RuntimeError) as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
