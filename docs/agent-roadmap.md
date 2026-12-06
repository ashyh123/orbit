# Orbit Agent & Browser Roadmap

> **定位与核心原则（"Orbit has no AI in it"）**：Orbit 是原生 macOS BYO-Agent（Bring Your Own Agent）浏览器。不内置模型或订阅绑定，而是基于 **0.13ms CEF SHM (`RendererBridge`) + `dirty_epoch` + QuickJS-NG + OSR `IOSurface` + GPUI + CEF 158** 技术栈，为外部 Agent（Claude Code、Cursor、Antigravity、Codex、Gemini CLI、本地模型）提供极致低延迟、高隐蔽、可控安全的人机协同浏览基础设施。

---

## 已完成基线（Phases 0–6 + Post-Phase-6 Bugfix Pass）

### Phases 0–6 核心里程碑

- [x] **Phase 0 — 测试与基准基建与可观测性**：落地三层验证工作流（`just fmt-check && just clippy && just test`、`just bundle && just smoke` 23 项检查、`just verify` 12 项 Agent/Space/OSR E2E 检查含 `cycle-leak-probe`，支持 `--only`、`--leak` 与 `--live`），并补齐真实负载 Space 切换帧率与卡顿基准（`just perf-space` / `scripts/perf_space.py`）、`os_signpost` 性能区间埋点（`crates/gpui-cef/src/perf.rs`）及主线程 CEF pump 卡顿看门狗（`pump_stall`）。
- [x] **Phase 1 — 视口快照、极速点击与批处理**：支持 `snapshot(scope="viewport")`、快速点击、TOCTOU 几何复检与 `batch` 多步合并执行。
- [x] **Phase 2 — `RendererBridge` CEF 共享内存（SHM）与防篡改快照**：在渲染进程隔离环境下直接计算语义快照与遮挡状态（`snapshot_basic` / `snapshot_large` p50 `0.13ms`）。
- [x] **Phase 3 — `dirty_epoch` 亚毫秒缓存与增量快照**：实现未变更页面亚毫秒命中（`snapshot_cached` p50 `0.11ms`）与 `snapshot(diff=true)` 增量输出。
- [x] **Phase 4 — OSR `IOSurface` 零拷贝截图与后台并发**：主线程 O(1) 截帧 + 后台编码，Per-Tab `DevToolsFfi` 支持多标签页无竞争并行操作。
- [x] **Phase 5 — 嵌入式 QuickJS-NG 脚本引擎**：同时提供 MCP `script` 工具与 CLI `orbit run` / `orbit run --session` / `orbit session list|close`，支持跨调用持久化会话与超时安全中止。
- [x] **Phase 6 — Stealth 隐蔽性、原生 `NSView` 接管与细粒度导入**：
  - `/stealth` 9/9 反检测指标与 `ego lite` 完全持平；通过 CEF 原生 `DisplayHandler::on_console_message` 捕获控制台日志，避免 `Runtime.enable` 检测泄漏。
  - 支持 `take_over` 直接接管用户原生 `NSView` 窗口（`109.8ms`），并保护原有用户标签页不被 `close_tab` 误关。
  - 支持细粒度 `orbit import`（`--only cookies,bookmarks,history,extensions`、`--target current|new-space|space:ID`）。
  - **基准对比报告**：见 [`docs/benchmarks/agent/phase6-vs-egolite.json`](benchmarks/agent/phase6-vs-egolite.json)（对标 `ego lite` **12/12 项全胜**，`/stealth` **9/9 持平**，原生 `NSView` `take_over` **109.8ms**）。

### Post-Phase-6 Bugfix Pass（本轮回归修复）

- [x] 修复默认 `RendererBridge` SHM 快照 ref 在 `screenshot({ ref })` 时未裁剪而退化为全视口截图的 bug。
- [x] 修复 `<input type="file">` 在 `agent_renderer.js` 中被误分类为 `textbox` 的问题，统一识别为 `button` 角色。
- [x] 修复 `take_over` 借用人类窗口在 `release` 或断连时未关闭 `Page.setInterceptFileChooserDialog(false)`，导致用户原有标签页文件选择器失效的回归。
- [x] 修复 `take_over` 借用窗口中 `window.open` 弹窗路由与 `agent_owned_tabs` 归属问题：弹窗在 `tabs` 中可见且允许 `close_tab`，同时继续保护原有用户标签页。
- [x] 修正 `crates/orbit-agent/src/client.rs` 未连接引导文案：由 `Settings › Agents › Let agents use Orbit` 改为正确的 `Settings › Experimental › Let agents use Orbit`。
- [x] 在 `scripts/agent_harness.py` 补齐对应 E2E 回归断言（元素裁剪 PNG 尺寸校验、`<input type="file">` 角色校验、`take_over` 弹窗可见性与关闭权限校验）。

