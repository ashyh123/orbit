# Sedna Bug 台账

记录用户反馈并经代码定位确认的 Bug、底层原理与待实施修复方案。**默认攒批集中修复**；每条修复并过验证门禁后更新状态为 `已修复`，并把条目压缩为根因、修复、验证与提交摘要（完整排查过程留在 git 历史中）。

## 索引

| ID | 状态 | 标题 | 涉及模块 | 发现日期 |
|---|---|---|---|---|
| [BUG-001](#bug-001) | 已修复 | 网页全屏未进入原生全屏时永久卡死（顶栏消失、悬停侧边栏失效、交通灯叠字） | `app/src/browser/fullscreen.rs`, `app/src/browser.rs` | 2026-12-07 |
| [BUG-002](#bug-002) | 部分修复 | 拓展区（Extension Side Panel）运行一段时间后无法连接本地网页且读不到网页内容 | `crates/gpui-cef/`, `app/src/browser/idle.rs`, `app/src/browser/extensions.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-08 |
| [BUG-003](#bug-003) | 已修复 | 在拓展内使用 Typeless 语音输入时，光标可见但文字无法输入到输入框 | `app/src/browser/extensions/windows.rs`, `app/src/browser/extensions.rs`, `app/src/browser.rs`, `crates/gpui-cef/src/platform/cef/native.rs` | 2026-12-08 |
| [BUG-004](#bug-004) | 已修复 | 扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界（右侧溢出裁切、动态尺寸不重定位） | `app/src/browser/extensions.rs`, `app/src/browser/extensions/popover.rs`, `app/src/browser/extensions/menus.rs`, `app/src/window_chrome.rs` | 2026-12-08 |
| [BUG-005](#bug-005) | 待修复 | [P1 安全/崩溃] UTF-8 字节切片 Panic 与 URL 权威解析（`\` 分隔符）缺陷 | `crates/gpui-cef/src/platform/cef/adblock.rs`, `crates/orbit-agent/src/script/transform.rs`, `app/src/url.rs`, `app/src/extensions/access.rs` | 2026-12-10 |
| [BUG-006](#bug-006) | 待修复 | [P1 安全] Web-to-Native `page_channel` `Symbol.for` 劫持与 CRX ZIP 校验绕过 | `app/src/page_channel.rs`, `app/src/browser/share.rs`, `app/src/extensions/crx.rs`, `app/src/extensions.rs` | 2026-12-10 |
| [BUG-007](#bug-007) | 待修复 | [P2 安全/隐私] `Sedna.log` 泄露完整访问 URL 及 Adblock 选择器 `@import` 注入 | `crates/gpui-cef/src/platform/cef/{page,adblock}.rs`, `app/src/browser/extensions/windows.rs`, `app/src/feedback.rs` | 2026-12-10 |
| [BUG-008](#bug-008) | 待修复 | [P1 并发/内存] CEF 桥接并发安全缺陷（Pump 重入、IO 线程持 `Rc<PageState>`、OSR 缓冲回收撕裂与 `nsapp` 异常未恢复） | `crates/gpui-cef/src/platform/cef/{pump,page,capture,copy,nsapp,devtools_pipe,devtools_ffi,mod}.rs`, `crates/gpui-cef/src/devtools_router.rs` | 2026-12-10 |
| [BUG-009](#bug-009) | 待修复 | [P1 内存/性能] GPU `sprite_atlas` 纹理泄漏、`AgentIsland` 主线程空转及子窗口孤儿泄漏 | `app/src/browser/{agent_pip,space_preview,agent_island,meeting,share,shared}.rs`, `app/src/browser.rs`, `app/src/window_chrome.rs` | 2026-12-10 |
| [BUG-010](#bug-010) | 待修复 | [P1 逻辑/内存] `idle.rs` 归档与冻结竞态/30s 抖动、`Level::Warning` 误杀音频及标签关闭清理遗漏 | `app/src/browser/idle.rs`, `app/src/browser.rs`, `app/src/downloads.rs` | 2026-12-10 |
| [BUG-011](#bug-011) | 待修复 | [P1 逻辑] 分屏多窗格跨 Space 污染、关闭活动窗格白屏与 `Cmd+9`/拖拽/全屏/Little 窗口状态机缺陷 | `app/src/browser/{split,tabdrag,fullscreen,little,session,links}.rs`, `app/src/browser.rs` | 2026-12-10 |
| [BUG-012](#bug-012) | 待修复 | [P1 逻辑/安全] WAL Cookie 库只读导入失败、导入并发下标越界/死锁、Profile 切换漏迁 Favorites 与 `CloneSpace` 误删在用目录 | `app/src/browser_import/{cookies,history,firefox}.rs`, `app/src/browser/{import,profiles,agent}.rs`, `app/src/sync.rs` | 2026-12-10 |
| [BUG-013](#bug-013) | 待修复 | [P1 并发/逻辑] Agent `FastRouter` 绕过暂停/线程池饿死/路由错乱、持久任务泄漏与 `Page::attach_with_ffi` 线程泄漏 | `app/src/agent/{fast_router,tools,page,server,mod,snapshot,pinned_context}.rs`, `app/src/browser/agent.rs`, `app/src/page_scripts/agent_renderer.js` | 2026-12-10 |
| [BUG-014](#bug-014) | 待修复 | [P1 逻辑/并发] `sedna` CLI/MCP 取消与断连竞态、QuickJS 转换器语法错误、`sedna record` 失效与 `wait.conditions` 契约漂移 | `crates/orbit-agent/src/{mcp,client,tools,protocol,bin/orbit}.rs`, `crates/orbit-agent/src/script/{transform,sdk.js,runtime,session_host}.rs` | 2026-12-10 |
| [BUG-015](#bug-015) | 待修复 | [P1 逻辑/UI] 扩展 Hub 死窗口锁死安装、弹窗误关与跨 Profile 侧边栏残留、`shim.js` 破坏 `lastError` 及更新检查无超时 | `app/src/browser/extensions.rs`, `app/src/browser/extensions/{windows,menus,updates}.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-10 |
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

- **状态**：`已修复`（`e070513`、`c348f3f`）；修复日期 2026-12-08；涉及 `app/src/browser/extensions/windows.rs`、`app/src/browser/extensions.rs`、`app/src/browser.rs`、`app/src/actions.rs`、`crates/gpui-cef/src/platform/cef/native.rs`
- **根因**（三层同时堵死剪贴板 `Cmd+V`、`CGEvent` 逐字输入、辅助功能三条输入路径）：
  1. 扩展侧边栏不是标签页，`BrowserWindow::edit` 把 `Paste` 等编辑动作无条件发给 `active_webview()`（主标签页）；
  2. `PopupWindow` / `ExtensionWindow` 未挂编辑动作处理，`PopupWindow`（`NSPanel`）的菜单动作还会落到背后的主窗口；
  3. `NativeView::take_keyboard(false)` 不检查 `has_keyboard()` 就抢回 `firstResponder`，`take_keyboard(true)` 把容器 `CefBrowserHostView` 而非 `RenderWidgetHostViewCocoa` 设为第一响应者。
- **修复**：通用 `on_webview_edit_actions(el, page)` 把 6 个编辑动作直接派发给目标 Webview 并阻断冒泡；`take_keyboard` 加守卫并递归查找可接收焦点的子视图。
- **验证**：`on_webview_edit_actions` 与 `take_keyboard` 单测。
- **完整排查记录**：`git show c348f3f:docs/bugs.md`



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

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/adblock.rs`、`crates/orbit-agent/src/script/transform.rs`、`app/src/url.rs`、`app/src/extensions/access.rs`

### 现象与复现线索
- 浏览器访问含非 ASCII 主机名的特殊协议 URL（如 `foo://中aaaaaaaa/`）时，CEF IO 线程直接触发 Panic 中止整个浏览器进程。
- 在 `sedna run` 或 MCP 脚本中传入中文标点、智能引号 `“”`、破折号 `—` 等非 ASCII 非字母数字字符（如 `，`/`；`）时，QuickJS 预处理阶段直接 Panic 崩溃。
- 网页 URL 为 `https://evil.example\@bank.com/login` 时，地址栏/权限弹框/共享弹框显示 `bank.com`，而 Chromium 实际导航至 `evil.example`（域名欺骗）。

### 根因与代码原理
1. **`adblock::ends_with_ignore_ascii_case`（`crates/gpui-cef/src/platform/cef/adblock.rs:335-337`）**：直接切片 `s[s.len() - suffix.len()..]` 而未检查 UTF-8 字符边界；在 CEF `extern "C"` IO 回调 `on_before_resource_load`（`page.rs:466`）中触发 Panic 即中止进程。
2. **`transform.rs` 标识符扫描（`crates/orbit-agent/src/script/transform.rs:414-429`）**：`is_ident_start` 将所有 `>= 0x80` 字节视作标识符起始，若首字符非字母数字，`advance_ident` 返回 `i.max(start + 1)` 仅前进 1 字节并落入多字节 UTF-8 序列中间，下一轮 `&src[start..]` 立即 Panic。
3. **`url::display_host` / `host_range`（`app/src/url.rs:4-17, 131-140`）**：与 `routes.rs:31-32` 不同，截取 authority 时遗漏 `'\\'` 分隔符，而 Chromium 将 `http(s):` 中的 `\` 视作 `/`。

### 修复方案
1. `adblock::ends_with_ignore_ascii_case` 改用字节切片比较：`s.len() >= suffix.len() && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())`。
2. `transform.rs` 仅在 `src[i..].chars().next().is_some_and(|c| c.is_alphanumeric())` 时进入标识符扫描，否则按 `ch.len_utf8()` 作为 `TokenKind::Punct` 消费。
3. `url::display_host` 与 `host_range` 统一按 `['/', '?', '#', '\\']` 截断 authority，并在 `display_host` 不区分大小写剥离 `www.`。
4. 补齐三处对应的 UTF-8 边界与 `\` 欺骗 URL 回归单测。

---

<a id="bug-006"></a>
## BUG-006：Web-to-Native `page_channel` `Symbol.for` 劫持与 CRX ZIP 校验绕过

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/page_channel.rs`、`app/src/browser/share.rs`、`app/src/extensions/crx.rs`、`app/src/extensions.rs`

### 现象与复现线索
- 恶意网页可在主 JS 世界覆写 `window.Symbol.for` 后发送 `console.debug('gpui-cef:message:orbit-notify:{"kind":"hello"}')`，直接截获原生通道 Token；在无用户手势下弹出屏幕共享选择器，或在用户选定单个窗口后窃取 `capturing` 票据并用 `getUserMedia` 静默换取全屏或任意窗口采集（绕过共享提示条）。
- 恶意 CRX 包可在真实 ZIP EOCD 注释内嵌入一个 22 字节伪造 EOCD + 1 字节尾部填充，使 `check_zip` 误判 0 个条目通过，而 `/usr/bin/unzip` 回退扫描并解压出符号链接/路径穿越/ZIP 炸弹。

### 根因与代码原理
1. **`page_channel` 暴露于可篡改的 `Symbol.for`（`app/src/page_channel.rs:87-92, 137-146`；`app/src/browser/page_events.rs:53-71`；`app/src/browser/share.rs:146-570`）**：`symbol_reply_script` 在不可信网页主世界执行 `window[Symbol.for({key})]?.({literal})`，且 `Channels::open` 对同 `(tab, origin)` 重复返回已有 Token、`PageChannels` 在 `notifications`/`share`/`store_page` 间共享同一 Token。
2. **CRX `check_zip` 校验不严（`app/src/extensions/crx.rs:186-234`；`app/src/extensions.rs:1487-1526`）**：`rposition` 查找最后一个 `PK\x05\x06` 后未校验 `end + 22 + comment_len == zip.len()` 与 `cd_offset + cd_size == end`；`MAX_UNPACKED` 轻信中央目录未解压声明大小且接受 `unzip` 退出码 `1`。

### 修复方案
1. 将网页桥接迁至渲染进程私有 `CefProcessMessage` / V8 闭包（参照 `app/src/bin/helper.rs` 的 `AGENT_RENDERER_FACTORY`）；过渡期禁止对同文档重复下发 Token、按命名空间拆分通道并在 `SharePicker` 侧强制校验用户激活。
2. 用纯 Rust ZIP 解压器替代 `/usr/bin/unzip` + 手写 EOCD 扫描，强制 `enclosed_name()`、常规文件/目录白名单与流式解压字节上限 `MAX_UNPACKED`。
3. 为 `page_channel` Token 隔离与畸形 CRX EOCD/ZIP 炸弹补齐安全单测。

---

<a id="bug-007"></a>
## BUG-007：`Sedna.log` 泄露完整访问 URL 及 Adblock 选择器 `@import` 注入

- **状态**：`待修复`（优先级：`P2`）；发现日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/{page,adblock}.rs`、`app/src/browser/extensions/windows.rs`、`app/src/feedback.rs`

### 现象与复现线索
- 用户通过“帮助 › 发送反馈”附带的 `Sedna.log` 在 `INFO`/`WARN` 级别仍会记录完整的被拦截或扩展尝试打开的 URL（含查询参数/敏感 Token），违背 `logging.rs:5-7` 与 `feedback.rs:74-75` 的无网址承诺。
- Profile 目录下的自定义 `adblock-rules.txt` 若含 `##@import url("https://attacker.example/x.css"); .ad`，会被注入所有网页的 `<style id="__orbit_adblock_cosmetic">` 顶部，加载外部样式表；且超大规则文件或超长子资源 URL 会在 CEF IO 线程无上限匹配。

### 根因与代码原理
1. `crates/gpui-cef/src/platform/cef/page.rs:515`（`on_before_browse`）使用 `log::info!("navigation filter: not going to {url}")`；`app/src/browser/extensions/windows.rs:863` 使用 `log::warn!("{extension} tried to open a page: {error}")`（其中 `error` 含完整 `{url}`）；`feedback::log_to_send` 仅脱敏 `$HOME/`。
2. `crates/gpui-cef/src/platform/cef/adblock.rs:159-187, 208-281, 369-381`：`sanitize_cosmetic_selector` 未拦截 `;`、`@`、`/*`、`*/`、`\`；`global_engine` 与 `should_block_checked` 无文件大小与 URL 长度上限。

### 修复方案
1. 将上述两处带 `{url}`/`{error}` 的日志降级为 `log::debug!`，并在 `feedback::log_to_send` 增加 `://` URL 与 Windows `USERPROFILE` 脱敏兜底。
2. 在 `sanitize_cosmetic_selector` 拒绝 `;`、`@`、`/*`、`*/`、`\` 并限制选择器数量/长度；限制 `adblock-rules.txt` 读取大小与传入匹配引擎的 URL 长度（如 16 KiB）。

---

<a id="bug-008"></a>
## BUG-008：CEF 桥接并发安全缺陷（Pump 重入、IO 线程持 `Rc<PageState>`、OSR 缓冲回收撕裂与 `nsapp` 异常未恢复）

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/{pump,page,capture,copy,nsapp,devtools_pipe,devtools_ffi,mod}.rs`、`crates/gpui-cef/src/devtools_router.rs`、`app/src/bin/helper.rs`

### 现象与复现线索
- 弹出原生右键菜单、文件选择框、打印面板、拖拽或 `window.prompt` 期间，60Hz `CFRunLoopTimer` 会递归重入 `tick()`，导致重入 `cef::do_message_loop_work()`、GPUI `App` 重复借用 Panic、或丢失 `RUNTIME_EVENTS`（下载/重启事件）。
- 标签页关闭瞬间若 CEF IO 线程持有最后一个 `CefRequestHandler` 引用，`!Send` 的 `Rc<PageState>` 会在非主线程析构引发数据竞争。
- OSR 后台帧编码偶发画面撕裂，或主线程抛出 ObjC `NSException` 后 `HANDLING_SEND_EVENT` 永久卡死在 `true`。

### 根因与代码原理
1. **`pump.rs:720-795`**：`CFRunLoopTimer` 运行于 `kCFRunLoopCommonModes` 但无重入守卫；`RUNTIME_EVENTS` 在 `RUNTIME_LISTENER` 被 `.take()` 期间也会被取空丢弃。
2. **`page.rs:489-495, 574-601, 680-702`**：`InnerRequestHandler` 直接持有 `Rc<PageState>`，而 `auth_credentials` 与 `resource_request_handler` 运行于 CEF IO 线程。
3. **`capture.rs:239, 302-449` & `copy.rs:53-111`**：`OsrFrameHandle::from_pixel_buffer` 仅 `CFRetain` `IOSurface` 而未持有 `CVPixelBuffer` 或 `IOSurfaceIncrementUseCount`，导致 `CVPixelBufferPool` 提前回收正被后台读取的缓冲；`encode_cached` 在锁外读 `seed` 且 `FrameCacheKey` 漏掉 `scale_factor`；`copy.rs` 缺 `CVMetalTextureGetTexture` 空指针检查且错误路径未 `flush` `texture_cache`。
4. **`nsapp.rs:52-67` & `mod.rs:138-213, 381-387`**：`send_event` 未用 RAII 守卫恢复 `HANDLING_SEND_EVENT`；`Runtime::start` 失败前已置 `started = true`，导致 `Drop` 对未初始化 CEF 调用 `cef::shutdown()`。
5. **`devtools_pipe.rs:163-388` & `devtools_ffi.rs:302-453` & `devtools_router.rs:112-162`**：pipe EOF 未调用 `router.end_all()` 致 `events()` 永久挂起，且 `Disconnected` 被错误折叠成超时；`helper.rs:519-540` 忽略 `execute_process` 非零退出码。

### 修复方案
1. `pump.rs` 增加线程局部 `IN_TICK` RAII 守卫，重入时标记待补帧并立即返回；仅当 `RUNTIME_LISTENER` 存在时消费 `RUNTIME_EVENTS`。
2. `InnerRequestHandler` 拷贝 `answers_requests` 并用 `UiThreadOnly<Rc<PageState>>` 确保跨线程析构时投递回 UI 线程释放。
3. `OsrFrameBacking` 直接持有 `CVPixelBuffer`；`encode_cached` 使用 `IOSurfaceLock` 返回的 `seed` 并把 `scale_factor` 纳入 `FrameCacheKey`；`copy.rs` 补空指针校验与失败路径 `flush(0)`。
4. `nsapp::send_event` 与 `Runtime::start` 改用 RAII/状态枚举；`devtools_pipe` EOF 调用 `end_all()` 并区分 `Disconnected`；`helper.rs` 透传 `execute_process` 退出码。

---

<a id="bug-009"></a>
## BUG-009：GPU `sprite_atlas` 纹理泄漏、`AgentIsland` 主线程空转及子窗口孤儿泄漏

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/browser/{agent_pip,space_preview,agent_island,meeting,share,shared}.rs`、`app/src/browser.rs`、`app/src/window_chrome.rs`、`crates/gpui-cef/src/platform/cef/shared.rs`

### 现象与复现线索
- 打开 Agent PiP 观察 OSR 标签页时，每 250ms 泄漏约 1MB GPU 纹理（约 4MB/s）；关闭 Spaces Overview、触发内存压力、删除 Space 或关闭标签页时，当前主窗口 `sprite_atlas` 内的预览图和图标无法被驱逐。
- 进入过 Agent Space 后即使切回普通 Space，`AgentIslandWindow` 的 120ms 轮询和浏览器通知观察器仍无限运行，工作态每帧执行 ~25 次同步 AppKit FFI。
- 主窗口关闭后 `CallWindow` 残留为不可关闭的置顶玻璃窗；`SharePicker` 非正常关闭后阻塞后续所有屏幕共享请求。

### 根因与代码原理
1. **`agent_pip.rs:141, 223`**：`refresh_osr_preview` 与 `set_space` 直接覆盖 `preview_image` 而未调用 `cx.drop_image(old, ...)`。
2. **`space_preview.rs:206, 214, 558` & `browser.rs:1882, 1955, 2712` & `memory_pressure.rs:175`**：GPUI `App::update_window_id` 更新期间会将当前 `Window` 从 `cx.windows` 暂移，`cx.drop_image(img, None)` 仅遍历 `cx.windows` 从而跳过当前更新中的窗口。同理 `shared.rs:106-129` `FrameSlot::stale_cpu` 仅能存 1 帧，连续来帧会丢失 `drop_image`。
3. **`agent_island.rs:95-173, 322-376` & `window_chrome.rs:525-662`**：`render` 每帧无条件调用 `configure_liquid_glass_island`；隐藏时未暂停 `_poll` 与通知刷新。
4. **`meeting.rs:348-379` & `share.rs:435-444` & `window_chrome.rs:436-496`**：`CallWindow` 缺 `observe_release_in`；`SharePicker` 缺 `on_release` 清理 `sharing.picker` 与 `thumbnails`；`window_chrome::COVERS` 存裸指针存在 UAF 风险。

### 修复方案
1. `AgentPipWindow` 替换图片时调用 `cx.drop_image`；各驱逐路径传入 `Some(window)`（或 `cx.defer`）；`FrameSlot::stale_cpu` 改为 `Vec<Arc<RenderImage>>`。
2. `AgentIslandWindow` 缓存 `(configured, last_dark)` 并在隐藏时暂停轮询与重绘。
3. 为 `CallWindow`、`SharePicker` 补齐 `on_release` 清理；`window_chrome` 改用 `NSUserInterfaceItemIdentifier` 查找 cover 视图并移除全局裸指针表。

---

<a id="bug-010"></a>
## BUG-010：`idle.rs` 归档与冻结竞态/30s 抖动、`Level::Warning` 误杀音频及标签关闭清理遗漏

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/browser/idle.rs`、`app/src/browser.rs`、`app/src/downloads.rs`

### 现象与复现线索
- 处于归档阈值的已加载 Today 标签页可能被误判“无未保存内容”而直接归档销毁；含未保存表单/`contenteditable` 的后台标签每 30 秒被冻结又解冻一次，持续抖动并触发 JS 内存回收。
- 收到 `Level::Warning` 内存压力时，正在播放音乐/播客的后台标签被强行 `sleep_tab` 卸载，而已完成/空闲的 Agent Space 却毫发无损。
- 标签归档、`clear_unpinned` 或 `delete_space` 后，`pinned_context`、`floated`、`space_adblock`、`self.closed` 及 `Downloads::List::items` 持续保留残留状态。

### 根因与代码原理
1. **`idle.rs:421-489`**：归档探测 `ask_if_idle`（429 行）调用 `eval` 先行 `unfreeze()`，紧接着同一次 tick 的 `to_freeze`（440 行）又将其冻结，打断 JS 异步回包致下一轮 `unanswered` 触发归档；回答 `"true"` 的标签保持 `frozen == false`，导致每 30s tick 重复 `freeze_tab` + `ask_if_idle`。
2. **`idle.rs:181-183, 272, 625-648`**：`Level::Warning` 虽不冻结 `playing_audio`，但 `stays_awake()` 未保护 `playing_audio` 导致紧随其后的 `over_the_cap_with_limit` 直接将其卸载；`tab_uses()` 跳过所有 `is_agent_controlled()` 空间，使空闲 Agent Space 免于预警释放。
3. **`idle.rs:503-520`、`browser.rs:2362-2389`、`downloads.rs:181-229, 435-456`**：`archive_tabs`/`clear_unpinned` 漏清 `pinned_context`/`splits`/`floated`；`Downloads::apply` 用 `running() < running` 判断完成会漏掉首包即终态的隐私下载清理，且 `List::items` 在内存中无限增长。

### 修复方案
1. `to_freeze` 排除 `self.idle.asked` 并为 `"true"` 应答设置退避冷却时间，避免 30s 反复冻结-探测。
2. `stays_awake()` 保护 `playing_audio`（或 `Warning` 淘汰列表排除音频），并将空闲/已结束的 Agent Space 纳入 `Level::Warning` 释放范围。
3. 抽离统一的 `teardown_tab` / `teardown_space` 清理原语；`Downloads::List::apply` 直接返回终态跃迁并在内存中裁剪非隐私历史至 `MAX_KEPT`。

---

<a id="bug-011"></a>
## BUG-011：分屏多窗格跨 Space 污染、关闭活动窗格白屏与 `Cmd+9`/拖拽/全屏/Little 窗口状态机缺陷

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/browser/{split,tabdrag,fullscreen,little,session,links}.rs`、`app/src/browser.rs`

### 现象与复现线索
- 3/4 窗格分屏下点击活动额外窗格的关闭按钮 `×` 后窗口变白屏并错降为 `Single` 布局；从 3/4 窗格 Space 切到其他 Space 后，新 Space 被迫显示满屏 `Empty Pane`，原 Space 的额外窗格也永久丢失。
- 存在分屏、折叠文件夹或折叠置顶时按 `Cmd+9` 无法跳转到最后一个标签页；从普通标签切换至额外分屏窗格（或 `agent_split_join`）时，旧网页原生 `NSView` 未隐藏并盖住当前页面。
- 在 macOS 全屏进入动画前半段退出网页全屏后，窗口可能永久卡在原生全屏；`LittleWindow` 中的外部协议弹框不可见且泄露到 `u64::MAX`。

### 根因与代码原理
1. **`split.rs:708-735`**：`remove_from_split` 先从 `extra_panes` 移除 `id` 再调用 `base_pair_in_view()`，导致后者找不到 `active` 返回 `None` 并使 `self.active` 停留在已隐藏标签上。
2. **`split.rs:554-563, 857-936` & `session.rs:495-532, 602-613`**：`Splits.layout` 和 `extra_panes` 为窗口全局而非按 Space 隔离，`sync_split` 跨 Space 误删 `extra_panes` 却保留 `layout`；`saved_splits` 将多窗格 `layout` 写入所有 Space 并在恢复时互相覆写。
3. **`split.rs:447-461, 2455-2487`**：`Splits::together` 在多窗格下未校验 `from` 与 `to` 同组；`agent_split_join` 直接改写 `self.active` 跳过 `activate()`。
4. **`browser.rs:6303-6306`**：`Cmd+9` 传入 `tabs().len() - 1` 索引更短的 `sidebar_order()`。
5. **`fullscreen.rs:205-226`、`tabdrag.rs:60-100`、`little.rs:565-571, 795-809`**：`leave_page_fullscreen` 在动画未完成时跳过 `WINDOW_TRANSITION` 定时器；`drop_tab_at` 先保存置顶态再撕出导致拒撕且 `return_to_origin` 可能破坏置顶分区序；`LittleWindow` 传入 `NO_TAB` 使外部应用请求挂在 `u64::MAX`。

### 修复方案
1. `remove_from_split` 先计算 `base_pair_in_view()` 再修改 `extra_panes`，并通过 `activate()` 切换活动窗格；`Splits` 按 `space_id` 存储多窗格状态，统一由 `remove_from_split` 处理 `Cmd+W` 与撕出。
2. `Splits::together` 校验双方同属当前可见分屏组；`agent_split_join` 改用 `activate()`；`Cmd+9` 改为 `sidebar_order().last().copied()`。
3. 修复 `fullscreen.rs` 过渡定时器条件、`tabdrag.rs` 撕出前复位与分区边界钳制、以及 `LittleWindow` 独立处理 `Target::OtherApp`。

---

<a id="bug-012"></a>
## BUG-012：WAL Cookie 库只读导入失败、导入并发下标越界/死锁、Profile 切换漏迁 Favorites 与 `CloneSpace` 误删在用目录

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/browser_import/{cookies,history,firefox}.rs`、`app/src/browser/{import,profiles,agent}.rs`、`app/src/sync.rs`

### 现象与复现线索
- 从 Firefox 系（Firefox/Zen/LibreWolf 等）或启用 WAL 的 Chromium 导入 Cookie 时直接报 `SQLITE_READONLY`/`SQLITE_CANTOPEN` 失败；同时会把隔离容器（`originAttributes`）和第三方 CHIPS 分区 Cookie 扁平化覆盖第一方登录态。
- 导入流程在弹出系统钥匙串授权期间若用户增删/重排 Space，第二步提交直接越界 Panic 或写错 Space；若窗口关闭取消导入，全局 `IMPORTING` 锁永久卡死。
- 切换 Space 的 Profile 后，Favorites 仍留在旧 Profile（跨 Profile 会话泄漏）；`CloneSpace` 模式下 Agent `release(keep: "all")` 保留标签后，底层 `agent-clone-*` 临时目录被直接 `remove_dir_all` 删除。

### 根因与代码原理
1. **`cookies.rs:211-214, 241-243, 302-303` & `history.rs:92-111`**：`DatabaseCopy::of` 复制 DB 与 `-wal` 但 `read_cookie_db` 以 `SQLITE_OPEN_READ_ONLY` 打开导致无法建 `-shm` 合并 WAL；SQL 未过滤 `originAttributes = ''` / `top_frame_site_key = ''`；`history.rs` 遇 `NULL` 标题或并发 `VACUUM` 时失败。
2. **`import.rs:47, 192-253, 352-374, 928-997`**：`SpacePlan::target` 存储易失 `Vec` 下标；`IMPORTING` 仅在 `.await` 后手动复位，且 `run_safari_import` 未加锁。
3. **`profiles.rs:517-542` & `sync.rs:87-96`**：`set_space_profile` 漏迁 `favorites`；`sync::parse` 未过滤含 `\0` 的保留 `profile` 名（如 `"\u0000agents"`）。
4. **`agent.rs:237-250, 1008-1119` & `session.rs:440`**：`finish_agent_space_with_options` 保留标签时仅清 `space.profile` 未迁 `tab.profile`，随后 `SpaceControl::drop` 删掉仍在被 CEF 使用的临时目录。

### 修复方案
1. `read_cookie_db` 对隔离副本改用读写模式 `Connection::open` 并按表结构过滤非空分区字段；`history.rs` 使用 `coalesce(title, '')`、忽略 `-wal` 竞态消失并设 `busy_timeout`。
2. `SpacePlan` 改用稳定 `space_id`，用 RAII `ImportGuard` 管理 `IMPORTING` 并覆盖 Safari 导入。
3. `set_space_profile` 同步迁移 `favorites`；`sync::parse` 拒绝含控制字符/空字符的 `profile`；`CloneSpace` 保留标签前将 `tab.profile` 迁移出 `is_agent_clone` 并启动清理残留目录。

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

- **状态**：`待修复`（优先级：`P1`）；发现日期 2026-12-10；涉及 `app/src/browser/extensions.rs`、`app/src/browser/extensions/{windows,menus,updates}.rs`、`app/src/extensions/{shim,host}.js`、`app/src/extensions.rs`

### 现象与复现线索
- 无第三方扩展时先开窗口 2 再关窗口 1，`Hub::windows[0]` 永远保留死句柄，导致后续所有扩展安装/启用静默消失直至重启。
- 连续打开第二个扩展弹窗时，前弹窗失焦回调可能误关新弹窗；切到另一 Profile 的 Space 后，前 Profile 的窗口化侧边栏 `NSView` 仍遮挡新页面。
- 扩展内调用触发过 `failWith` 后，后续原生 `chrome.storage` / `runtime.sendMessage` 永久丢失 `chrome.runtime.lastError`；扩展更新请求若网络卡死会永久锁死 `checking_updates`。

### 根因与代码原理
1. **`browser/extensions.rs:1030-1061, 1841-1849, 2220-2252`**：仅在 `extensions` 非空时才由 `send_events` 清理 `Hub::windows`，`Hub::add` 与 `focused_window` 直接取死掉的 `windows[0]` 并静默返回。
2. **`browser/extensions.rs:2407-2481, 3116-3120` & `windows.rs:1290-1317`**：`PopupWindow` 的激活监听无条件调 `hub.close_popup` 且缺 `on_release`；`render_extension_panel` 仅隐藏当前 `space_hub` 的侧边栏。
3. **`shim.js:153-160, 216-282, 556-583` & `host.js:12-37`**：`failWith` `delete chrome.runtime.lastError` 破坏原生 accessor；`host.js` `seen` 集合只增不减且未 `try/catch` `localStorage`；`contextMenus.remove` 泄漏 `onclick`；`MENUS` 与快捷键全局共享未按 Profile 隔离；`ureq::get` 无超时锁死 `checking_updates`。

### 修复方案
1. 在 `Hub::add`、`focused_window` 入口与窗口释放时清理 `Hub::windows`；`PopupWindow` 按 `window_id` 精确关闭并加 `on_release`；跨 Hub 同步隐藏非当前 Profile 侧边栏 `NSView`。
2. `failWith` 保存并恢复原属性描述符；修复 `host.js` 容错与有界 `seen`、`contextMenus` 清理、`MENUS` 按 Profile 隔离及 `ureq::Agent` 超时配置。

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
