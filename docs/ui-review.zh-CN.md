# 在隔离实例里操作 Sedna 界面

在仓库中对 Codex 说「用 `$sedna-ux-review` 像第一次使用 Sedna 的人一样，试着找回误关的标签，看看哪里容易卡住」。[仓库技能](../.agents/skills/sedna-ux-review/SKILL.md)负责探索、复现和评语。Codex 会将每个已复现的 Sedna 缺陷登记到 [Bug 台账](bugs.md)，在报告中注明编号。体验建议和待核实现象留在本地报告。单独运行脚本不会调用模型、写台账或修改产品代码。

## 架构与独立 CLI（`crates/gpui-pilot`）

Sedna 的原生 GPUI 评审引擎已解耦到独立的 [`crates/gpui-pilot/`](../crates/gpui-pilot/README.md) crate（`MIT OR Apache-2.0`，零 `orbit-*` 依赖）：

- **宿主适配层**：`app/src/cli/ui_review.rs` 仅通过 `UiReviewHost` trait（含多窗口 `list_windows` 与 `surface_for_window`）暴露主窗口、附属窗口（如 Settings）、覆盖层（`space_dialog`、`command_bar`、`hub` 等）和可见状态。
- **独立引擎**：`crates/gpui-pilot` 负责协议解析、令牌校验、2D 命中点采样、输入分发以及主窗口与小尺寸覆盖层的带偏移 alpha 合成截图。
- **原生 CLI 与 MCP**：`just ui-review` 使用 Cargo 构建并启动 Rust `gpui-pilot`。Python 负责隔离环境、启动和清理，JSONL 和 MCP 共用 Rust 会话。也可以直接连接隔离实例的私有 `cli.sock`：
  - 交互式 JSONL 会话：`gpui-pilot --socket <path>`
  - stdio MCP 服务：`gpui-pilot --socket <path> --mcp`（暴露 16 个工具：`ui_snapshot`、`ui_find`、`ui_click`、`ui_hover`、`ui_drag`、`ui_scroll`、`ui_type`、`ui_press`、`ui_resize`、`ui_diff`、`ui_expect`、`ui_wait_for`、`ui_screenshot`、`ui_note`、`ui_windows`、`ui_select_window`；采用惰性 socket 连接，应用启动前即可响应 `initialize` / `ping` / `tools/list`，应用重启断开时返回 `code: "disconnected"` 并在下次请求时自动重连）
- **独立导出**：运行 `bash scripts/export_gpui_pilot.sh [--gpui-path <path>] <target-dir>` 可将 `crates/gpui-pilot/` 与 `patches/gpui-ui-review.patch`、`patches/gpui-ui-timeline.patch` 导出到空白或不存在的目标目录（拒绝非空目录、文件或符号链接以防覆盖）。`--no-default-features` 可跳过编译 GPUI；若需离线生成 `Cargo.lock` 或使用本地补丁副本，建议直接传入 `--gpui-path vendor/zed/crates/gpui`（将 `gpui` 写为本地 `path` 依赖）。

## 让外部 AI 观察你操作 GPUI

首次运行前按下节准备补丁并执行 `just bundle`。在已解锁的 Mac 上选一种模式。

| 命令 | 用途 |
|---|---|
| `just ui-review --watch` | 打开可见的隔离开发窗口，从空白页开始。你操作窗口，外部观察者持续读取标准输出。按 Ctrl-C 结束并清理测试实例。 |
| `just ui-review --live --record` | 在后台由外部代理逐步发出 JSONL 动作，第二条只读连接独立记录时间线。标准输出保留原有一问一答格式。 |
| `just ui-review --check --record` | 使用本地固定页面执行回归并保存时间线。 |

`--watch` 首行提供路径，随后每行是一个事件。AI 端需要持续消费 JSONL 或跟随 `timeline.jsonl`。模型是否立刻响应取决于外部客户端的调度。Sedna 不运行模型，也不上传事件。三种模式均使用临时 HOME。只读订阅走已启用开发验证的私有 `cli.sock`，不改变 MCP 工具。独立使用时，在专用连接运行 `gpui-pilot --socket <path> --follow --out <新目录>`，可用 `--window <id>` 指定窗口。

- 每条时间线固定在一个非隐私主窗口及其当前弹窗。单个窗口同时接受一个观察端。独立的设置窗口需要另选。窗口关闭会发出 `closed`，连接关闭即解除订阅，不自动跟随新窗口。
- `source=platform` 表示经过 GPUI 平台输入回调，包括指针按下、释放、目标切换、拖动、滚动和命名导航键或命令组合。合成的系统事件也可走这条路径。`source=pilot` 记录经过校验的自动化操作。`source=gpui` 报告开始、变化和关闭。输入记录不代表任务成功。
- `seq` 是会话内递增编号。`t_us` 是相对订阅开始的微秒数。`after_input` 只指最近的输入。网络、动画和其他异步变化也可能随后出现。要用 `expect` 或任务状态判断结果。
- 客户端保持一个等待中的读取，事件可直接唤醒它。空闲时每秒回一次空批次，不为此重画或调用 `snapshot`。每个观察端最多缓冲 128 条。出现 `dropped_before` 或 `data.truncated` 时，另取快照建立基线。不要补发输入。传统 `snapshot(since)` 保留只读轮询和独立版本。
- `timeline.jsonl`、`timeline.md`、`timeline.html` 位于同一运行目录，逐条写入，拒绝覆盖已有时间线。HTML 支持按控件筛选和展开差异，录制中刷新可看新增事件。时间线略去普通字符、输入正文、控件文案、网址和图片。控件标识、命令组合、时间与布局仍可能敏感。宿主应使用稳定且不含个人信息的 ID。常规 `--record` 的独立动作日志、显式截图和应用日志可能含页面或输入内容，仅保存在本机。
- 观察范围限于已接入的 GPUI 窗口。画面没有语义变化时，不会为每一个像素或动画帧发事件。网站 DOM、原生 CEF 子窗口、系统菜单和输入法组合过程需另外验证。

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