---

## Phase 7: P0/P1 Agent 能力补齐（对标 `ego lite` 实战缺口）

目标：补齐真实复杂站点自动化中的关键原语，消除 Agent 在文件、下载、弹窗、画布、网络和跨轮次任务中的硬阻塞。

- [x] **File Upload（文件上传）**：新增 `upload` / `set_files` 工具与 SDK 方法（基于 `DOM.setFileInputFiles` 与已有的 `Page.setInterceptFileChooserDialog` 联动），支持直传文件与拦截 file chooser 对话框。
- [x] **Download Tracking（下载生命周期管理）**：新增 `downloads` / `wait_for_download` 工具并暴露下载目标路径覆盖（复用 `gpui-cef` 既有的 `save_next_download` 与 `app/src/downloads.rs` 状态），覆盖点击触发的 `blob:`、`Content-Disposition` 与 POST 导出下载。
- [x] **OSR Popup `window.opener` 保真 + Inline Action Receipts**：
  - [x] 修复 OSR 窗口 `on_before_popup` 降级为 `OpenUrl` 导致 `window.opener` 丢失的问题（保障 OAuth / SSO / 支付回调 `window.opener.postMessage`）。
  - [x] 为 `click` / `type` / `press` 等高频动作返回内联执行回执（`receipt.popups`、`receipt.dialog`），无需额外 `snapshot` 即可感知新弹窗与待处理对话框。
- [x] **Coordinate Mouse、`drag_and_drop`、容器滚动与按键保持**：
  - [x] 新增坐标级鼠标操作（`mouse_click` / `mouse_move` / `mouse_down` / `mouse_up` / `mouse_wheel`）与 `drag_and_drop(src, dst)`，解锁 Canvas / WebGL / SVG / 地图 / 看板拖拽场景。
  - [x] `scroll` 支持指定可滚动容器 `ref`（不再局限于视口中心滚轮）。
  - [x] 增强键盘原语：支持 `key_down` / `key_up` 长按、组合键字符串与跨平台 `ControlOrMeta`。
- [x] **Direct Semantic Locator Actions（免快照直达操作）**：允许 `click` / `type` / `select` / `hover` 直接接受语义定位器（如 `text=...`、`role:button[name='...']`、`css:...`、`href:...`），支持开放 Shadow DOM 穿透与严格单匹配校验，减少不必要的 `snapshot()` 往返。
- [x] **Controlled Raw CDP Escape Hatch + 原生 Storage / PDF / Network 增强**：
  - [x] 提供受控的底层逃生舱（`page.cdp(method, params)` / `task.cdp`）以覆盖长尾能力（如设备仿真、Origin 存储清理）。
  - [x] 原生暴露 Cookies 管理（含 `HttpOnly` 读写删）与 `storageState` 导入/导出。
  - [x] 基于 `Webview::print_to_pdf` 暴露 `pdf` 导出工具；支持音频静音控制（`set_audio_muted`）。
  - [x] 增强 `network`：支持请求/响应头、POST body、响应体获取（`Network.getResponseBody`）、HAR 导出以及请求拦截/Mock/屏蔽（`Fetch.*` / `Network.setBlockedURLs`）。
- [x] **Cross-Turn Persistent TaskSpace + Selective `release({ keep })`**：
  - [x] 将 Agent 工作区与单次 Socket 生命周期解耦，支持跨无状态进程/多轮对话的持久化 `TaskSpace` 查询、认领与恢复（含非阻塞 `hand_off`）。
  - [x] `release` 支持选择性保留标签页（`release({ keep: [tabIds] })`），自动清理中间临时标签页。
- [x] **`wait` 可见性状态与 `waitForFunction`**：`wait` 支持元素状态判定（`attached` / `visible` / `hidden` / `detached`），并新增 `waitForFunction(fn, arg, { timeout })`。
- [x] **并发安全、取消传播与隔离加固**：
  - [x] 在 `crates/orbit-agent/src/mcp.rs` 实现 MCP `notifications/cancelled` 取消传播，及时中止长时间运行的 `wait` / `script` / `take_over`。
  - [x] 引入 Per-Tab Action Lock，消除 `Promise.all` 并发下的焦点、鼠标与剪贴板竞态；改进 `paste` 避免覆盖用户非纯文本剪贴板。
  - [x] 修复 `agents-profile` 跨会话污染，提供按会话/任务隔离的干净 profile（及从已登录 Space 克隆临时 profile 的能力），并对 `screenshot.path` / `fetch.save_as` 增加写路径约束。
  - [x] 补强复杂 DOM 边界：改善 `contenteditable` 富文本编辑、嵌套 OOPIF 坐标/输入路由以及 Closed Shadow DOM 兜底。

