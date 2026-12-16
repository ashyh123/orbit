# 在隔离实例里操作 Sedna 界面

在仓库中对 Codex 说「用 `$sedna-ux-review` 像第一次使用 Sedna 的人一样，试着找回误关的标签，看看哪里容易卡住」。[仓库技能](../.agents/skills/sedna-ux-review/SKILL.md)负责探索、复现和评语。Codex 会将每个已复现的 Sedna 缺陷登记到 [Bug 台账](bugs.md)，在报告中注明编号。体验建议和待核实现象留在本地报告。单独运行脚本不会调用模型、写台账或修改产品代码。

## 架构与独立 CLI（`crates/gpui-pilot`）

Sedna 的原生 GPUI 评审引擎已解耦到独立的 [`crates/gpui-pilot/`](../crates/gpui-pilot/README.md) crate（`MIT OR Apache-2.0`，零 `orbit-*` 依赖）：

- **宿主适配层**：`app/src/cli/ui_review.rs` 仅通过 `UiReviewHost` trait（含多窗口 `list_windows` 与 `surface_for_window`）暴露主窗口、附属窗口（如 Settings）、覆盖层（`space_dialog`、`command_bar`、`hub` 等）和可见状态。
- **独立引擎**：`crates/gpui-pilot` 负责协议解析、令牌校验、2D 命中点采样、输入分发以及主窗口与小尺寸覆盖层的带偏移 alpha 合成截图。
- **原生 CLI 与 MCP**：除了 `just ui-review`，也可以直接使用 Rust `gpui-pilot` 二进制连接隔离实例的私有 `cli.sock`：
  - 交互式 JSONL 会话：`gpui-pilot --socket <path>`
  - stdio MCP 服务：`gpui-pilot --socket <path> --mcp`（暴露 16 个工具：`ui_snapshot`、`ui_find`、`ui_click`、`ui_hover`、`ui_drag`、`ui_scroll`、`ui_type`、`ui_press`、`ui_resize`、`ui_diff`、`ui_expect`、`ui_wait_for`、`ui_screenshot`、`ui_note`、`ui_windows`、`ui_select_window`；采用惰性 socket 连接，应用启动前即可响应 `initialize` / `ping` / `tools/list`，应用重启断开时返回 `code: "disconnected"` 并在下次请求时自动重连）
- **独立导出**：运行 `bash scripts/export_gpui_pilot.sh <target-dir>` 可将 `crates/gpui-pilot/` 与 `patches/gpui-ui-review.patch` 导出为独立仓库。`--no-default-features` 可跳过编译 GPUI（在主仓库内 `vendor/zed` 为本地路径，导出后的独立仓库在生成 `Cargo.lock` 时仍会解析固定版本的 Zed git 依赖，离线或使用本地补丁副本时需在 `.cargo/config.toml` 中通过 `[patch."https://github.com/zed-industries/zed"]` 覆盖）。

## 准备

在已解锁的 Mac 上运行。浏览器检查逐个执行。新检出使用 `bash scripts/vendor-gpui.sh` 准备 GPUI，已有独立副本用 `bash scripts/vendor-gpui.sh --sync-patches` 同步补丁。若 worktree 的 vendor 链接指向其他检出，先在本地为它准备独立副本。

```sh
just bundle
just ui-review
```

保留终端的 stdin。第一行 JSON 返回本轮目录 `run`、两个本地网址 `pages`、布局状态及首张截图。之后每行一个请求、一个响应。用 `run` 拼接 `screenshot` 字段即可打开图片。可以在预览版执行同样的操作。

```sh
just preview
just ui-review --bundle "target/preview/Sedna Preview.app"
```

可选 `--layout top`、`--same-title`、`--language en` 和 `--native`。默认中文、侧边栏、两个不同标题、OSR。后者能把网页像素一起渲染。每轮新建临时 HOME、配置、下载目录、私有 socket 和本地测试站点，核对进程 PID，退出时清理。仅在测试实例使用本轮给定的本地地址。临时配置隔离个人数据，不会限制任意输入指向的网络地址。

## 会话示例

从默认布局开始逐行发送以下请求。

```jsonl
{"op":"ui.find","target":{"role":"Tab","selected":false}}
{"op":"ui.hover","target":{"role":"Tab","selected":false}}
{"op":"ui.diff"}
{"op":"ui.expect","target":{"within":{"role":"Tab","selected":false},"name":"关闭标签页"},"count":1}
{"op":"ui.screenshot"}
{"op":"ui.click","target":{"id":"address"}}
{"op":"ui.expect","layer":"command_bar","target":{"role":"TextInput","focused":true}}
{"op":"ui.type","text":"体验检查"}
{"op":"ui.expect","target":{"role":"TextInput","value":"体验检查"}}
{"op":"ui.press","key":"escape"}
{"op":"ui.expect","layer":"browser","focus":"page","state":{"tab_count":2}}
{"op":"ui.note","kind":"task","text":"第 7 至 12 步检查输入与取消，记录焦点断言的结果。"}
{"op":"quit"}
```

