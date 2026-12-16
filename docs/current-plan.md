# Sedna 当前计划

2026-12-16 更新 · [文档索引](README.md) · [产品路线图](agent-roadmap.md) · [验证指南](development.md#testing-and-typechecking) · [Bug 台账](bugs.md)

**战略聚焦：全面收缩至 macOS 单端打磨，将 Sedna 建设为纯本地 Personal Agent（PA）脚手架。**
Sedna 坚持“不内置模型、不内置聊天界面、不托管 API 密钥”的纯脚手架原则；通过聚焦 macOS 原生日常体验、重构核心 UI、开放用户的真实登录态（Profile 与 Cookie）与通用采集能力、并把本地 Skills 体系做成一等能力，让任意外部 Personal Agent 都能安全高效地接管、收集并向用户反馈信息。

## 里程碑总览

| 里程碑 | 优先级 | 主题 | 核心目标与验收标准 |
| --- | --- | --- | --- |
| **M0** | P0 | **彻底收缩至 macOS-only（已完成）** | 下线 Windows / Linux CI 任务并清理非 macOS 跨平台代码路径；`just fmt-check && just clippy && just test` 与 macOS CI 全绿，仓库不再维护多端构建负担 |
| **M1** | P0 | **基础 UI 视觉与布局重构** | 重构侧栏、顶栏、命令栏（`⌘L`/`⌘T`）与新标签页的视觉质感与信息密度；双布局均通过 `just ui-review --check`、`just smoke`，按键响应与焦点/中文输入零回退 |
| **M2** | P0 | **Personal Agent 通用脚手架** | 围绕“只要有 Cookie 和 Profile 就能打通一切”，建设会话资产发现、真实浏览器上下文通用采集、登录/2FA 平滑交接与本地 API/Webhook 交付通道 |
| **M3** | P1 | **本地 Skills 体系升级** | 将 `~/.sedna/skills` 升级为带参数/输出 Schema、域与登录态前置检查、故障诊断的一等本地技能平台，并自动暴露给 `sedna mcp` 与外部 PA |

---

## M0：彻底收缩至 macOS-only（CI + 跨平台代码清理，已完成）

- **CI 退场与本地分级验证**：已下线每次 push/PR 自动触发的 `.github/workflows/ci.yml` 与 `nightly.yml`（仅保留每日巡检 `cef-watch.yml`），日常迭代改用本地变更感知、带指纹缓存的 `just v`（及 `just v --app`），发版前统一运行 `just preflight` / `just preflight --full`。
- **代码与构建清理**：删除 `xtask/src/bundle_linux.rs`、`xtask/src/bundle_windows.rs` 与 `justfile` 中的 `[linux]`/`[windows]` 配方；系统清理 `app/`、`crates/gpui-cef/`、`crates/orbit-*` 与 `xtask/` 中的非 macOS `#[cfg]` 分支与条件桩代码（`crates/gpui-pilot` 保持独立可导出形态不变）。
- **文档对齐**：更新 `AGENTS.md`、`README.md` 与 [开发指南](development.md) 为 macOS-only。
- **完成标准**：macOS 全工作区构建、单测、rustdoc 与打包门禁全绿；开发与 CI 不再为 Windows / Linux 产生维护或阻塞成本。

## M1：浏览器基础视觉与布局重构（侧栏 / 顶栏 / 命令栏 / 新标签页）

- **聚焦范围**：围绕日常浏览主界面做重构，而非零散修补：
  1. **侧栏（Sidebar）**：Spaces 切换、固定标签与文件夹、Today 分区、筛选与后台状态的信息层级与视觉降噪。
  2. **顶栏与顶部标签模式（Toolbar / Top Tabs）**：控件间距、标签可读性、扩展与空间状态入口收敛。
  3. **命令栏（Command Bar）**：`⌘L` / `⌘T` 的排版、搜索/历史/本地 Skills 触发体验与首字回显速度。
  4. **新标签页（New Tab Page）**：整体视觉质感、快捷方式与日常启动信息密度。
- **推进方式**：先做设计/原型对齐，再分模块增量落地，避免与主干热点文件产生大面积冲突。
- **完成标准**：侧栏与顶栏双布局均通过 `just ui-review --check` 与 `just smoke`；⌘T、⌘L、焦点恢复、中文输入法（IME）、窄窗口及浅/深色主题无回归。

## M2：Personal Agent 通用脚手架（只要有 Cookie 和 Profile 就能打通一切）

不预先写死特定站点爬虫，而是为任意外部 Personal Agent 提供统一的已登录站点底座：

- **会话资产发现（Auth Context & Session Inventory）**：让外部 PA 能查询可用 Profile、Space 与已登录域名会话状态，支持 Chrome / Arc / Safari / Firefox 的 Cookie 与 Profile 导入及主 Profile / `clone_space` 静默复用，无需前台切走用户视线。
- **通用已登录采集（Universal Authenticated Collection）**：强化真实浏览器上下文 `fetch` / `fetchAll`、结构化感知（`p.describe`、`p.collections`、`p.changes`、网络/XHR 捕获），让 PA 对任意已登录站点都能以低 token、高确定性的 JSON 读取内容。
- **平滑鉴权交接（Auth Handoff）**：当任意站点遇到登录过期、验证码或 2FA 时，统一触发通知并定位到对应标签页让用户登录一次，完成后无感交还给 PA 继续执行。
- **PA 桥接与交付（Bridge & Delivery）**：在 `sedna mcp` / `sedna run` / `agent.sock` 之上补齐本地 API、页面监听/事件回调与 Webhook 投递，方便外部 PA 定时或按事件拉取并把结果反馈给用户。
- **完成标准**：任意已登录网站均可通过统一接口完成发现、采集、状态回传与异常登录接管，且不打断用户前台浏览。

## M3：本地 Skills 体系升级（基于 `~/.sedna/skills`）

- **结构化 Skill 契约**：升级 [skills_store.rs](../crates/orbit-agent/src/skills_store.rs)，为 `<name>.js` + `.meta.json` 增加入参 Schema、输出结构说明、依赖域名与登录态前置校验、只读/写入分级及执行诊断信息（站点 DOM 变更时定位失效步骤）。
- **自动发现与双端调用**：保存的本地 Skill 自动暴露给 `sedna mcp` 与 `sedna skill` CLI，并在命令栏（`⌘L`）和浏览器界面中支持检索与一键运行。
- **录制 → 固化闭环**：打通 `sedna record` / Agent 生成脚本到保存为本地 Skill 的链路，让任何已登录站点的工作流都能快速沉淀为可复用资产。
- **完成标准**：覆盖「录制/保存 → Schema 与登录态预检 → MCP/CLI 自动发现与执行 → 失效诊断」完整单测与真机验证。

---

## 持续工程底座与发布门禁

- **日常门禁**：日常迭代运行 `just v`（按变更自动裁剪并缓存指纹；`just v --app` 补跑受影响真机用例）或显式全量 `just fmt-check && just clippy && just test`；真实 macOS 窗口套件（`just smoke`、`just verify`、`just ui-review`、`just preflight` / `just preflight --full`）必须在解锁的 Mac 上串行执行，详见[开发验证指南](development.md#testing-and-typechecking)与[发布说明](release.md#preflight)。
- **历史基线归档**：`v0.3.7`–`v0.4.1` 期间关于并发读取、同步表单与 Space 热切换的阶段性数据及[性能方案](reports/performance-plan-2026-12-12.zh-CN.md)、[预览版实测](reports/performance-preview-2026-12-12.zh-CN.md)保留在 `docs/reports/` 与[基准文档](benchmarks/README.md)中作为回归参考。
- **台账与路线**：已复现缺陷统一记录在 [Bug 台账](bugs.md)，长期架构边界与已交付里程碑维护在[产品路线图](agent-roadmap.md)。
