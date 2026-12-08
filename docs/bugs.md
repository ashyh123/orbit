# Orbit Browser Bug 台账

记录用户反馈并经代码定位确认的 Bug、底层原理与待实施修复方案。**默认攒批集中修复**；每条修复并过验证门禁后更新状态为 `已修复`。

## 索引

| ID | 状态 | 标题 | 涉及模块 | 发现日期 |
|---|---|---|---|---|
| [BUG-001](#bug-001) | 已修复 | 网页全屏未进入原生全屏时永久卡死（顶栏消失、悬停侧边栏失效、交通灯叠字） | `app/src/browser/fullscreen.rs`, `app/src/browser.rs` | 2026-12-07 |
| [BUG-002](#bug-002) | 部分修复 | 拓展区（Extension Side Panel）运行一段时间后无法连接本地网页且读不到网页内容 | `crates/gpui-cef/`, `app/src/browser/idle.rs`, `app/src/browser/extensions.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-08 |
| [BUG-003](#bug-003) | 已修复 | 在拓展内使用 Typeless 语音输入时，光标可见但文字无法输入到输入框 | `app/src/browser/extensions/windows.rs`, `app/src/browser/extensions.rs`, `app/src/browser.rs`, `crates/gpui-cef/src/platform/cef/native.rs` | 2026-12-08 |
| [BUG-004](#bug-004) | 已修复 | 扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界（右侧溢出裁切、动态尺寸不重定位） | `app/src/browser/extensions.rs`, `app/src/browser/extensions/popover.rs`, `app/src/browser/extensions/menus.rs`, `app/src/window_chrome.rs` | 2026-12-08 |

---

<a id="bug-001"></a>
## BUG-001：网页全屏未进入原生全屏时永久卡死

- **状态**：`已修复`（修复已落地工作区，提交哈希待整体验证门禁后归档）
- **发现日期**：2026-12-07
- **修复日期**：2026-12-08
- **涉及模块**：`app/src/browser/fullscreen.rs`、`app/src/browser.rs`
- **已排除干扰项**：
  - 截图右侧粉色 `文/A` 悬浮圆球为第三方翻译扩展（沉浸式翻译）注入网页 DOM 的按钮，非 Orbit 原生控件（Orbit 扩展侧边栏折叠条为 `app/src/browser/extensions/windows.rs:1219-1258` 的 `22×64` 灰色胶囊）。
  - 发现时运行版本为 `/Applications/Orbit Browser.app`（`521a64b` 基线），非 `refactor/slim-option-b` 重构引入。

### 现象与复现线索
- 窗口本身处于非 macOS 原生全屏态（屏幕顶部菜单栏与左侧台前调度可见），但：
  1. 44px 顶部工具栏（地址栏、前进/后退、侧边栏切换按钮）消失，网页顶到窗口 `y = 0`；
  2. 左上角红黄绿三个交通灯直接叠在网页左上角内容（`qqbot` 图标）上；
  3. 左侧边栏收起，且鼠标移到窗口最左侧边缘无法触发 hover-peek 自动浮出。

### 根因与代码原理
1. **状态机卡死在“进入中但未到达”**：
   - `app/src/browser/fullscreen.rs:90-146`（`on_page_fullscreen`）：网页触发 HTML5 全屏时，将 `self.links.fullscreen` 设为 `Some(PageFullscreen { window: WindowFullscreen::new(already), ... })`（非原生全屏下 `reached = false`）并调用 `window.toggle_fullscreen()`。
   - `app/src/browser/fullscreen.rs:73-77`（`WindowFullscreen::left`）与 `L167-178`（`watch_window_fullscreen`）：退出判据为 `let left = self.reached && !fullscreen; self.reached |= fullscreen;`。若 macOS 未把窗口切进原生全屏（例如台前调度 Stage Manager 拦截/取消了全屏切换，或在 250ms 轮询 `WATCH` 看到 `true` 前就退出了），`reached` 永远保持 `false`，且**没有超时退出兜底**。4 秒后提示卡片（`NOTICE_FOR`）自动消失，窗口永久卡在 `is_page_fullscreen() == true`。
2. **连锁 UI 表现**：
   - `app/src/browser.rs:6210`：`!onboarding && !self.is_agent() && !self.is_page_fullscreen()` 为 `false`，隐藏 44px 顶部工具栏；
   - `app/src/browser.rs:1240`：`sidebar_progress()` 在 `is_page_fullscreen()` 为真时直接返回 `0.0`，强制收起侧边栏；
   - `app/src/browser.rs:1185`：`peek_on_mouse_move` 在 `is_page_fullscreen()` 为真时直接 `return`，导致鼠标移到左边缘不再弹出侧边栏；
   - `app/src/browser.rs:5808`：`should_hide_traffic_lights(onboarding, fullscreen)` 未考虑 `is_page_fullscreen()`，在 `window.is_fullscreen() == false` 时仍显示交通灯，于是叠在无顶栏的网页左上角。

### 修复方案
1. **超时自动恢复**：在 `app/src/browser/fullscreen.rs` 的 `watch_window_fullscreen` 中增加进入原生全屏的超时兜底（`ENTER_TIMEOUT = Duration::from_secs(3)`）——当 `!state.window.reached && !fullscreen && state.since.elapsed() >= ENTER_TIMEOUT`（3 秒）时，自动清空 `self.links.fullscreen` 并调用 `exit_page_fullscreen` 通知网页退出全屏，恢复顶栏与侧边栏。
2. **UI 显隐统一收口**：在 `app/src/browser.rs` 中将原本分散的 `should_hide_traffic_lights`（`L5808`）以及顶栏（`L6210`）、侧边栏/hover-peek（`L1185`/`L1240`）判断收口为单一纯函数 `chrome_visibility(...) -> ChromeVisibility { show_toolbar, allow_sidebar, hide_traffic_lights }`，确保 `is_page_fullscreen()` 且非原生全屏的过渡期间同步隐藏交通灯，从结构上杜绝状态冲突。
3. **回归测试**：在 `app/src/browser/fullscreen.rs` 与 `app/src/browser.rs` 单元测试中分别补充“未进入原生全屏时 3 秒超时自动离开 `PageFullscreen`”及 `chrome_visibility` 状态组合不变量用例。

### 验证结论
- `just fmt-check` 通过。
- `cargo test -p orbit-browser -- fullscreen chrome_visibility` 通过（10 passed, 0 failed）：覆盖 `WindowFullscreen::left_or_timed_out` 3 秒超时自动退出、到达原生全屏后不误超时，以及 `chrome_visibility` 16 态组合不变量。

### 临时规避方式
- 在卡住的窗口内按 `Esc`，或按 `Cmd+T` 新开/切换标签页触发 `sync_page_fullscreen`（`app/src/browser/fullscreen.rs:215-227`），即可立即清掉卡死的 `fullscreen` 状态。

---

<a id="bug-002"></a>
## BUG-002：拓展区（Extension Side Panel）运行一段时间后无法连接本地网页且读不到网页内容

- **状态**：`部分修复`（应用层根因 B/C 已修：`e070513`、`11ddae6`；根因 A 为预编译 CEF 158 C++ `browser_info_manager.cc:853` Alloy `OffscreenDocument` 10s 超时，Rust 侧 `Settings`/`ImplBrowserProcessHandler`/`ImplRequestContextHandler`/`ImplClient` 无可用开关或回调可绕过，需后续升级或补丁 CEF C++）
- **发现日期**：2026-12-08
- **修复日期**：2026-12-08
- **涉及模块**：`crates/gpui-cef/`、`app/src/browser/idle.rs`、`app/src/browser/extensions.rs`、`app/src/extensions/shim.js`、`app/src/extensions/host.js`、`app/src/extensions/access.rs`

### 现象与复现线索
- 拓展区（如 ChatGPT 侧边栏）使用一段时间后，无法连接到本地网页，且读取不到网页内容。
- 运行日志交叉实证：
  - `chrome_debug.log:378-379`：CEF `browser_info_manager.cc:853` 连续两次卡满 10 秒超时（`Timeout of new browser info response`）；
  - `chrome_debug.log:11, 20`：`host.html` 抛出 `Uncaught ReferenceError: __orbitReply is not defined`，随后精确 30 秒超时（`Failed to initialize Chrome side panel destination.`）；
  - `Sedna.log`：主线程出现 `190+` 次 `pump stall`（峰值 `cef=15354.7ms`）；
  - `session.json`：Today 列表存在 7 个标签页（超过 `MOST_AWAKE = 6` 硬上限）。

### 根因与代码原理（四层协同导致）
1. **根因 A（P0，直接打死“读取网页内容”）：CEF Alloy `OffscreenDocument` 子帧 10 秒超时 > 扩展 `js-kernel` 5 秒超时**
   - ChatGPT 扩展读取和操作网页的核心执行器运行在 `chrome.offscreen.createDocument("js-kernel-offscreen.html")` 中，其内部嵌套两层沙箱 iframe（`js-kernel-host.html` → `js-kernel.html`），并设下 **5 秒（`5e3`）**初始化硬超时（超时即抛 `JsKernelInitializationTimeoutError`）。
   - CEF Alloy 模式下，`OffscreenDocument` 的子帧不走 `CefBrowserHost` 正常创建流程，渲染进程发起同步 `GetNewBrowserInfo` 时无 `CefBrowserInfo` 应答，被 `cef/libcef/browser/browser_info_manager.cc:853` 阻塞整整 **10 秒**才超时放行（`10s > 5s`）。
   - 每当冷启动、MV3 Service Worker 空闲重启重建 `offscreen`、或任务内 `js-kernel` 重置时，都会必然触发初始化失败，导致网页读取内核彻底瘫痪。
2. **根因 B（P1，核心“一段时间过后”衰减机制）：`idle.rs` 后台冻结与休眠卸载对扩展完全无感知**
   - `app/src/browser/idle.rs:36-51, 274-315, 525-572`：`TICK = 30s`、`MOST_AWAKE = 6`、`TAB_FREEZE_DELAY = 120s`、`SPACE_FREEZE_DELAY = 30s`。`agent_holds` 仅检查内置 MCP Agent 锁与 `agent::page::Page::has_live_state`，**完全不检查扩展侧边栏或 `chrome.debugger` 活动**。
   - **后台冻结**：切走标签页 30–120 秒后，后台页被 `Page.setWebLifecycleState("frozen")`。扩展调用 `chrome.scripting`/`tabs.sendMessage`/`debugger` 时不会触发 `Webview::unfreeze()`（`crates/gpui-cef/src/platform/cef/mod.rs:1638-1644`），目标页 JS 线程挂起无响应。
   - **后台休眠**：Today 超过 6 个标签页或空闲 60 分钟时，`sleep_tab` 直接 `tab.webview.take()` 销毁底层 CEF `WebContents` 并派发 `tabs.onRemoved(oldTabId)`；切回时 `load_tab` 重建 `Webview` 并分配**全新 `tabId`**，扩展侧边栏旧绑定永久失联（若是 window-scoped 侧边栏，收到 `tabs.onRemoved` 还会把存活标志 `d` 永久置为 `false`）。
3. **根因 C（P1，扩展桥底层竞态丢包）：`host.html` 重载/重启导致 `__orbitReply` 丢失与已 `ack` 调用死等 30 秒**
   - `app/src/browser/extensions.rs:1052-1056`：收到 `{ enabled, on: true }` 时未判重，无条件 `host.load_url(&url)` 重载已就绪的 `host.html`。
   - `app/src/browser/extensions.rs:1339, 1350`：注入 `__orbitHold(...)` 与 `__orbitReply(...)` 未加可选链（`window.__orbitReply?.(...)`），窗口重载瞬间直接抛出 `ReferenceError` 丢包。
   - `app/src/extensions/shim.js:85-131`：收到 `ack` 后已清掉重发定时器；当 `host.html` 重载发回新的 `hello` 时，只重发 `listen`，**不重发** `pending` 中已 `ack` 但未收到 `reply` 的在途调用，导致相关调用硬等 30 秒超时失败。
4. **根因 D（P2，主线程长时卡顿与协议边界）**
   - `crates/gpui-cef/src/platform/cef/pump.rs` 运行在主线程，`Sedna.log` 实测出现 `190+` 次 `pump stall`（峰值 `cef=15354.7ms`），会级联打穿扩展 15 秒长轮询与消息通道。
   - 若“本地网页”指 `file://` 本地文件，`app/src/extensions/access.rs:54-56`（仅放行 `http://`/`https://`）与 ChatGPT 扩展自身 `Tt(e)` 会双层拦截；而 `http://localhost:*` / `http://127.0.0.1:*` 则均被允许。

### 修复方案（按优先级 P0 → P2）
1. **P0 — 解决 CEF Alloy `OffscreenDocument` 10 秒超时**：在 `crates/gpui-cef` 补齐 Alloy 模式下扩展 `OffscreenDocument` 及其子帧的 `CefBrowserInfo` / `RenderFrameHost` 生命周期放行（或确认 CEF 158 `browser_info_manager.cc:853` 对隐藏扩展子帧的快速返回路径），避免 `GetNewBrowserInfo` 阻塞满 10 秒。
2. **P1 — 让 `idle.rs` 感知扩展活动并自动解冻**：
   - 在 `BrowserWindow::tab_use` / `agent_holds`（`app/src/browser/idle.rs:274-315`）中把关联了打开的扩展侧边栏或 `chrome.debugger` 的标签页纳入防冻结/防休眠保护；
   - 扩展桥访问或聚焦标签页时自动调用 `webview.unfreeze()`。
3. **P1 — 消除 `host.html` 重载竞态与丢包**：
   - `app/src/browser/extensions.rs:1052-1056` 增加 URL/加载状态判重，避免无条件重载已就绪的 `host.html`；
   - `app/src/browser/extensions.rs:1339, 1350` 改为 `window.__orbitHold?.(...)` / `window.__orbitReply?.(...)`；
   - `app/src/extensions/shim.js:85-89` 在收到重载后的 `hello` 时，对 `pending` 中已 `ack` 未回包的调用重新投递并恢复超时/重发保护。
4. **P2 — 主线程卡顿采样与协议提示**：采样排查 15.3s `cef=` 阻塞源；若用户需读取本地 HTML，引导使用 `http://127.0.0.1:<port>` 而非 `file://`。

### 临时规避方式
- 将未使用的 Today 标签页控制在 6 个以内，避免触发 `MOST_AWAKE = 6` 快速卸载；
- 尽量保持拓展区与目标本地网页停留在同一标签页/同一 Space，避免切走超过 2 分钟；
- 一旦扩展侧边栏卡住，先关闭并重新打开侧边栏（必要时重载扩展）；本地文件改用本地 HTTP 服务（`http://localhost:...`）。

### 待与用户确认项
1. 你说的“本地网页”是指 `http://localhost:*` / `http://127.0.0.1:*` 本地开发服务、`file://` 本地 HTML 文件，还是浏览器当前打开的普通标签页？
2. 失连通常发生在切走标签页/切 Space 几分钟后，还是停留在当前页面静置 10 分钟以上后？

---

<a id="bug-003"></a>
## BUG-003：在拓展内使用 Typeless 时光标可见但文字无法输入到输入框

- **状态**：`已修复`（`e070513`、`c348f3f` + `PopupWindow::render` 跨线接线；已通过 `on_webview_edit_actions` 与 `take_keyboard` 单测）
- **发现日期**：2026-12-08
- **修复日期**：2026-12-08
- **涉及模块**：`app/src/browser/extensions/windows.rs`、`app/src/browser/extensions.rs`、`app/src/browser.rs`、`app/src/actions.rs`、`crates/gpui-cef/src/platform/cef/native.rs`

### 现象与复现线索
- 在扩展侧边栏（拓展区）或扩展弹窗/窗口的输入框中点击，输入框内光标正常闪烁，但使用 macOS 语音输入工具 Typeless 输入文字后，文字无法进入该扩展输入框。

### 根因与代码原理（三层耦合，打死 Typeless 全部三种输入路径）
macOS 上 Typeless 等语音输入工具主要通过三种途径写入文字：① **剪贴板 + 模拟 `Cmd+V`**（Chromium/WebView 最常用主路径）、② **逐字模拟键盘事件（`CGEvent` Type-Out）**、③ **macOS 辅助功能（`AXFocusedUIElement` / `AXSelectedText`）**。以下三个缺陷同时堵死了这三条路径：

1. **根因 1（P0 — 拓展区 100% 必现的主因）：`BrowserWindow` 劫持 `Cmd+V` 并误发给主标签页**
   - 扩展侧边栏（`SidePanel`）通过 `BrowserWindow::render_extension_panel`（`app/src/browser/extensions/windows.rs:1381`）挂载在 `BrowserWindow` 视图树内，但侧边栏不是标签页，因此 `self.active_webview()`（`app/src/browser.rs:1491-1498`）始终指向**左侧主网页标签**。
   - Typeless 发出模拟 `Cmd+V` 时，macOS 先将带 Command 的事件送入 `GPUIView::performKeyEquivalent:`；`crates/gpui-cef/src/platform/cef/native.rs:85-122` 的 swizzle 仅对不带 Control/Command 的普通键（`plain == true`）放行给 CEF，因此 `Cmd+V` 被 GPUI 拦截。
   - `app/src/actions.rs:131-133, 204-209` 全局绑定了 `("cmd-v", Paste)`，而 `panel.page` 所在子树未注册编辑动作处理器，动作一路冒泡到 `BrowserWindow` 的 `on_edit_actions!`（`app/src/browser.rs:6177-6183`）并被消费；`BrowserWindow::edit`（`app/src/browser.rs:3259-3276`）只检查了 `find`/`sidebar_filter`/`folder_edit`/`tab_edit` 四个内置框，随后无条件把 `Paste` 发给 `self.active_webview()`。**结果文字被贴进了主标签页（或主标签页未聚焦输入框而被悄悄吞掉）**；同理 `Cmd+Z` 会落到 `BrowserWindow::undo` 甚至误触关闭标签恢复。

2. **根因 2（P1 — 扩展弹窗与扩展独立窗口）：`PopupWindow` 与 `ExtensionWindow` 缺失编辑动作处理，且 `PopupWindow` 会误路由到主窗口**
   - `PopupWindow::render`（`app/src/browser/extensions.rs:2895-2899`）与 `ExtensionWindow::render`（`app/src/browser/extensions/windows.rs:1152-1161`）均未挂载 `on_edit_actions!`（而 `SettingsWindow` 与 `LittleWindow` 均已挂载）。
   - 当 `firstResponder == GPUIView`（例如自动聚焦或受根因 3 影响）时，`Cmd+V` 退回系统菜单 `Edit > Paste`：`ExtensionWindow`（`WINDOW_CLASS`）因无 `Paste` 处理器直接丢弃；`PopupWindow`（`WindowKind::PopUp` → `PANEL_CLASS`）由于 `MacWindow::active_window()` 只认 `[app mainWindow]` 的 `WINDOW_CLASS`（`vendor/zed/crates/gpui_macos/src/window.rs:1242-1257`），导致 `Cmd+V` 同样被误送进背后的 `BrowserWindow` 主标签页。此外 `PopupWindow` 失去 key window 时会立刻关闭（`app/src/browser/extensions.rs:2845-2849`）。

3. **根因 3（P1 — 破坏 Type-Out 模拟打字与 `AXFocusedUIElement`）：`NativeView::take_keyboard` 抢走 `firstResponder` 且目标 View 无法接收焦点**
   - 从主标签页 A 点进扩展侧边栏 B 时，Tick N 同步运行 `A.on_focus_out`（排队 `A.take_keyboard(false)`）与 `B.on_focus_in`（调用 `B.host.set_focus(1)` 并排队 `B.take_keyboard(true)`）；Tick N+1 `flush_pending_native` 执行时：
     - `NativeView::take_keyboard(false)`（`crates/gpui-cef/src/platform/cef/native.rs:794-805`）没有检查 `self.has_keyboard()`，直接把 `firstResponder` 强行设回 `GPUIView`，抢走刚切到 B 的焦点；
     - `NativeView::take_keyboard(true)` 将外层容器 `self.page`（`CefBrowserHostView`）传给 `makeFirstResponder:`，但真正接受第一响应者的是其子视图 `RenderWidgetHostViewCocoa`（仅 WebKit `OrbitWebKitView` 自身 `acceptsFirstResponder == YES`），导致 `makeFirstResponder:` 失败、`firstResponder` 停留在 `GPUIView`。
   - 此时 Blink 内核虽显示光标闪烁（即“**即使光标显示了**”），但：① 普通打字与 Typeless Type-Out（`CGEvent`）因 `WebviewSurface::paint` 对 windowed 视图不注册 `window.handle_input`（`crates/gpui-cef/src/platform/cef/mod.rs:2219-2230`）而被 `GPUIView::insertText:` 静默丢弃；② macOS 辅助功能（`AXFocusedUIElement`）只能看到无 `NSAccessibility` 实现的 `GPUIView`，看不到网页输入框。

### 修复方案（按优先级 P0 → P2）
1. **P0 — 抽取通用 `on_webview_edit_actions(el, page)` 辅助函数**（`app/src/actions.rs`）：通过 `InteractiveElement::on_action` 将 6 个编辑动作（`Undo`/`Redo`/`Cut`/`Copy`/`Paste`/`SelectAll`）直接派发给目标 `Entity<Webview>` 并阻断冒泡；挂载到 `render_extension_panel`（`app/src/browser/extensions/windows.rs:1381`）、`PopupWindow::render`（`app/src/browser/extensions.rs:2897`）、`ExtensionWindow::render`（`app/src/browser/extensions/windows.rs:1152`，并可顺手覆盖 `CallWindow`）。
2. **P1 — 修复 `NativeView::take_keyboard`**（`crates/gpui-cef/src/platform/cef/native.rs:794-805`）：
   - `page == false` 时先守卫 `if !self.has_keyboard() { return; }`，避免失焦兄弟视图抢走新焦点视图的 `firstResponder`；
   - `page == true` 时先判断 `self.has_keyboard()`；否则先检查 `self.page` 自身的 `acceptsFirstResponder`（兼容 WebKit `OrbitWebKitView`），为 `NO` 时递归查找首个 `acceptsFirstResponder == YES` 的子视图（CEF `RenderWidgetHostViewCocoa`）设为 `firstResponder`。
3. **P2（可选 GPUI 补丁）**：若需 `PopupWindow` 打开时点击顶部菜单栏 `Edit > Undo/Redo` 也生效，可在 `patches/gpui-*.patch` 中更新 `MacWindow::active_window()` 优先识别 `PANEL_CLASS` 的 `keyWindow`。
4. **回归验证**：补充 GPUI 单元测试验证扩展侧边栏/弹窗/窗口的 6 个编辑动作正确路由而不落入主标签页；实机开启 `GPUI_CEF_INPUT_TRACE=1` 验证从主标签单击进侧边栏后 `firstResponder` 保持在侧边栏 `RenderWidgetHostViewCocoa`，首击打字、模拟 `Cmd+V` 与 Typeless 语音输入均正常落入输入框。

### 临时规避方式
- 在拓展区输入框内通过 **右键 → 粘贴**（走 Chromium 原生右键菜单，绕过 `BrowserWindow::edit`）把 Typeless 已复制到剪贴板的文字粘贴进去。

---

<a id="bug-004"></a>
## BUG-004：扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界

- **状态**：`已修复`（`11ddae6`、`c348f3f`；已通过 8 项 `compute_popup_bounds` 单测及 `ExtensionWindow` `a_window_is_clamped_to_stay_fully_inside_its_screen` 单测）
- **发现日期**：2026-12-08
- **修复日期**：2026-12-08
- **涉及模块**：`app/src/browser/extensions.rs`、`app/src/browser/extensions/popover.rs`、`app/src/browser/extensions/menus.rs`、`app/src/window_chrome.rs`（P2 关联：`app/src/browser/extensions/windows.rs`）

### 现象与复现线索
- 点击右上角工具栏扩展图标（如沉浸式翻译）或从拼图下拉菜单打开带 `default_popup` 的扩展弹窗时，弹窗以点击处附近为左上角向右展开，右侧超过一半（约 `178 pt` / `56%`；从拼图菜单打开超过 `75%`）直接溢出窗口与屏幕右边界被截断；窗口靠下或小屏时垂直方向同样缺少屏幕与 Dock 边界钳制。
- （注：截图底部 `y = 653..1024` 的 `#0d1117` 暗色区域是弹窗下方露出的 GitHub 暗色网页背景，本例弹窗实际垂直高度约 `476 pt` 正常。）

### 根因与代码原理（四层根因）
1. **根因 1（P0 — 截图 100% 必现主因）：沿用旧左侧边栏的“左上角向右展开”定位，缺少右边界钳制**
   - 扩展图标已从左侧边栏迁移至顶部工具栏最右侧，但 3 个触发入口仍将 `anchor` 当作弹窗**左上角**向右铺开：
     - 工具栏固定扩展按钮（`app/src/browser/extensions.rs:3192-3201`）：`left = (event.position().x - px(28.)).max(px(8.))`，距窗口右缘仅 `~138 pt`，`316 pt` 弹窗直接溢出约 `178 pt`（且随点击位置产生 `0..28 pt` 偏移抖动）；
     - 拼图下拉列表 `ExtensionsPopover`（`app/src/browser/extensions/popover.rs:447-452`）：`bounds.size.width - (SIDEBAR_PAD_X + 68)` 距窗口右缘仅 `78 pt`，`316 pt` 弹窗超过 `75%` 溢出屏幕外；
     - 快捷键 / `chrome.action.openPopup()`（`app/src/browser/extensions.rs:1618-1628, 2186-2192`、`menus.rs:130-134`）：硬编码旧侧边栏位置 `bounds.origin + (12, 80)`。
   - `Hub::open_popup`（`app/src/browser/extensions.rs:2209-2224`）使用无边框 `WindowKind::PopUp`（`NSPanel`），AppKit 不会自动将其钳制回屏幕内。
2. **根因 2（P0 — 动态尺寸不重定位、缺垂直工作区钳制、显现竞态）**
   - `PopupWindow::new`（`app/src/browser/extensions.rs:2856-2873`）收到 `orbit-popup-size:[w, h]` 后仅调用 `window.resize(...)`（静态上限 `800×600`），底层 `MacWindow::resize` 只异步修改 `setContentSize_`，固定左上角不动，从不随新宽高重新计算 `origin.x`/`origin.y`，也不参考屏幕可用工作区（菜单栏/Dock）；
   - `window.resize(...)` 异步排入下一轮执行，而紧跟其后的 `this.show(window)` 同步淡入，导致窗口在 `320×120` 旧帧时即开始显现。
3. **根因 3（P1 — 多显示器缺失 `display_id`）**
   - `Hub::open_popup`（`app/src/browser/extensions.rs:2209-2224`）漏传 `display_id`，副屏窗口打开扩展弹窗时会回退到主屏（`app/src/browser/extensions/windows.rs` 中的 `open_page_window`、`move_window_to`、`window_placement` 也存在同类多屏与边界钳制缺陷）。
4. **根因 4（P1 — `POPUP_SIZE_SCRIPT` 测量脆弱、缺 `zoom_factor` 换算与加载竞态）**
   - `POPUP_SIZE_SCRIPT`（`app/src/browser/extensions.rs:92-104`）的 `html { width: fit-content }` 权重（`(0,0,1)`）易被扩展样式覆盖；`ResizeObserver` 仅监听 `documentElement` 而不监听 `body`；上报 CSS 像素未乘以 `Webview::zoom_factor()`；且 `cx.observe(&page, ...)` 在缓存页提前 `!is_loading()` 时会漏注入。

### 修复方案（按优先级 P0 → P2）
1. **P0 — 引入 `PopupAnchor` 与纯函数求解器 `compute_popup_bounds(anchor, content_size)`**：
   - 直接复用 GPUI 同坐标系的 `display.visible_bounds()`（窗口态，排除菜单栏/Dock）与 `display.bounds()`（全屏态），对右上角工具栏扩展入口统一**右对齐展开**并双向钳制进工作区；高度超限时钳制至可用高度（令 Chromium 内部自然出滚动条，不再裁出屏幕）；改造全部 4 处调用点并消除点击偏移抖动。
2. **P0 — 在 `app/src/window_chrome.rs` 新增异步原子 `set_popup_frame` 并透传 `display_id`**：
   - **关键不变量**：必须通过 `on_next_turn`（`cx.foreground_executor().spawn`）异步执行单次 `-[NSWindow setFrame:display:YES]`（避免在 `subscribe_in` 中同步调用触发 GPUI `App` `BorrowMutError` 丢弃 `bounds_changed`），且相对当前 `ns_window.screen()` 换算坐标；将首次 `setAlphaValue: 1.0` + `invalidateShadow` 合并进同一 `on_next_turn` 消除 `320×120` 闪现；每次 `orbit-popup-size` 乘以 `page.read(cx).zoom_factor() as f32` 重算边界；`Hub::open_popup` 透传 `display_id`。
3. **P1 — 加固 `POPUP_SIZE_SCRIPT` 与注入时机**：
   - 同时监听 `documentElement` 与 `body`（避免盲目 `Math.max(scrollHeight)` 导致弹窗变大后无法缩回），构造时补查 `!page.is_loading()`；中长期评估接入 CEF `SetAutoResizeEnabled` / `OnAutoResize`。
4. **P2 — 顺手修复 `app/src/browser/extensions/windows.rs` 中 `open_page_window`、`move_window_to`、`window_placement` 的多屏与钳制问题**。
5. **回归测试**：在 `app/src/browser/extensions.rs` 补充 `compute_popup_bounds` 单元测试，覆盖贴右窗口、拼图菜单、动态扩缩、贴底/Dock、全屏、非零原点与缩放场景。

### 临时规避方式
- 将浏览器窗口稍向左移（右侧留出约 `200–320 pt` 桌面空间）；
- 对同时提供侧边栏的扩展（如沉浸式翻译），可改用快捷键 `Alt+S` 打开右侧自适应 Side Panel 替代工具栏弹窗。