---

## Phase 8: Agent/开发者接入与生态 DX

目标：将"下载 Orbit 到第一个 Agent 跑通"的接入摩擦降至 1 条命令，并补齐原生窗口人机协同的视觉与安全反馈。

- [x] **`orbit install-cli`（PATH 软链安装）**：一键将 `.app/Contents/MacOS/orbit` 软链至 `/usr/local/bin/orbit` 或 `~/.local/bin/orbit`（并支持设置页内一键安装）。
- [x] **`orbit setup-mcp`（一键多客户端配置）**：自动检测并安全写入 **Claude Code、Cursor、Antigravity、Codex、Gemini CLI、Windsurf** 等客户端的 MCP 配置文件。
- [x] **内置 `orbit skill` / `SKILL.md` 与 `orbit install-skill`**：随二进制分发与当前版本严格匹配的 Agent 使用指南，系统化教会 Agent 使用 `orbit run` QuickJS 脚本、持久化 `session`、`take_over` vs `switch_space` 以及 `orbit import`。
- [x] **`orbit doctor` / `orbit status` 诊断命令**：一键检查 Orbit 运行状态、Experimental 开关、Socket 权限、活跃 Agent/Session 列表与版本匹配，并保留 `session-host` 守护进程 stderr 日志以便排障。
- [x] **原生 `NSView` `take_over` 透明幽灵光标与输入保护 HUD**：通过可穿透点击的透明子 `NSPanel`（或 SHM 覆盖层），在借用的原生人类窗口上完整呈现与 OSR 一致的弹簧缓动光标、当前意图浮标（如 `"Clicking 'Submit' — Esc to stop"`）、窗口边缘呼吸光晕与防误触输入保护层，并支持多窗口场景下指定目标窗口/标签页。

---

## Phase 9: Orbit 原生 Agent 超能力

目标：发挥 Orbit 自研 Rust + GPUI + CEF SHM + QuickJS-NG 架构的独特护城河，打造竞品无法复制的零 Token、亚毫秒级 Agent 原生能力。

- [x] **Show-Once `orbit record`（"Teach Orbit"）GUI 录制器**：
  - 人类在任意 Space 点击录制并演示一次重复性网页工作流，自动生成可参数化的 QuickJS Skill（`orbit record <name>`，支持密码/敏感字段自动脱敏参数化），并支持在 `Cmd+K` 中直接匹配与运行本地 QuickJS Skills。
- [x] **Local Compiled QuickJS Skills（`~/.orbit/skills/`）**：
  - 支持将可复用网页工作流沉淀为本地 QuickJS Skill（`~/.orbit/skills/<name>.js`），在 ~5ms、零 LLM Token 消耗下通过 `orbit run` / QuickJS SDK 直接复用。
- [x] **Sub-ms Reactive `orbit.watch` / `page.watch`（DOM / Network 响应式监听）**：
  - 依托 `agent_renderer.js` 的 `dirty_epoch` 变更推送与后台线程 `DevToolsFfi` 事件流，支持声明式订阅（`selector`、`textMatches`、`networkUrl`、`attributeChanged`）。
  - 后台标签页命中条件毫秒级唤醒，彻底告别轮询循环与无效 CPU/Token 消耗。
- [x] **Auto API-Discovery → `fetch` Turbo Mode**：
  - 在人类或 Agent 浏览应用时自动观测 JSON XHR / GraphQL / Fetch 接口（`ApiIndex`）、CSRF/Header 模式与响应结构，合成站点端点映射与 `page.fetch(...)` / `fetchAll` 辅助调用（10 页实测 `42ms`）。
  - 在真实 Cookie/TLS 会话与 9/9 Stealth 隐蔽性下，以 50x UI 操作速度直接查询与分页。
- [x] **First-Class WebMCP（`document.modelContext`）Bridge**：
  - 自动探测支持 Chrome/W3C 新兴 WebMCP 标准（`document.modelContext` / `navigator.modelContext`）的站点，通过 `orbit mcp` 动态透传为结构化 MCP 工具。
  - 在地址栏展示 **"Agent-Ready"** 徽标，支持人类在 `Cmd+K` 中直接调用站点原生工具。
