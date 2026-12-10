# Sedna Agent & Browser Roadmap

> **定位与核心原则（"Sedna has no AI in it"）**：Sedna 是原生 macOS BYO-Agent（Bring Your Own Agent）浏览器。不内置模型或订阅绑定，而是基于 **0.13ms CEF SHM (`RendererBridge`) + `dirty_epoch` + QuickJS-NG + OSR `IOSurface` + GPUI + CEF 158** 技术栈，为外部 Agent（Claude Code、Cursor、Antigravity、Codex、Gemini CLI、本地模型）提供极致低延迟、高隐蔽、可控安全的人机协同浏览基础设施。

---

## 已完成（Phases 0–10 主体，v0.3.0–v0.3.5）

> 开发中以“v0.4.0”命名的那批工作（如 `e2b3982`）已随 `v0.3.5` 发布；尚未发布过 0.4.0。

各阶段细节见 [docs/agents.md](agents.md)（工具与架构）、[docs/benchmarks/README.md](benchmarks/README.md)（性能数据）与 git 历史（`git log -- docs/agent-roadmap.md`）。

- **Phase 0 — 验证与可观测性**：三层验证工作流、Space 切换帧率基准、`os_signpost` 埋点、pump 卡顿看门狗。
- **Phase 1–4 — 快照与截图性能**：视口快照与 `batch`；`RendererBridge` SHM 快照（p50 `0.13ms`）；`dirty_epoch` 缓存与 `snapshot(diff=true)`；OSR `IOSurface` 零拷贝截图与 Per-Tab `DevToolsFfi`。
- **Phase 5 — QuickJS-NG 脚本引擎**：MCP `script` 与 `sedna run` / `--session`。
- **Phase 6 — Stealth 与接管**：`/stealth` 9/9、原生 `NSView` `take_over`、细粒度 `sedna import`；对标结果见 [`phase6-vs-egolite.json`](benchmarks/agent/phase6-vs-egolite.json)。
- **Phase 7 — Agent 能力补齐**：文件上传、下载跟踪、OSR 弹窗 `window.opener`、动作回执、坐标鼠标与拖拽、语义定位器、受控 CDP、Cookies/PDF/Network 增强、跨轮次 TaskSpace 与 `release({ keep })`、`wait` 状态、取消传播与 Per-Tab 锁。
- **Phase 8 — 接入 DX**：`install-cli`、`setup-mcp`、内置 `SKILL.md`、`doctor` / `status`、`take_over` 幽灵光标 HUD。
- **Phase 9 — 原生超能力**：`sedna record`、本地 QuickJS Skills、`page.watch`、API 自动发现与 `fetchAll`、WebMCP 桥接。
- **Phase 10 — 日用浏览器**：Agent PiP、侧边栏 Space 徽标、`Cmd+K` Markdown 与 `sedna://context/pinned`、原生 `adblock-rust`（含 v2 白名单与元素隐藏）、键盘 Hint-Mode、站内 URL 路由与 Space 休眠、扩展固定与侧边栏调宽。
- **v0.3.x 横切项**：`allowed_domains` / `read_only` 护栏、`snapshot` 压缩、JSONL 审计日志、`mcp --slim`、后台冷启动、销毁/交付语义、Memory Diet、100x 控制引擎。

---

## 未完成

- [ ] **Zero-Copy Time-Travel Agent Replay & Diff Scrubber**（Phase 9）：调用控制台升级为 GPUI 时间轴回放器，每步记录 `IOSurface` 关键帧、`snapshot(diff=true)` 增量与延迟；支持从第 N 步 Fork/导出 QuickJS 脚本与 JSONL 审计导出。
- [ ] **Live Swarm-of-Tabs Mosaic（"Agent Wall"）**（Phase 10）：`Promise.all` 扇出 4–9 个后台标签时平铺为 GPUI Metal 实时缩略网格，点击放大或接管。
- [ ] **Local Site Boosts**（Phase 10）：按域名持久化本地 CSS/JS 增强。
- [ ] **Windows/Linux 移植**（Phase 0 进行中）：已落地 Windows/Linux bundle（`xtask/src/bundle_{windows,linux}.rs`）、Windows 命名管道 `CliClient` 与跨平台 E2E harness；macOS 仍是唯一正式发布平台。
- [ ] **外部依赖项**（原计划 v0.4.0，尚未完成）：H.264/AAC/HEVC CEF 构建，Apple Developer ID 签名/公证与 Sparkle 自动更新。

---

## 明确反目标（不做）

不内置任何 AI 模型/聊天/订阅；不继续平铺膨胀 MCP 工具；不做云账号同步服务端；不卷无头云爬虫赛道。