## 选择控件和核对结果

- `ui.snapshot` 返回主窗口 `window`、接收输入的窗口 `surface`、`layer`、`focus`、`state` 和当前层的 `nodes`。独立弹窗打开时只向它分发输入，截图仍合成主窗口与弹窗。元素的 `bounds` 为相对窗口左上角的 `[x,y,宽,高]`，单位为逻辑像素。图片使用设备像素。节点按 `children` 引用组成树。
- `ui.find` 使用 `target`。可传本次观察的 `ref` 字符串，或同时匹配 `id`、`role`、`name`、`contains`（名称子串）、`selected`、`focused`、`disabled`、`expanded`、`toggled`、`value`、`clickable`、`hit`、`bounds`。用 `within` 指定唯一祖先。可命中范围与语义点击动作分别用 `hit` 和 `clickable` 表示。同名时先查所属标签或选中状态。
- 观察更新后旧引用失效。按引用操作会再次核对窗口、标识、状态和位置。目标不唯一、`stale_ref` 或超时时先重新观察。脚本只轮询读取，一次请求只分发一次操作。裸操作名如 `click` 也可使用。
- `ui.click` 需要 `target`，单击为默认值，可选 `"right":true` 或 `"double":true`。双击发送 GPUI 的双击计数。`ui.hover` 需要 `target`。`ui.drag` 和 `ui.scroll` 还需要 `dx`、`dy`，分别表示拖动位移和滚轮像素增量。拖动终点须在窗口内。例如 `{"op":"ui.drag","target":{"role":"Splitter"},"dx":54,"dy":0}`。
- `ui.press` 接受 GPUI 的 `key`，如 `cmd-l`、`escape`、`cmd-shift-t`。`ui.type` 向有焦点的普通文本框提交 `text`。`ui.resize` 在主窗口接受 `width`、`height`，尺寸仍受应用约束。
- `ui.diff` 返回上次操作的控件增删、属性变化和浏览状态差异。`ui.expect` 组合校验 `layer`、`focus`、`state` 的字段与 `target` 选择器。默认至少匹配一个，可设精确 `count`（零表示消失）。`timeout` 默认 5 秒，最多 60 秒。分发成功后应独立断言预期效果。
- `ui.wait_for` 按选择器轮询等待控件达到指定状态，支持 `target`（选择器对象，不接受快照 `ref`）、`state`（`visible`、`hidden`、`focused`、`enabled`、`disabled`、`hit`，默认 `visible`）和 `timeout`（默认 5 秒，最多 60 秒），返回匹配到的节点列表。
- `ui.windows` 列出宿主通过 `UiReviewHost::list_windows` 暴露的可用窗口并返回当前 `selected_window`。`ui.select_window` 接受可选整数 `window`（或 `null` 重置回主窗口），校验窗口存在后切换后续 `observe` / 操作的目标窗口（经 `UiReviewHost::surface_for_window` 解析），并清空旧帧重新观察。
- `settle()` 稳定性判定覆盖窗口 ID、`surface`、`layer`、`focus`、`state` 以及各节点的 `(key, token, bounds, focused)`，即使控件位置尺寸未变，也会等待令牌或状态稳定。
- 传输层断开（如 `BrokenPipeError`、`ConnectionResetError`、`EOFError`）时，请求会返回结构化的 `{"ok":false,"code":"disconnected","error":...}`，不会对已失败操作自动重试。
- `ui.screenshot` 保存 PNG 和快照。`ui.note` 接受 `kind`（`task`、`friction`、`defect`、`unverified`）、`text` 和可选 `priority`（P0–P3）。每步写入 `target/ui-review/<run-id>/`，包含 `report.md`、`steps.json`、`run.json`、截图及浏览器日志。退出发 `quit` 或 EOF。交互过程中错误会返回 `ok:false`，可继续探索。脚本验收请用下列命令，失败返回非零。

```sh
just ui-review --check --same-title
just ui-review --check --same-title --layout top --language en
just ui-review --check --native
```

## 验证边界

`dev_verify_ui` 仅用于 macOS 调试构建和本地预览，要求 `ORBIT_DEV_VERIFY=1` 与 `ORBIT_DEV_UI_REVIEW=1` 同时开启。脚本只使用测试进程的 `cli.sock`。正式签名版忽略开发开关。MCP 工具和权限保持原样。

检查通过 GPUI 离屏绘制、AccessKit 树和输入分发完成，无需激活系统读屏器。原生 CEF 子窗口不在 GPUI 图片内。系统菜单、输入法组合、真实前台焦点和子窗口遮挡请[实机复验](native-ui-access.zh-CN.md)。设置页和网页 DOM 使用对应页面接口。