- [ ] **Zero-Copy Time-Travel Agent Replay & Diff Scrubber**：
  - 将现有 500 条内存调用控制台升级为 GPUI 120fps 时间轴回放器：每次工具调用零拷贝记录缩略 `IOSurface` 关键帧 + ~300B `snapshot(diff=true)` 增量 + 延迟指标。
  - 支持拖动时间轴查看每一步 Agent 视角与点击位置、**"Fork / Export QuickJS script from step N"**，并提供持久化 JSONL 审计日志导出。

---

## Phase 10: 人机协同与主力浏览器创新

目标：把 Orbit 打造为开发者与重度用户的首选原生 macOS 日用浏览器，让人机协同和日常浏览体验同时达到最佳状态。

- [x] **Floating Agent PiP Monitor（"Mission Control PiP"）+ Sidebar Space Badges**：
  - 复用 `CallWindow`（`app/src/browser/meeting.rs`）悬浮窗架构，将后台 OSR Agent 窗口弹出为置顶画中画实时监视器（`AgentPipWindow`），在 IDE/终端编码时随时观察实时画面与工具摘要，一键 **Pause / Resume / Focus / Close**。
  - 补齐侧边栏底部 Space 切换条与活跃 Agent / 未读徽标，多 Agent 并行状态一目了然。
- [ ] **Live Swarm-of-Tabs Mosaic（"Agent Wall"）**：
  - 当 Agent 通过 `Promise.all` 扇出 4–9 个后台标签页时，一键平铺为基于 GPUI Metal 的实时缩略网格，直观展示各标签页加载、滚动与提取状态，点击任意卡片即可放大查看或接管。
- [x] **`Cmd+K` Clean Markdown + Live MCP Pinned Resource（`orbit://context/pinned`）**：
  - 零 AI 锁定的极速上下文工作流：从 `Cmd+K`（`Cmd+Shift+M`）、Hub 或标签右键菜单一键 **(a) 复制为精简 Markdown**、**(b) 将当前标签页 Pin 为随 `dirty_epoch` 自动刷新的实时 MCP 资源（`orbit://context/pinned` / `orbit://context/pinned/<tab_id>`）**。
- [x] **Native `adblock-rust` in CEF**：
  - 在 `crates/gpui-cef` 的 `CefResourceRequestHandler::on_before_resource_load`（CEF IO 线程）中原生嵌入 Brave `adblock-rust` 引擎，绕过 `localhost` / `127.0.0.1` / `chrome-extension://` / `orbit://`，支持 `orbit://settings` 全局开关、`<profile>/adblock-rules.txt` 离线自定义规则及按 Space 开关（`space(action="set_adblock")`）。
  - 既填补 Chromium 158 下 MV2 uBlock Origin 退场的空白，也大幅降低 Agent 面对的 DOM 噪音与弹窗遮挡失败率。
- [x] **0.13ms Native Keyboard Hint-Mode**（+ Local Site Boosts）：
  - 提供零扩展延迟的 Shadow DOM 隔离键盘提示导航（`Cmd+Shift+F`，支持 Open Shadow DOM 穿透与前缀过滤）。
  - [ ] Local Site Boosts（按域名本地 CSS/JS 持久化增强）。
- [x] **Arc-Refugee Space Rules（站内 URL 自动路由）+ Tab Suspension**：
  - 扩展 `links.rs` / `routes.rs` 支持站内点击按 URL 规则自动路由至目标 Space（Air Traffic Control v2，`orbit://settings` 可开关）。
  - [x] 引入 Space 级自动休眠机制（`idle.rs`），后台闲置 Space 自动释放渲染内存，支持 `receipt.woke_from_sleep` 提示。
- [ ] **扩展管理页工具栏固定（Pin / Unpin）与未固定扩展入口**：在 `orbit://extensions` 为每个已安装扩展提供 Pin / Unpin 按钮（并评估拼图按钮下拉展示未固定扩展），避免扩展取消固定后在界面中无法重新固定回工具栏。
- [x] **右侧扩展侧边栏拖拽调宽与偏好持久化**：支持拖拽右侧扩展侧边栏（`render_extension_panel`）左边缘调整宽度（280–720px）、双击复位默认宽度，并通过 `prefs.rs` 中的 `extension_panel_width` 持久化偏好。
  - [ ] 临时收起/展开控制（隐藏面板但不销毁 Webview）。

---

## v0.3.0 – v0.3.2 已落地与后续版本聚焦（v0.4.0 → v0.5.0）

