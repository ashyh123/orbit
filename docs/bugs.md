# Sedna Bug 台账

记录用户反馈并经代码定位确认的 Bug、底层原理与待实施修复方案。**默认攒批集中修复**；每条修复并过验证门禁后更新状态为 `已修复`，并把条目压缩为根因、修复、验证与提交摘要（完整排查过程留在 git 历史中）。

## 索引

| ID | 状态 | 标题 | 涉及模块 | 发现日期 |
|---|---|---|---|---|
| [BUG-001](#bug-001) | 已修复 | 网页全屏未进入原生全屏时永久卡死（顶栏消失、悬停侧边栏失效、交通灯叠字） | `app/src/browser/fullscreen.rs`, `app/src/browser.rs` | 2026-12-07 |
| [BUG-002](#bug-002) | 部分修复 | 拓展区（Extension Side Panel）运行一段时间后无法连接本地网页且读不到网页内容 | `crates/gpui-cef/`, `app/src/browser/idle.rs`, `app/src/browser/extensions.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-08 |
| [BUG-003](#bug-003) | 已修复 | 在拓展内使用 Typeless 语音输入时，光标可见但文字无法输入到输入框 | `app/src/browser/extensions/windows.rs`, `app/src/browser/extensions.rs`, `app/src/browser.rs`, `crates/gpui-cef/src/platform/cef/native.rs` | 2026-12-08 |
| [BUG-004](#bug-004) | 已修复 | 扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界（右侧溢出裁切、动态尺寸不重定位） | `app/src/browser/extensions.rs`, `app/src/browser/extensions/popover.rs`, `app/src/browser/extensions/menus.rs`, `app/src/window_chrome.rs` | 2026-12-08 |
| [BUG-005](#bug-005) | 已修复 | [P1 安全/崩溃] UTF-8 字节切片 Panic 与 URL 权威解析（`\` 分隔符）缺陷 | `crates/gpui-cef/src/platform/cef/adblock.rs`, `crates/orbit-agent/src/script/transform.rs`, `app/src/url.rs`, `app/src/extensions/access.rs` | 2026-12-10 |
| [BUG-006](#bug-006) | 已修复 | [P1 安全] Web-to-Native `page_channel` `Symbol.for` 劫持与 CRX ZIP 校验绕过 | `app/src/page_channel.rs`, `app/src/browser/share.rs`, `app/src/extensions/crx.rs`, `app/src/extensions.rs` | 2026-12-10 |
| [BUG-007](#bug-007) | 已修复 | [P2 安全/隐私] `Sedna.log` 泄露完整访问 URL 及 Adblock 选择器 `@import` 注入 | `crates/gpui-cef/src/platform/cef/{page,adblock}.rs`, `app/src/browser/extensions/windows.rs`, `app/src/feedback.rs` | 2026-12-10 |
| [BUG-008](#bug-008) | 已修复 | [P1 并发/内存] CEF 桥接并发安全缺陷（Pump 重入、IO 线程持 `Rc<PageState>`、OSR 缓冲回收撕裂与 `nsapp` 异常未恢复） | `crates/gpui-cef/src/platform/cef/{pump,page,capture,copy,nsapp,devtools_pipe,devtools_ffi,mod}.rs`, `crates/gpui-cef/src/devtools_router.rs` | 2026-12-10 |
| [BUG-009](#bug-009) | 已修复 | [P1 内存/性能] GPU `sprite_atlas` 纹理泄漏、`AgentIsland` 主线程空转及子窗口孤儿泄漏 | `app/src/browser/{agent_pip,space_preview,agent_island,meeting,share,shared}.rs`, `app/src/browser.rs`, `app/src/window_chrome.rs` | 2026-12-10 |
| [BUG-010](#bug-010) | 已修复 | [P1 逻辑/内存] `idle.rs` 归档与冻结竞态/30s 抖动、`Level::Warning` 误杀音频及标签关闭清理遗漏 | `app/src/browser/idle.rs`, `app/src/browser.rs`, `app/src/downloads.rs` | 2026-12-10 |
| [BUG-011](#bug-011) | 已修复 | [P1 逻辑] 分屏多窗格跨 Space 污染、关闭活动窗格白屏与 `Cmd+9`/拖拽/全屏/Little 窗口状态机缺陷 | `app/src/browser/{split,tabdrag,fullscreen,little,session,links}.rs`, `app/src/browser.rs` | 2026-12-10 |
| [BUG-012](#bug-012) | 已修复 | [P1 逻辑/安全] WAL Cookie 库只读导入失败、导入并发下标越界/死锁、Profile 切换漏迁 Favorites 与 `CloneSpace` 误删在用目录 | `app/src/browser_import/{cookies,history,firefox}.rs`, `app/src/browser/{import,profiles,agent}.rs`, `app/src/sync.rs` | 2026-12-10 |
| [BUG-013](#bug-013) | 待修复 | [P1 并发/逻辑] Agent `FastRouter` 绕过暂停/线程池饿死/路由错乱、持久任务泄漏与 `Page::attach_with_ffi` 线程泄漏 | `app/src/agent/{fast_router,tools,page,server,mod,snapshot,pinned_context}.rs`, `app/src/browser/agent.rs`, `app/src/page_scripts/agent_renderer.js` | 2026-12-10 |
| [BUG-014](#bug-014) | 待修复 | [P1 逻辑/并发] `sedna` CLI/MCP 取消与断连竞态、QuickJS 转换器语法错误、`sedna record` 失效与 `wait.conditions` 契约漂移 | `crates/orbit-agent/src/{mcp,client,tools,protocol,bin/orbit}.rs`, `crates/orbit-agent/src/script/{transform,sdk.js,runtime,session_host}.rs` | 2026-12-10 |
| [BUG-015](#bug-015) | 已修复 | [P1 逻辑/UI] 扩展 Hub 死窗口锁死安装、弹窗误关与跨 Profile 侧边栏残留、`shim.js` 破坏 `lastError` 及更新检查无超时 | `app/src/browser/extensions.rs`, `app/src/browser/extensions/{windows,menus,updates}.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-10 |
| [BUG-016](#bug-016) | 待修复 | [P1 UI/UX] GPUI 主界面交互与视觉缺陷（Emoji 框失焦、浅色 `Graphite` 光标不可见、Hub 状态点偏色、`TextInput` 无横向滚动、`TRACKED_PARENTS` 丢悬停与 `SiteInfo` 错位） | `app/src/browser/{space_dialog,hub,site_info,rename}.rs`, `app/src/{style,command_bar,text_input,ui}.rs`, `crates/gpui-cef/src/platform/cef/native.rs` | 2026-12-10 |
| [BUG-017](#bug-017) | 待修复 | [P2 UI/UX] 内置网页与悬浮层缺陷（`welcome` 缺样式与切语言覆写、`SettingsWindow` 越界/不刷新、`AgentPip` 遮挡与串帧、`hint_mode` 盲区与偏移） | `app/src/extensions/{welcome.html,welcome.css,welcome.js,settings.js}`, `app/src/browser/{settings_window,agent_pip}.rs`, `app/src/page_scripts/hint_mode.js` | 2026-12-10 |
| [BUG-018](#bug-018) | 待修复 | [P1 工程/跨平台] CI/打包/跨平台与测试基建缺陷（Nightly 缺 `--skip-preflight`、开源声明漏 `sedna` 依赖、Windows 管道缺 Owner 校验与 `SetTimer` 饿死） | `.github/workflows/nightly.yml`, `xtask/src/{notices,bundle}.rs`, `crates/orbit-agent/src/socket.rs`, `crates/gpui-cef/src/platform/cef/pump.rs`, `scripts/` | 2026-12-10 |

---

<a id="bug-001"></a>
## BUG-001：网页全屏未进入原生全屏时永久卡死

- **状态**：`已修复`（`0b5c170`）；修复日期 2026-12-08；涉及 `app/src/browser/fullscreen.rs`、`app/src/browser.rs`
- **根因**：`WindowFullscreen` 以 `reached && !fullscreen` 判定退出；若 macOS（如台前调度）未真正进入原生全屏，`reached` 永远为 `false` 且无超时兜底，窗口卡在 `is_page_fullscreen()`，顶栏、侧边栏、hover-peek 被隐藏而交通灯仍显示。
- **修复**：`ENTER_TIMEOUT` 3 秒未进入原生全屏即自动退出 `PageFullscreen`；顶栏/侧边栏/交通灯显隐收口为纯函数 `chrome_visibility(...)`。
- **验证**：`cargo test -p orbit-browser -- fullscreen chrome_visibility`（10 passed），覆盖超时退出与 16 态显隐不变量。
- **完整排查记录**：`git show 0b5c170:docs/bugs.md`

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
  - `session.json`：Today 列表存在 7 个标签页（超过当时的 `MOST_AWAKE = 6` 硬上限；该上限已在 `8d50063` 移除）。

### 根因与代码原理（四层协同导致）

> 以下行号、常量与行为记录的是 2026-12-08 分析时的代码。此后根因 B、C 已修复（见修复方案中的完成标记），`idle.rs` 也在 `8d50063` 改为按内存压力卸载：常驻的 `MOST_AWAKE = 6` 上限已删除，仅在 macOS `Warning` 内存压力下按 LRU 保留 3 个（`WARN_PRESSURE_CAP`），`tab_sleep_minutes` 默认值由 30 改为 120。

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
2. **P1 — 让 `idle.rs` 感知扩展活动并自动解冻**（已完成，`11ddae6`：`BrowserWindow::extension_holds` 让侧边栏/扩展访问持有的标签页免于冻结与休眠，扩展桥访问标签页时调用 `unfreeze_tab`）：
   - 在 `BrowserWindow::tab_use` / `agent_holds`（`app/src/browser/idle.rs:274-315`）中把关联了打开的扩展侧边栏或 `chrome.debugger` 的标签页纳入防冻结/防休眠保护；
   - 扩展桥访问或聚焦标签页时自动调用 `webview.unfreeze()`。
3. **P1 — 消除 `host.html` 重载竞态与丢包**（已完成，`e070513`、`11ddae6`：可选链 `__orbitHold?.`/`__orbitReply?.`，`hello` 后重投在途调用）：
   - `app/src/browser/extensions.rs:1052-1056` 增加 URL/加载状态判重，避免无条件重载已就绪的 `host.html`；
   - `app/src/browser/extensions.rs:1339, 1350` 改为 `window.__orbitHold?.(...)` / `window.__orbitReply?.(...)`；
   - `app/src/extensions/shim.js:85-89` 在收到重载后的 `hello` 时，对 `pending` 中已 `ack` 未回包的调用重新投递并恢复超时/重发保护。
4. **P2 — 主线程卡顿采样与协议提示**：采样排查 15.3s `cef=` 阻塞源；若用户需读取本地 HTML，引导使用 `http://127.0.0.1:<port>` 而非 `file://`。

### 临时规避方式
- 根因 B/C 修复后，冻结与休眠不再影响侧边栏正在访问的标签页，无需再控制标签页数量或停留时间；剩余的失败主要来自根因 A（冷启动、Service Worker 重启后首次读取网页超时），可稍等后重试；
- 一旦扩展侧边栏卡住，先关闭并重新打开侧边栏（必要时重载扩展）；本地文件改用本地 HTTP 服务（`http://localhost:...`）。

### 待与用户确认项
1. 你说的“本地网页”是指 `http://localhost:*` / `http://127.0.0.1:*` 本地开发服务、`file://` 本地 HTML 文件，还是浏览器当前打开的普通标签页？
2. 失连通常发生在切走标签页/切 Space 几分钟后，还是停留在当前页面静置 10 分钟以上后？

---

<a id="bug-003"></a>
## BUG-003：在拓展内使用 Typeless 时光标可见但文字无法输入到输入框

- **状态**：`已修复`（`e070513`、`c348f3f`）；修复日期 2026-12-08；涉及 `app/src/browser/extensions/windows.rs`、`app/src/browser/extensions.rs`、`app/src/browser.rs`、`app/src/actions.rs`、`crates/gpui-cef/src/platform/cef/native.rs`
- **根因**（三层同时堵死剪贴板 `Cmd+V`、`CGEvent` 逐字输入、辅助功能三条输入路径）：
  1. 扩展侧边栏不是标签页，`BrowserWindow::edit` 把 `Paste` 等编辑动作无条件发给 `active_webview()`（主标签页）；
  2. `PopupWindow` / `ExtensionWindow` 未挂编辑动作处理，`PopupWindow`（`NSPanel`）的菜单动作还会落到背后的主窗口；
  3. `NativeView::take_keyboard(false)` 不检查 `has_keyboard()` 就抢回 `firstResponder`，`take_keyboard(true)` 把容器 `CefBrowserHostView` 而非 `RenderWidgetHostViewCocoa` 设为第一响应者。
- **修复**：通用 `on_webview_edit_actions(el, page)` 把 6 个编辑动作直接派发给目标 Webview 并阻断冒泡；`take_keyboard` 加守卫并递归查找可接收焦点的子视图。
- **验证**：`on_webview_edit_actions` 与 `take_keyboard` 单测。
- **完整排查记录**：`git show c348f3f:docs/bugs.md`

---

<a id="bug-004"></a>
## BUG-004：扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界

- **状态**：`已修复`（`11ddae6`、`c348f3f`）；修复日期 2026-12-08；涉及 `app/src/browser/extensions.rs`、`app/src/browser/extensions/popover.rs`、`app/src/browser/extensions/menus.rs`、`app/src/window_chrome.rs`
- **根因**：扩展图标已迁到工具栏右侧，但 4 个入口仍按旧左侧边栏“左上角向右展开”定位且无边界钳制；动态尺寸只 `resize` 不重算原点、不参考工作区；`open_popup` 漏传 `display_id`；`POPUP_SIZE_SCRIPT` 测量脆弱且未乘 `zoom_factor`。
- **修复**：纯函数 `compute_popup_bounds(anchor, content_size)` 右对齐并双向钳制进 `visible_bounds()`；`window_chrome.rs` 新增经 `on_next_turn` 异步执行的原子 `set_popup_frame`（避免 `BorrowMutError` 与 `320×120` 闪现），透传 `display_id`，并加固尺寸脚本。
- **验证**：8 项 `compute_popup_bounds` 单测及 `a_window_is_clamped_to_stay_fully_inside_its_screen`。
- **完整排查记录**：`git show c348f3f:docs/bugs.md`

---

<a id="bug-005"></a>
## BUG-005：UTF-8 字节切片 Panic 与 URL 权威解析（`\` 分隔符）缺陷

- **状态**：`已修复`（`acedef9`、`b98faca`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/adblock.rs`、`crates/orbit-agent/src/script/transform.rs`、`app/src/url.rs`、`app/src/extensions/access.rs`
- **根因**：`adblock::ends_with_ignore_ascii_case` 对非 ASCII 主机做字节切片 Panic；`transform.rs` 对非字母数字多字节字符仅前进 1 字节导致下轮 `&src[start..]` 越界；`url::{display_host, host_range}` 与 `access::Address::parse` 漏掉 `\` 权威分隔符、大小写 `scheme` 及 IPv6 `[...]` 端口解析。
- **修复**：`adblock` 改用 `as_bytes()` 比较；`transform.rs` 按 `char::is_alphanumeric()` / `ch.len_utf8()` 消费标点；`url.rs` 与 `access.rs` 统一 `['/', '?', '#', '\\']`、小写 `scheme` 与 IPv6 `[...]` 解析。
- **验证**：`just fmt-check && just clippy && just test`（全量单测通过，含新增 UTF-8/反斜杠/IPv6 回归用例）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-006"></a>
## BUG-006：Web-to-Native `page_channel` `Symbol.for` 劫持与 CRX ZIP 校验绕过

- **状态**：`已修复`（`acedef9`、`b98faca`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/mod.rs`、`app/src/bin/helper.rs`、`app/src/page_scripts/*.js`、`app/src/page_channel.rs`、`app/src/browser/{page_events,share,notifications,extensions/store_page}.rs`、`app/src/extensions/{crx.rs,../extensions.rs}`
- **根因**：`page_channel` 依赖可被网页篡改的 `window[Symbol.for(...)]` 并在多桥接间共用 Token；CRX `check_zip` 仅扫描尾部 `PK\x05\x06` 而未校验 `comment_len`、`cd_offset + cd_size == end` 及流式解压真实字节。
- **修复**：将网页桥接迁至私有词法 IIFE + `CefProcessMessage("orbit.page.reply")`（`window` 零暴露，Token 在 `JSON.stringify` 外拼接）并按命名空间隔离 `PageChannels`；移除 `/usr/bin/unzip`，在 `crx.rs` 实现严格 EOCD/模式校验与 `flate2` 纯 Rust 流式解压限额及 CRC-32 校验。
- **验证**：`just test`（含跨命名空间 Token 隔离、`is_secure`、伪造 EOCD/ZIP 炸弹/符号链接拒绝及 Deflate CRC 单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-007"></a>
## BUG-007：`Sedna.log` 泄露完整访问 URL 及 Adblock 选择器 `@import` 注入

- **状态**：`已修复`（`acedef9`、`b98faca`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/{page,adblock}.rs`、`app/src/browser/extensions/windows.rs`、`app/src/feedback.rs`
- **根因**：`page.rs:515` 与 `extensions/windows.rs:863` 在 `INFO`/`WARN` 日志输出完整拦截 URL；`adblock::sanitize_cosmetic_selector` 未拦截 `;`/`@`/`/*`/`\` 且无自定义规则文件/URL 长度上限。
- **修复**：将含 URL 日志降级为 `log::debug!`，并在 `feedback::log_to_send` 增加 `scheme://` 与 `USERPROFILE` 脱敏；`adblock.rs` 拒绝 `;`/`@`/`/*`/`*/`/`\` 并限制选择器长度/数量、4 MiB 自定义规则读取及 16 KiB URL 检查上限。
- **验证**：`just test`（含 CSS 注入/规则上限/URL 脱敏单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-008"></a>
## BUG-008：CEF 桥接并发安全缺陷（Pump 重入、IO 线程持 `Rc<PageState>`、OSR 缓冲回收撕裂与 `nsapp` 异常未恢复）

- **状态**：`已修复`（`3d20daa`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/{pump,page,capture,copy,nsapp,devtools_pipe,devtools_ffi,mod}.rs`、`crates/gpui-cef/src/devtools_router.rs`、`app/src/bin/helper.rs`
- **根因**：60Hz `CFRunLoopTimer` 无重入守卫且可丢弃 `RUNTIME_EVENTS`；`InnerRequestHandler` 将 `!Send` `Rc<PageState>` 暴露给 CEF IO 线程；`OsrFrameHandle` 未保留 `CVPixelBuffer` 且 `encode_cached` 存在 `seed` TOCTOU 及缺少 `scale_factor`；`nsapp` `send_event` 与 `Runtime::start` 错误路径缺少 RAII 恢复；`devtools_pipe` EOF 未调 `router.end_all()` 且 `helper.rs` 丢弃 `execute_process` 退出码。
- **修复**：`pump.rs` 增加 `IN_TICK` RAII 守卫与 `RuntimeListenerGuard`；`page.rs` 用 `UiThreadOnly` 将跨线程析构投递回 UI 线程；`capture.rs`/`copy.rs` 持有 `CVPixelBuffer`、用锁内 `seed`、`scale_factor` 缓存键、Metal 空指针校验与失败 `flush(0)`；`nsapp`/`mod.rs` 改用 RAII/后置标记；`devtools_router`/`pipe`/`ffi` 原子关闭并透传 `helper.rs` 退出码。
- **验证**：`just fmt-check && just clippy && just test`（全量通过，含 `pump`/`capture`/`devtools_router`/`devtools_pipe` 新单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-009"></a>
## BUG-009：GPU `sprite_atlas` 纹理泄漏、`AgentIsland` 主线程空转及子窗口孤儿泄漏

- **状态**：`已修复`（`3d20daa`）；修复日期 2026-12-10；涉及 `app/src/browser/{agent_pip,space_preview,agent_island,meeting,share,shared}.rs`、`app/src/browser.rs`、`app/src/window_chrome.rs`、`crates/gpui-cef/src/platform/cef/shared.rs`
- **根因**：`AgentPipWindow` 覆盖预览图未 `drop_image`；窗口更新期间 `cx.drop_image(img, None)` 跳过正在更新的当前窗口且 `FrameSlot::stale_cpu` 仅存 1 帧；`AgentIslandWindow` 每帧重配玻璃层且隐藏后无限轮询；`CallWindow`/`SharePicker` 缺释放监听且 `window_chrome::COVERS` 存裸指针。
- **修复**：`AgentPipWindow`、`space_preview`、`shared` 与 `browser` 统一通过 `cx.defer` 延迟驱逐 `sprite_atlas` 纹理并校验空间存活；`FrameSlot::stale_cpu` 改为 `Vec`；`AgentIslandWindow` 缓存主题配置并在隐藏时停轮询/停动画；`CallWindow`/`SharePicker` 补齐释放清理，`window_chrome` 改用 `NSUserInterfaceItemIdentifier` 查找子视图。
- **验证**：`just test` + `just smoke`（23 ok）+ `just verify --leak`（12 ok，`cycle-leak-probe` 6 轮 RSS `1260.4 -> 1260.4 MB`，delta `+0.0 MB`）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-010"></a>
## BUG-010：`idle.rs` 归档与冻结竞态/30s 抖动、`Level::Warning` 误杀音频及标签关闭清理遗漏

- **状态**：`已修复`（`3d20daa`）；修复日期 2026-12-10；涉及 `app/src/browser/idle.rs`、`app/src/browser.rs`、`app/src/downloads.rs`
- **根因**：`tend_idle_tabs` 同 tick 先 `ask_if_idle` 解冻又立即 `freeze_tab`，且回答 `"true"` 的标签每 30s 抖动；`Level::Warning` 未保护 `playing_audio` 却放过已结束 Agent Space；`archive_tabs`/`clear_unpinned`/`delete_space` 漏清关联状态；`Downloads::List` 漏判瞬时终态且内存中无界增长。
- **修复**：`to_freeze` 排除 `idle.asked` 并引入 `300s` `BUSY_BACKOFF`；`stays_awake()` 保护 `playing_audio`，`Level::Warning` 纳入空闲 Agent Space；`sleep_tab`/`on_idle_answer` 补齐异步前二次校验；抽离 `teardown_tab_page` 并限制 `self.closed`/`recent_cleared_urls`/`Downloads::List` 内存上限。
- **验证**：`just test`（含 `idle`/`browser`/`downloads` 新单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-011"></a>
## BUG-011：分屏多窗格跨 Space 污染、关闭活动窗格白屏与 `Cmd+9`/拖拽/全屏/Little 窗口状态机缺陷

- **状态**：`已修复`（`9e932bb`）；修复日期 2026-12-10；涉及 `app/src/browser/{split,tabdrag,fullscreen,little,session,links}.rs`、`app/src/browser.rs`
- **根因**：`Splits.layout`/`extra_panes` 为窗口全局状态致跨 Space 污染；`remove_from_split` 先删后算 `base_pair_in_view()` 致白屏；`Splits::together`/`agent_split_join` 漏隐藏原生视图；`Cmd+9` 按 `tabs().len()` 索引更短的 `sidebar_order()`；`fullscreen`/`tabdrag`/`little`/`links` 存在过渡定时器、置顶分区与 `NO_TAB` 挂靠漏洞。
- **修复**：`Splits` 改为按 `space_id` 隔离多窗格布局；`remove_from_split` 先算回退并经 `activate()` 切换；`Cmd+9` 改用 `sidebar_order().last()`；统一 `close_tab`/`tear_off`/`fullscreen`/`tabdrag`/`little`/`links` 守卫与清理。
- **验证**：`just fmt-check && just clippy && just test`（含 `split`/`fullscreen`/`browser` 新单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-012"></a>
## BUG-012：WAL Cookie 库只读导入失败、导入并发下标越界/死锁、Profile 切换漏迁 Favorites 与 `CloneSpace` 误删在用目录

- **状态**：`已修复`（`9e932bb`）；修复日期 2026-12-10；涉及 `app/src/browser_import/{cookies,history,firefox,plan,tests,../browser_import}.rs`、`app/src/browser/{import,profiles,agent}.rs`、`app/src/sync.rs`
- **根因**：`read_cookie_db` 以只读打开 WAL 副本且未过滤容器/CHIPS 分区字段；`SpacePlan::target` 存易失 `Vec` 下标且 `IMPORTING` 缺 RAII 保护；`set_space_profile` 漏迁 `favorites`；`CloneSpace` 保留标签后直接 `remove_dir_all` 删掉在用临时目录；`sync::parse` 未过滤控制字符 `profile`。
- **修复**：`read_cookie_db` 改用读写副本并过滤 `originAttributes`/`top_frame_site_key`；`SpacePlan::target` 改为稳定 `space_id` 并引入 `ImportGuard`；`set_space_profile` 与 `CloneSpace` 保留路径同步迁移标签/Favorites；`sync::parse` 校验 `sanitize_profile`。
- **验证**：`just test`（含 WAL Cookie/分区/NULL 标题/`ImportGuard`/Arc/Profile 单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-013"></a>
## BUG-013：Agent `FastRouter` 绕过暂停/线程池饿死/路由错乱、持久任务泄漏与 `Page::attach_with_ffi` 线程泄漏

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/agent/{fast_router,tools,page,server,mod,snapshot,pinned_context}.rs`、`app/src/browser/agent.rs`、`app/src/page_scripts/agent_renderer.js`

### 现象与复现线索
- 用户按 `Esc`/点击接管或 Hub 暂停 Agent 后，`eval`/`snapshot`/`wait` 等热路径仍可继续在后台执行甚至修改页面；4 个并发长 `wait`/`eval` 即可饿死全局热路径线程池并卡死所有会话。
- 切换 Space 或传显式 `tab` 参数后，无 `tab` 热路径调用会错打到旧 Space 暂存标签或非活动标签；并发首次 attach 同标签会泄漏重复 `devtools-events-*` 线程；持久任务认领/新建不释放旧工作区导致用户 Space 永久锁定。
- `agent_renderer.js` 在长页面持续积累死 `WeakRef`，且一次提取后全文档 `MutationObserver` 永不拆卸。

### 根因与代码原理
1. **`fast_router.rs:34, 134-155, 325-331, 447-456` & `browser/agent.rs:2024-2165`**：`agent_stop`/`toggle_agent_pause`/`hand_off` 未同步更新 `FastConn::paused`；全应用共享 4 个 `agent-fast-*` 线程，且 `Page::eval`（`page.rs:3640-3656`）不检查 `cancel_flag()`。
2. **`tools.rs:1605-1736, 2115-2121, 2419-2430` & `server.rs:201-214`**：`page_of` 对显式 `tab` 也覆盖 `active_tab`；`agent_enters` 切空间未刷新 `fast_router`；热路径越过队列中在途慢路径变更抢跑。
3. **`tools.rs:1888-1968, 6359-6540` & `mod.rs:721-746`**：`task_create`/`task_claim` 未调 `detach_current_workspace`，且 UI 关闭已分离任务 Space 时 `connection == 0` 无法清理 `Agents::tasks`。
4. **`page.rs:1087-1186` & `snapshot.rs:812-846` & `pinned_context.rs:367-404` & `agent_renderer.js:279-356`**：`Page::attach_with_ffi` 释放锁后才插入 `SESSIONS` 导致 TOCTOU 重复起线程；`batch(then_snapshot: true)` 丢失 `frame_id` 且忽略子 iframe；`pinned_context` 将错误文案写入缓存；`agent_renderer.js` 无 teardown。

### 修复方案
1. 接管/暂停/`hand_off` 同步调用 `FastRouter::set_paused`；将长 `wait` 移出 4 线程池或池满回退 `background_executor`，让 `Page::eval` 响应 `cancel_flag()`；增加 `slow_pending` 屏障保证流水线顺序。
2. 仅无显式 `tab` 时更新 `fast_router.active_tab`，切空间刷新状态；`task_create`/`task_claim` 先分离旧工作区并按 `space_id` 清理 `Agents::tasks`。
3. 为 `Page::attach_with_ffi` 加单飞锁；修复 `batch`/iframe `frame_id` 与错误缓存；为 `agent_renderer.js` 增加 `FinalizationRegistry` 清扫与 detach/`pagehide` 拆卸。

---

<a id="bug-014"></a>
## BUG-014：`sedna` CLI/MCP 取消与断连竞态、QuickJS 转换器语法错误、`sedna record` 失效与 `wait.conditions` 契约漂移

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `crates/orbit-agent/src/{mcp,client,tools,protocol,record,bin/orbit}.rs`、`crates/orbit-agent/src/script/{transform,sdk.js,sdk.d.ts,runtime,session_host}.rs`、`crates/orbit-agent/assets/SKILL.md`

### 现象与复现线索
- `sedna mcp` 下刚发出的 `tools/call` 若立刻收到 `notifications/cancelled`，取消通知可能被静默丢弃；连接异常断开时无超时调用可能永久挂起。
- `sedna record <name>`（不带 `--url`）在全新连接上总是找不到活动标签；`tools.rs` 文档描述 `wait.conditions` 使用 `for`，而服务端实际要求 `kind` 并直接拒绝 `for`。
- QuickJS 转换器遇带行尾注释的 `1 + 2 // note\n;` 报 `SyntaxError`；`function f() {}` 重写缺分号导致后续 `[1,2]` 触发 ASI 报错。

### 根因与代码原理
1. **`mcp.rs:141-196, 324-340` & `client.rs:97-128, 275-308, 354-412`**：`in_flight.insert` 延迟到工作线程内执行；`client.rs` 的 `open` 与 `waiting` 分锁导致断连漏唤醒；`should_auto_launch` 误将 `ORBIT_DEV_AGENT_SOCKET` 当作默认路径触发 `/usr/bin/open` 僵尸子进程。
2. **`transform.rs:854-912, 1059-1078`**：auto-return 在行注释末尾直接拼 `);`；`rewrite_fn_decl` 缺分号且破坏函数提升；`extract_object_prop_binding` 误匹配默认值三元表达式中的 `:`。
3. **`tools.rs:589-593`、`sdk.js:407, 657-661`、`bin/orbit.rs:703-720, 1330-1429`、`SKILL.md`**：`wait.conditions` 契约与 `app/src/agent/tools.rs:4044` 漂移；`record` 未调 `take_over` 且读 `active` 而非 `showing`；`sedna run` 丢弃 `out.image`；多处提示仍写旧名 `orbit`。

### 修复方案
1. `mcp.rs` 在 `receive()` 同步插入 `in_flight`；`client.rs` 将 `open` 纳入 `waiting` 互斥锁并修复 `should_auto_launch` 与 `open` 子进程回收。
2. 修复 `transform.rs` 行注释换行、函数声明分号/提升与默认值 `:` 扫描。
3. 对齐 `wait.conditions` / `sdk.d.ts` / `SKILL.md` 契约，修复 `sedna record`（调用 `take_over` + 读取 `showing`）与 `sedna run` 图像输出，统一 CLI 文案为 `sedna`。

---

<a id="bug-015"></a>
## BUG-015：扩展 Hub 死窗口锁死安装、弹窗误关与跨 Profile 侧边栏残留、`shim.js` 破坏 `lastError` 及更新检查无超时

- **状态**：`已修复`（`9e932bb`）；修复日期 2026-12-10；涉及 `app/src/browser/extensions.rs`、`app/src/browser/extensions/{windows,menus,updates}.rs`、`app/src/extensions/{shim,host}.js`、`app/src/extensions.rs`
- **根因**：`Hub::windows` 仅在 `extensions` 非空时清理致安装/聚焦锁死；`PopupWindow` 激活监听未校验窗口 ID 且缺释放清理；跨 Profile 切换未隐藏旧侧边栏；`MENUS`/快捷键跨 Profile 混用；`shim.js` `failWith` 破坏 `lastError` accessor、`host.js` `seen` 无界；`ureq` 无超时可锁死 `checking_updates`。
- **修复**：入口清理死窗口与观察器句柄；`PopupWindow` 按 `window_id` 精确关闭并加 `on_release`；跨 Hub 隐藏非当前 Profile 侧边栏；`MENUS`/快捷键按 Profile 隔离聚合；修复 `shim.js`/`host.js` 并为 `ureq` 配置超时与原子 staging 路径。
- **验证**：`just test`（含 `popup_matches_window`/`MENUS` 分区/staging nonce/`sidePanel` 单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-016"></a>
## BUG-016：GPUI 主界面交互与视觉缺陷（Emoji 框失焦、浅色 `Graphite` 光标不可见、Hub 状态点偏色、`TextInput` 无横向滚动、`TRACKED_PARENTS` 丢悬停与 `SiteInfo` 错位）

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/browser/{space_dialog,hub,site_info,rename}.rs`、`app/src/{style,command_bar,text_input,ui}.rs`、`crates/gpui-cef/src/platform/cef/native.rs`

### 现象与复现线索
- 在 Space 编辑弹窗中点击 Emoji 搜索框无法聚焦、无法用鼠标定位光标或拖选文本。
- 浅色模式下默认 `Graphite` 主题的 `CommandBar` 与 `SpaceDialog` 输入框光标、选区及选中建议行对比度仅 ~1.08:1，几乎隐形。
- `BrowserHub` 顶栏 Space 颜色状态点严重偏色或近乎透明；长 URL 输入超出 `TextInput` 宽度后光标脱框不可见；关闭旧窗口再开新窗口后网页区丢失鼠标悬停与光标变化；`#site-info` 弹框错锚在旧左侧 `(10, 86)` 且无滚动条。

### 根因与代码原理
1. **`space_dialog.rs:1852-1981` & `text_input.rs:352-370`**：外层 `panel` 无条件拦截 `on_mouse_down` 拉回焦点，Emoji 输入框外层未 `stop_propagation()`。
2. **`style.rs:283-289` & `command_bar.rs:342, 815`**：`SpaceTheme::glow()` 忽略 `is_dark()` 恒返回 90% 亮度的 `#e3e5e7`。
3. **`hub.rs:534` & `ui.rs:27-33`**：`current_space_accent`（24-bit RGB）被直接传入期望 32-bit RGBA 的 `status_dot`。
4. **`text_input.rs:655-906`**：未维护 `scroll_offset_x`；`character_index_for_point` `point.x - line_point.x` 恒等于容器原点；`rename.rs` 用 `LineEdit` 导致标签重命名不支持 CJK IME。
5. **`native.rs:240-243, 445-479` & `site_info.rs:22, 378-448`**：`TRACKED_PARENTS` 缓存裸指针发生 ABA 误判跳过 `addTrackingArea:`；`SiteInfo` 坐标硬编码旧侧边栏位置且无 `max_h` 滚动。

### 修复方案
1. Emoji 搜索框外层增加 `stop_propagation()` 聚焦处理；`SpaceTheme::glow()` 感知 `is_dark()` 或浅色模式改用 `accent()`；`hub.rs:534` 左移补 `| 0xff`。
2. `TextInput` 增加 `scroll_offset_x`、修正 `character_index_for_point`、清理 `marked_range`/`completion`；移除 `TRACKED_PARENTS` 改查 `[parent trackingAreas]`；修正 `SiteInfo` 锚点与滚动，并将标签重命名迁至 `TextInput`。

---

<a id="bug-017"></a>
## BUG-017：内置网页与悬浮层缺陷（`welcome` 缺样式与切语言覆写、`SettingsWindow` 越界/不刷新、`AgentPip` 遮挡与串帧、`hint_mode` 盲区与偏移）

- **状态**：`待修复`（优先级：`P2`）；发现日期 2026-12-10；涉及 `app/src/extensions/{welcome.html,welcome.css,welcome.js,settings.js}`、`app/src/browser/{settings_window,agent_pip}.rs`、`app/src/page_scripts/hint_mode.js`

### 现象与复现线索
- 欢迎页 Safari 导入步骤按钮无边框样式，切换语言后已扫描完的引导文案被重置回“正在查找此 Mac 上的其他浏览器…”，且完成导入后 `importing` 未复位导致按钮永久禁用。
- 设置窗口在屏幕边缘打开时可能越界到菜单栏下或屏幕外；增删 Space 后设置页 Agents 标签页空间列表不刷新；`AgentPipWindow` 被底部 Dock 遮挡、状态标签未汉化且快速切换 Space 时偶发旧画面串帧。
- `hint_mode` 无法标注同源 iframe 内控件，且在 `<html>` 含 CSS `transform` 时徽标整体偏移。

### 根因与代码原理
1. `welcome.css` 缺失 `.guide`/`.drop`；`welcome.js:408-459` `onLang` 重跑 `applyI18n` 覆盖 `#import-lead` 且 `state.done` 未重置 `importing = false`。
2. `settings_window.rs:68-71` 未钳制进 `display.visible_bounds()`；`settings.js:386-425` 广播未刷 `#agent-spaces` 且校验失败前清空输入框。
3. `agent_pip.rs:136-240, 550-705` 使用 `display.bounds()` 而非 `visible_bounds()`、硬编码英文状态比较、异步解码缺 `(space_id, capture_gen)` 校验。
4. `hint_mode.js:57-256` 未遍历 `iframe.contentDocument`、未在 `scroll`/`resize`/`blur` 关闭或补偿 `<html>` 变换。

### 修复方案
- 补齐 `welcome.css` 样式与状态复位、钳制 `SettingsWindow` 与 `AgentPip` 到 `visible_bounds()`、本地化 PiP 状态并加代次校验、增强 `hint_mode.js` 同源 iframe 支持与几何/输入防护。

---

<a id="bug-018"></a>
## BUG-018：CI/打包/跨平台与测试基建缺陷（Nightly 缺 `--skip-preflight`、开源声明漏 `sedna` 依赖、Windows 管道缺 Owner 校验与 `SetTimer` 饿死）

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `.github/workflows/nightly.yml`、`xtask/src/{notices,bundle,preflight}.rs`、`crates/orbit-agent/src/socket.rs`、`crates/gpui-cef/src/platform/cef/pump.rs`、`scripts/{backup-profile.sh,symbolize-crash.sh,smoke_test.py,agent_harness_pkg/verify.py}`

### 现象与复现线索
- Nightly Release 工作流在 CI 上必然在编译前因缺少本地 GUI `preflight` 标记直接失败；发布包 `THIRD_PARTY_NOTICES.txt` 遗漏 `sedna` CLI 专属依赖（含 QuickJS-NG）。
- Windows 端命名管道使用可预测全局名称且客户端不校验服务端所有者 SID（存在本地跨用户抢注/MitM/DoS 风险），且 `WM_APP_SCHEDULE` `SetTimer` 可被高频调度推迟饿死。
- 增量打包原地覆盖 Mach-O 易在 Apple Silicon 触发 vnode 签名缓存失效；`backup-profile.sh` 因未删 `cli.sock` 在 `ditto` 报错；`symbolize-crash.sh` 仍查找旧目录 `Orbit Browser Releases`；`verify.py` 存在 20ms 硬超时、掩盖异常的 `finally` 及全局扫描 `__session-host` 误报。

### 根因与代码原理
1. `.github/workflows/nightly.yml:59-60` 调用 `xtask release` 未传 `--skip-preflight`。
2. `xtask/src/notices.rs:62-111` 仅遍历 `orbit-browser` 依赖图，未并入独立的 `orbit-agent` 二进制依赖。
3. `crates/orbit-agent/src/socket.rs:27-54, 841-892`（Windows 分支）无用户 SID 隔离与 `GetSecurityInfo` 校验；`pump.rs:558-566`（Windows）每次重设 `SetTimer` 推后截止时间。
4. `xtask/src/bundle.rs:215-342` 未先 `remove_file`/原子替换可执行文件；脚本与 `justfile` 残留旧产品名或平台硬编码。

### 修复方案
1. `nightly.yml` 补 `--skip-preflight`；`notices::shipped` 合并 `orbit-browser` 与 `orbit-agent` 依赖并加单测。
2. Windows 管道名纳入用户 SID/随机密钥并校验服务端 `OWNER_SECURITY_INFORMATION`；Windows `pump.rs` 仅在 `wanted < next_fire` 时重设 `SetTimer`。
3. `bundle.rs` 覆盖前先 `remove_file`；修复 `backup-profile.sh`、`symbolize-crash.sh`、`justfile`、`preflight.rs`、与 `verify.py`/`smoke_test.py` 稳定性问题。