可选 `--layout top`、`--same-title`、`--language en` 和 `--native`。默认中文、侧边栏、两个不同标题、OSR。后者能把网页像素一起渲染。每轮新建临时 HOME、配置、下载目录和私有 socket，核对进程 PID，退出时清理。常规回归仅使用本轮给定的本地测试地址。

真实浏览评审使用 `just ui-review --live`。此模式从 `about:blank` 开始，`pages` 为空，不启动测试站点。用地址栏打开目标网页。可配合布局、语言和渲染选项，不能和 `--same-title` 或 `--check` 混用。临时配置不限制网络访问。输入内容、活动网址和截图可能保存在本地报告中，避免输入个人资料或凭据。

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

## 操作一次并验证效果

七种输入动作都可附带与 `ui.expect` 相同的条件。例如依次操作地址栏并取消。

```jsonl
{"op":"click","target":{"id":"address"},"expect":{"layer":"command_bar","target":{"role":"TextInput","focused":true}}}
{"op":"press","key":"escape","expect":{"layer":"browser","focus":"page"}}
```

| `outcome` | 含义 | 下一步 |
|---|---|---|
| `not_sent` | 客户端未发送动作 | 检查参数、引用和当前观察 |
| `rejected` | 宿主明确拒绝 | 重新观察目标 |
| `unknown` | 没有收到可信的确认 | 重连后核实实际状态，避免重复输入 |
| `dispatched` | 宿主确认已经分发 | 查看 `ok`、差异和证据，未附条件时另做断言 |
| `verified` | 观察到了给定条件 | 结合差异、截图和任务目标判断是否完成 |

条件可以在动作前就成立，选择能区分起止状态的断言。动作后的等待只读，不重放输入。原生 CLI 的 `--batch` 读取同样的 JSONL，遇到失败即停止，最后一次输入后必须有成功的内联断言、`expect` 或 `wait_for`。空批次或未验证的批次返回非零退出码。直接使用 CLI 时先请求 `snapshot`。

## 持续观察

取得快照后可请求 `{"op":"snapshot","since":17,"timeout":2}`，把 17 换成本会话最新的 `revision`。客户端在同一条请求内按约 100 毫秒的间隔只读采样，发现控件、层级、焦点、窗口或状态变化时返回 `changed:true`、`diff` 和新快照。余下时间不足以安全再读取时（预留至少 20 毫秒或本轮最长读取耗时的两倍），返回最近一次完整采样。`changed:false` 仅表示此次采样未见变化。两种响应都要更新版本和引用。仅帧号、内部校验令牌变化时不会唤醒。过期版本会被拒绝，断线后重新取快照。采样可能错过短暂动画或纯像素变化，调用方需要再次发起等待。

浏览器 `state` 还提供以下证据。

- `window_kind`、`page_mode`、`page_loading`、`can_go_back`、`can_go_forward` 和逻辑窗口坐标 `page_bounds`。
- `pane_urls` 与 `panes` 顺序相同，省略用户信息、查询参数、片段及不透明地址。原有 `active_tab_url` 仍可能包含完整网址。
- `find_open`、`find_count`、`find_active`、`find_finished` 和最近一次 CEF 回调的 `find_selection_rect`。序号从 1 开始，0 表示尚无活动项。`page_scroll_offset` 是 OSR 上报的原始滚动值，单位可能和窗口坐标不同。未知值为 `null`。滚动后矩形可能已过期，必须查看截图确认可见性。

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
- 读写超时、截断、回复编号或结构不符会作废连接与引用并返回 `disconnected`。下一条命令才重连。若通过操作关闭了固定窗口，响应会报告 `window_closed` 并清空 `selected_window`；若固定窗口在外部消失或重连后丢失，`windows` 会报告 `selection_required:true`，需用 `select_window` 明确重新指定窗口或传 `null`。
- `ui.screenshot` 保存 PNG 和快照。`ui.note` 接受 `kind`（`task`、`friction`、`defect`、`unverified`）、`text` 和可选 `priority`（P0–P3）。每步写入 `target/ui-review/<run-id>/`，包含 `report.md`、`steps.json`、`run.json`、截图及浏览器日志。退出发 `quit` 或 EOF。交互过程中错误会返回 `ok:false`，可继续探索。脚本验收请用下列命令，失败返回非零。

```sh
just ui-review --check --same-title
just ui-review --check --same-title --layout top --language en
just ui-review --check --native
```

## 验证边界

`dev_verify_ui` 仅用于 macOS 调试构建和本地预览，要求 `ORBIT_DEV_VERIFY=1` 与 `ORBIT_DEV_UI_REVIEW=1` 同时开启。脚本只使用测试进程的 `cli.sock`。正式签名版忽略开发开关。MCP 工具和权限保持原样。

检查通过 GPUI 离屏绘制、AccessKit 树和输入分发完成，无需激活系统读屏器。原生 CEF 子窗口不在 GPUI 图片内。系统菜单、输入法组合、真实前台焦点和子窗口遮挡请[实机复验](native-ui-access.zh-CN.md)。设置页和网页 DOM 使用对应页面接口。