- **v0.3.0 已落地能力**：
  - [x] 统一无限制 Space 模型 + opt-in `allowed_domains` / `read_only` 护栏（43 工具 `Effect` 分类）
  - [x] `snapshot(compact, fold_lists, max_bytes)` 列表折叠与 Token 压缩
  - [x] 本地 `0600` JSONL 审计日志（`agent-audit.jsonl` + `orbit audit` CLI）
  - [x] 5 个原生控制工具（`space`、`split`、`pins`、`history`、`extensions`）+ 扩展 `downloads`
  - [x] CEF IO 线程原生 `adblock-rust` + `orbit://settings` 开关 + `<profile>/adblock-rules.txt` 离线自定义规则
  - [x] `orbit mcp --slim`（7 工具 Script-First 模式，`orbit setup-mcp` 默认启用，首轮 Schema 开销降低 >70%）
- **v0.3.1 已落地能力**：
  - [x] 无感冷启动后台拉起（`/usr/bin/open -g -j -a <app> --args --background`，可用 `ORBIT_NO_AUTO_LAUNCH=1` 关闭）+ 零窗口 `WindowStart::quiet_home()` 标准后台窗口托底
  - [x] 显式「销毁 vs 交付」语义（`release({ keep, name, present: "notify"|"switch"|"silent" })`）+ 侧边栏 `delivered_unread` 未读角标 + 已交付 Space 休眠保活（用户不动绝不主动销毁）
  - [x] 精简重构 Agent E2E 验证集（`just verify` 12 项核心检查 + `just verify --leak` / `cycle-leak-probe` 内存泄漏探针）
  - [x] 仓库清理（移除未使用的 `website/` 目录并内联 `xtask/dmg/assets/`）
- **v0.3.2 已落地能力**：
  - [x] **Memory Diet（内存瘦身）**：引入 `memory_pressure.rs` 内存压力响应、`osr_hidden()` 隐藏标签页帧率/渲染门控、`agent_renderer.js` 按需懒注入，并彻底清理废弃的 `wry` 与 `access.rs` 模块
  - [x] **100x Agent Control Engine**：`tx`/混合 `batch` 事务批处理、`1.74–1.90ms` 流水线化可信点击（pipelined trusted clicks）、事件推送 `wait`、`0.23ms` p95 `FastRouter` 路由、`IOSurfaceGetSeed`/`ImageIO` 零拷贝截帧、`ApiIndex` + `fetchAll`（10 页 `42ms`）、`page.watch()` 响应式监听、`~/.orbit/skills/` 本地 QuickJS Skill 库、WebMCP 桥接
- **v0.4.0（主力日用闭环，代码项已全面落地）**：
  - [x] **Adblock v2**：单站点白名单（`adblock_allowlist` + `orbit://settings` 管理）、地址栏 Site Info 弹窗本页拦截计数与一键暂停/恢复、基于 `adblock 0.13` 的 Cosmetic CSS 元素隐藏
  - [x] **Agent 实时活动与审计抽屉**：主线程与 `FastRouter` 统一 200 条内存环形缓冲、Browser Hub `Agents` 实时调用流标签页（过滤/Pause/Resume/Stop）与 Agent Dock 单行摘要直达
  - [x] **`Cmd+K` 精简 Markdown + Live MCP Resource**：`Cmd+Shift+M` 复制干净 Markdown + `orbit://context/pinned`（`dirty_epoch` 缓存 + `resources/list`/`read`/`subscribe`）
  - [x] **侧边栏 Space 活跃 Agent 徽标 + MV3 扩展打磨**：侧边栏 Space 切换条与实时徽标、`chrome.action.setIcon` / `windows.update` 尺寸焦点 / `permissions` 补齐（1Password/Bitwarden 适配）
  - [ ] **外部依赖项（需 Apple 证书/自定义 CEF 编译）**：H.264/AAC/HEVC CEF 构建 + Apple Developer ID 签名/公证与 Sparkle 自动更新。
- **v0.5.0（原生 Agent 护城河，Wave 2 已提前落地核心项）**：
  - [x] **Floating Agent PiP 监视器**（`AgentPipWindow`）+ **0.13ms 原生键盘 Hint-Mode**（`Cmd+Shift+F`）+ **站内 URL 自动路由**（Air Traffic Control v2）+ **`orbit record` GUI 录制器** + **`Cmd+K` 直调本地 QuickJS Skills** + **地址栏 WebMCP 徽标**
  - [ ] **后续扩展项**：Zero-Copy Time-Travel 时间轴回放器、Live Swarm-of-Tabs Mosaic（"Agent Wall"）、Local Site Boosts、orbit://extensions Pin / Unpin 与未固定扩展入口、右侧扩展侧边栏临时折叠/展开。
- **明确反目标（不做）**：不内置任何 AI 模型/聊天/订阅；不继续平铺膨胀 MCP 工具；现阶段不做 Windows/Linux 移植；不做云账号同步服务端；不卷无头云爬虫赛道。
