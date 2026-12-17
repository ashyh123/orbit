"""Repeatable contract checks for just ui-review --check on a real, isolated Mac."""

from agent_harness_pkg import CliError, HarnessError


def check(ui, pages, args, cli):
    def step(op, **params):
        result = ui.request({"op": op, **params})
        if not result["ok"]:
            raise HarnessError(f"Step {result['step']} {op}: {result['error']}")
        return result

    def one(**selector):
        found = step("find", target=selector)["matches"]
        if len(found) != 1:
            raise HarnessError(f"Expected one {selector}, found {len(found)}")
        return found[0]

    def raw_guard(control):
        frame = cli.call("dev_verify_ui", {"op": "observe", "capture": False})
        raw = next(node for node in frame["nodes"] if node["id"] == control)
        return {"surface": frame["surface"], "token": raw["token"]}

    def stale_guard(guard):
        # Exercise the application-side guard even if the client is bypassed.
        try:
            cli.call("dev_verify_ui", {"op": "click", "guard": guard})
        except CliError as exc:
            if exc.code == "stale_ref":
                return
            raise
        raise HarnessError("Browser accepted a stale guard")

    first = step("screenshot")
    step("snapshot", since=first["revision"], timeout=0.25)
    step("expect", focus="page", state={"tab_layout": args.layout, "active_tab_url": pages[1]})
    if args.same_title:
        step("expect", target={"role": "Tab", "name": "Orbit Basic Fixture"}, count=2)
    inactive = {"role": "Tab", "selected": False}
    tab = one(**inactive)
    step("click", target=tab["ref"])
    step("expect", target={"id": tab["id"], "selected": True}, state={"active_tab_url": pages[0]})
    step("click", target=inactive)
    step("expect", state={"active_tab_url": pages[1]})

    old = raw_guard("address")
    step("click", target={"id": "address"}, expect={"layer": "command_bar"})
    step("wait_for", target={"role": "TextInput"}, state="focused")
    step("expect", layer="command_bar", target={"role": "TextInput", "focused": True})
    stale_guard(old)
    step("type", text="体验检查")
    step("expect", target={"role": "TextInput", "value": "体验检查"})
    step("screenshot")
    step("press", key="escape")
    step("wait_for", target={"role": "TextInput"}, state="hidden")
    step("expect", layer="browser", focus="page", state={"active_tab_url": pages[1]})

    if args.layout == "sidebar":
        step("click", target=inactive, expect={"state": {"active_tab_url": pages[0]}})
        step("click", target={"id": "sidebar-filter-toggle"})
        step("type", text="Orbit")
        clear = {"id": "sidebar-filter-clear"}
        step("press", key="enter", expect={"target": clear, "count": 1})
        step("click", target={**clear, "name": "清空筛选条件" if args.language == "zh-CN" else "Clear filter"},
             expect={"target": {**clear, "name": "关闭筛选" if args.language == "zh-CN" else "Close filter"}})
        step("type", text="?twin" if args.same_title else "/page2")
        step("press", key="enter", expect={"target": clear, "count": 0, "state": {"active_tab_url": pages[1]}})
        step("click", target={"id": "sidebar"})
        step("expect", state={"sidebar_visible": False})
        step("click", target={"id": "toolbar-sidebar-toggle"})
        step("expect", state={"sidebar_visible": True})

    # Close exactly one tab, even with two similarly named close buttons.
    close = {"within": {"id": tab["id"]}, "name": "关闭标签页" if args.language == "zh-CN" else "Close Tab"}
    step("hover", target={"id": "address"})
    step("expect", target=close, count=0)
    step("hover", target=inactive)
    step("wait_for", target=close, state="visible")
    step("expect", target=close, count=1)
    step("screenshot")
    button = one(**close)
    guard = raw_guard(button["id"])
    step("click", target=button["ref"])
    stale_guard(guard)
    step("expect", state={"active_tab_url": pages[1], "tab_count": 1})
    step("press", key="cmd-shift-t")
    step("expect", state={"tab_count": 2, "active_tab_url": pages[0]})
    step("note", kind="task", text="已校验跨弹窗和关闭后的过期引用均被拒绝，关闭与恢复各生效一次。")

    step("click", target=inactive, right=True)
    step("expect", target={"role": "MenuItem", "id": "tab-menu-split", "hit": True})
    step("click", target={"id": "tab-menu-split"})
    step("expect", state={"split_pane_count": 2})
    splitter = one(role="Splitter")
    x, y, w, h = splitter["bounds"]
    step("drag", target=splitter["ref"], dx=54, dy=0)
    step("expect", target={"role": "Splitter", "bounds": [x+54, y, w, h]})
    step("screenshot")
    step("press", key="ctrl-shift-s")
    step("expect", state={"split_pane_count": 0})
    before = step("snapshot")["state"]["active_tab_url"]
    step("resize", width=800, height=560)
    step("expect", target={"role": "Window", "bounds": [0, 0, 800, 560]})
    step("click", target={"id": "spaces-overview-button"})
    work = {"within": {"id": "spaces-overview-root"}, "name": "Work", "focused": True}
    step("press", key="right", expect={"target": work})
    step("press", key="escape", expect={"state": {"active_space_name": "Personal", "spaces_overview": False}})
    if args.layout == "sidebar":
        step("click", target={"id": "sidebar-filter-toggle"})
        step("type", text="no-results")
    step("click", target={"id": "spaces-overview-button"})
    step("press", key="right", expect={"target": work})
    step("press", key="enter", expect={"state": {"active_space_name": "Work", "spaces_overview": False},
                                      "target": {"id": "sidebar-filter-clear"}, "count": 0})
    for name in ("Personal", "Work", "Personal"):
        step("click", target={"id": "spaces-overview-button"})
        step("expect", state={"spaces_overview": True})
        step("click", target={"within": {"id": "spaces-overview-root"}, "name": name})
        step("expect", state={"active_space_name": name, "spaces_overview": False})
    step("expect", state={"tab_count": 2, "active_tab_url": before})
    step("screenshot")

    # Open the browser hub popover overlay and verify compositing + Escape dismissal.
    step("click", target={"id": "browser-hub-button"})
    step("expect", layer="hub")
    step("screenshot")
    step("press", key="escape")
    step("expect", layer="browser", focus="page")

    if args.layout == "sidebar":
        # During a drag, Favorites and Pin targets appear above today's
        # tabs. Drop well below both rows, then check their actual order.
        rows = step("find", target={"role": "Tab"})["matches"]
        first, second = sorted(rows, key=lambda row: row["bounds"][1])
        step("drag", target=first["ref"], dx=0, dy=200)
        step("expect", target={"id": first["id"], "bounds": second["bounds"]})
        step("expect", target={"id": second["id"], "bounds": first["bounds"]})
    step("click", target={"id": "new-tab" if args.layout == "sidebar" else "top-new-tab"})
    step("expect", state={"tab_count": 3, "active_tab_url": "orbit://newtab"},
         target={"role": "TextInput", "focused": True})
    step("press", key="cmd-w")
    step("expect", state={"tab_count": 2, "active_tab_url": before})

    # FindBar Enter regression guard (BUG-073): open find bar, type, press Enter, dismiss with Escape.
    step("press", key="cmd-f", expect={"state": {"find_open": True}})
    step("wait_for", target={"role": "TextInput"}, state="focused")
    step("type", text="Orbit")
    step("press", key="enter")
    step("press", key="escape")
    step("expect", layer="browser", focus="page", state={"active_tab_url": before})

    # Multi-window inspection guard: open Settings, locate it via windows, select it, close and reset.
    step("press", key="cmd-,")
    windows_result = step("windows")
    settings_win = next(
        (w for w in windows_result.get("windows", []) if w.get("kind") == "settings"),
        None,
    )
    if settings_win is None:
        raise HarnessError(f"Expected settings window in {windows_result.get('windows')}")
    step("select_window", window=settings_win["window"])
    step("expect", target={"id": "settings-window"})
    step("press", key="cmd-w")
    step("select_window", window=None)
    step("expect", layer="browser", focus="page", state={"active_tab_url": before})
