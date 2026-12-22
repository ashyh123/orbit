# Sedna 当前计划

2026-12-17 更新 · [文档索引](README.md) · [产品路线图](agent-roadmap.md) · [验证指南](development.md#testing-and-typechecking) · [Bug 台账](bugs.md)

> [!NOTE]
> **项目状态：已停止开发（2026-12-22 归档）**
> Sedna 浏览器本体的开发到此收尾，下方 M0–M3 里程碑与文档保留作为历史归档参考。独立解耦的 [`crates/gpui-pilot`](../crates/gpui-pilot)（原生 GPUI 界面驱动与评审工具）后续可能会作为独立项目继续演进。

**战略聚焦：全面收缩至 macOS 单端打磨，将 Sedna 建设为纯本地 Personal Agent（PA）脚手架与安全身份网关。**
Sedna 坚持“不内置模型、不内置聊天界面、不托管 API 密钥”的纯脚手架原则；通过聚焦 macOS 原生日常体验、重构核心 UI、为外部 PA 提供**常驻已登录 Space、通用 Cookie/Profile 上下文采集、以及按 Profile 硬隔离的凭证盲填代理（Vault Broker）**，让任意外部 Personal Agent 都能在不接触明文密码的前提下，安全高效地接管、收集并向用户反馈信息。

## 里程碑总览

| 里程碑 | 优先级 | 主题 | 核心目标与验收标准 |
| --- | --- | --- | --- |
| **M0** | P0 | **彻底收缩至 macOS-only（已完成）** | 下线 Windows / Linux CI 任务并清理非 macOS 跨平台代码路径；`just fmt-check && just clippy && just test` 与 macOS 打包全绿，仓库不再维护多端构建负担 |
| **M1** | P0 | **基础 UI 视觉与布局重构（已完成）** | 重构侧栏、顶栏、命令栏（`⌘L`/`⌘T`）与新标签页的视觉质感与信息密度；双布局均通过 `just ui-review --check`、`just smoke`，按键响应与焦点/中文输入零回退 |
| **M2** | P0 | **Personal Agent 脚手架与安全身份网关（已完成）** | 围绕“有 Cookie/Profile 即可打通一切 + 明文密码不进大模型”，建设常驻已登录 Space、通用上下文采集、Profile 硬隔离的原子盲填凭证代理（对接 Keychain / 1Password / Passkey）与本地 API/Webhook 交付通道 |
| **M3** | P2 | **轻量本地配方（登录/轮询/内部 API，已完成）** | 不建重型通用 Skills 平台（高层 Skills 归属外部 PA）；增强 `~/.sedna/skills`，提供 `sedna skill init` / `save --kind` / `poll`（SHA-256 差异检测 + HMAC Webhook 唤醒）、零明文守卫 `check_no_plaintext_secrets` 与 `⌘L` `skill`/`recipe` 前缀检索 |

---

## M0：彻底收缩至 macOS-only（CI + 跨平台代码清理，已完成）

- **CI 退场与本地分级验证**：已下线每次 push/PR 自动触发的 `.github/workflows/ci.yml` 与 `nightly.yml`（仅保留每日巡检 `cef-watch.yml`），日常迭代改用本地变更感知、带指纹缓存的 `just v`（及 `just v --app`），发版前统一运行 `just preflight` / `just preflight --full`。
- **代码与构建清理**：删除 `xtask/src/bundle_linux.rs`、`xtask/src/bundle_windows.rs` 与 `justfile` 中的 `[linux]`/`[windows]` 配方；系统清理 `app/`、`crates/gpui-cef/`、`crates/orbit-*` 与 `xtask/` 中的非 macOS `#[cfg]` 分支与条件桩代码（`crates/gpui-pilot` 保持独立可导出形态不变）。
- **文档对齐**：更新 `AGENTS.md`、`README.md` 与 [开发指南](development.md) 为 macOS-only。
- **完成标准**：macOS 全工作区构建、单测、rustdoc 与打包门禁全绿；开发与 CI 不再为 Windows / Linux 产生维护或阻塞成本。

## M1：浏览器基础视觉与布局重构（侧栏 / 顶栏 / 命令栏 / 新标签页，已完成）

- **聚焦范围**：围绕日常浏览主界面做重构，而非零散修补：
  1. **侧栏（Sidebar）**：Spaces 切换、固定标签与文件夹、Today 分区、筛选与后台状态的信息层级与视觉降噪。
  2. **顶栏与顶部标签模式（Toolbar / Top Tabs）**：控件间距、标签可读性、扩展与空间状态入口收敛。
  3. **命令栏（Command Bar）**：`⌘L` / `⌘T` 的排版、搜索/历史/本地配方触发体验与首字回显速度。
  4. **新标签页（New Tab Page）**：整体视觉质感、快捷方式与日常启动信息密度。
- **推进方式**：先做设计/原型对齐，再分模块增量落地，避免与主干热点文件产生大面积冲突。
- **完成标准**：侧栏与顶栏双布局均通过 `just ui-review --check` 与 `just smoke`；⌘T、⌘L、焦点恢复、中文输入法（IME）、窄窗口及浅/深色主题无回归。

## M2：Personal Agent 脚手架与安全身份网关（已完成）

不预先写死特定站点爬虫，也不重复造密码管理器，而是为任意外部 Personal Agent 提供**浏览器内核层的活会话底座与零明文身份执行网关**：

### 1. 常驻已登录 Space 与通用采集（Session-First）
- **常驻 PA 工作区（Warm PA Space）**：已实现 `space(action: "set_warm", enabled)`（在 `space(action: "info")` 中持久化 `keep_warm`），支持用户在一个 Space 中长期常驻高频核心站点（邮箱、X、搜索、工作后台等），免受误休眠影响、保持真实 Profile 与 Cookie 活会话，让外部 PA 直接秒级读取与执行，而无需维护脆弱的 DOM 脚本。
- **会话资产发现（Auth Context & Session Inventory）**：已实现 `cookies(action: "domains")`、`spaces()` 的 `profiles` / `keep_warm` 元数据、`orbit.context()` 及 `sedna context --json`，向外部 PA 暴露可用 Profile、Space、常驻标签与已登录域名状态（不泄露 Cookie 值），支持 Chrome / Arc / Safari / Firefox 的 Cookie 与 Profile 导入及主 Profile / `clone_space` 静默复用，不打断前台浏览。
- **通用已登录采集与探索加速**：已实现 `orbit.collect()` 与 `sedna collect`（支持 `auto` / `page` / `apis` / `fetch`），强化真实浏览器上下文 `fetch` / `fetchAll`、结构化感知（`p.describe`、`p.collections`、`p.changes`）与按需 Network/XHR 捕获，把复杂站点的接口探索压到极少轮次，以低 token、高确定性 JSON 返回结果。

### 2. 凭证隔离与原子盲填（Profile-Scoped Credential Vault Broker）
针对“Agent 需要自动登录/续期，但明文密码与 2FA 密钥绝不能进入 LLM 上下文”的核心矛盾，在 Sedna 内核层提供类似 1Password / Passkey 理念、面向 Agent 运行时的凭证执行代理：

- **复用权威凭证源**：不自造密码管理器，在 `orbit-agent-core::vault` 中实现 `CompositeVault`，向下直连 **macOS Keychain**、**1Password CLI（`op`）** 与受 `hooks_allowed()` 门控的本地 `DevFileBackend`（`ORBIT_DEV_VAULT_FILE`），并支持 **Passkey（WebAuthn）** 交接检测。
- **统一暴露给 MCP、CLI 与 SDK**：保持 Slim 3-tool 工具面，新增 `auth` MCP 工具（总计 44 个工具）及 `sedna auth` / `p.auth.*` / `p.authState()` / `p.ensureAuth()`：
  - `auth(action: "list")`（CLI: `sedna auth list` / SDK: `p.auth.list()`）：仅返回当前作用域下的脱敏句柄 `{ id, domain, label, has_totp }`，永不返回明文密码或 TOTP 种子。
  - `auth(action: "login" | "fill")`（CLI: `sedna auth login <id>` / `fill <id>` / SDK: `p.auth.login(id)` / `p.auth.fill(id, field)`）：由 Sedna 原生 Rust 在**原子登录事务**内执行——严格校验当前页面真实 Origin（拒绝钓鱼域、跨域 iframe）→ 期间通过 `AuthSealGuard` 锁死 Agent 的 `eval`/DOM 读取/截屏/`FastRouter` 权限 → 通过 `Runtime.callFunctionOn` 参数绑定本地取密并填表、计算 RFC 6238 TOTP、提交并检测导航/MFA/Passkey/CAPTCHA → 清理内存并将已登录标签交还给 Agent（仅返回 `{ ok, logged_in, url }`）。
- **Profile / Space 级硬隔离不变量（已实现并强制执行）**：

| Space / Profile 类型 | 能否感知凭证目录（`auth_list`） | 能否执行盲填登录（`auth_login` / `auth_fill`） | 登录/测试产生的凭据是否持久化 |
| --- | --- | --- | --- |
| **Main / 命名日常 Profile** | 仅可见绑定到该 Profile 的脱敏元数据 | 允许（按站点风险策略静默或 Touch ID） | 按用户配置写回对应 Keychain / 1Password |
| **独立多 Profile（如 Work）** | 仅可见绑定到该 Profile 的命名空间 / Vault，严禁跨 Profile 串号 | 仅限该 Profile 对应凭证 | 仅写回该 Profile 对应库 |
| **`clone_space`（克隆任务空间）** | 默认继承活 Cookie；密码库默认关闭或仅显式开启 `vault: "read_only"` | 仅显式授权时允许重登 | **禁止写回**（防临时任务污染主库） |
| **`ephemeral` / `isolated` / 私密窗口 / 测试环境** | **强制返回空**（`vault_available: false`，禁止枚举探测） | **直接拒绝** | **零落盘**，销毁即清空，零残留 |

### 3. 平滑鉴权交接与 PA 桥接交付
- **平滑鉴权交接（Auth Handoff）**：已扩展 `hand_off(..., kind: "general" | "auth" | "passkey" | "oauth" | "mfa" | "captcha", tab)`，遇到强制真人在场的硬件 Passkey（Touch ID）、OAuth 授权页或强人机校验（Turnstile / reCAPTCHA）时，统一触发通知并定位到对应标签让用户处理一次，完成后无缝交还 PA 继续执行。
- **PA 桥接与交付（Bridge & Delivery）**：已实现 `crates/orbit-agent/src/webhook.rs`（`orbit.deliver()` / `sedna collect --webhook` / `sedna watch --webhook`），支持 `X-Sedna-Signature-256: sha256=<hex>` HMAC-SHA256 签名与 5xx/传输错误有界重试，以及 `sedna watch` 轮询监听。

- **M2 完成标准**：任意已登录站点均可通过统一接口完成发现、采集、状态回传与异常登录接管；盲填原语在 MCP/CLI/SDK 全链路不泄露明文；`ephemeral`/`isolated`/测试空间对主密码库严格零可见、零盲填、零落盘，均有单测与隔离真机验证（`pa-scaffolding`）覆盖。

## M3：轻量本地配方（基于 `~/.sedna/skills`，已完成）

明确架构边界：**通用高层 Skills、记忆与任务编排归属外部 Personal Agent，Sedna 不重复建设重型通用 Skills 平台**（避免“双脑分裂”与脆弱 DOM 脚本维护负担）。已增强轻量 [skills_store.rs](../crates/orbit-agent/src/skills_store.rs)（`sedna skill init` / `save --kind <general|login|poll|api>` / `run` / `poll` + `⌘L` `skill`/`recipe` 前缀检索），聚焦三类高价值、确定性的窄场景：

1. **零明文登录配方（Login Recipes）**：针对多步奇葩登录页，配方中只存步骤与 `p.auth.*` 盲填占位符，并通过 `check_no_plaintext_secrets` 拒绝落盘明文密码或 `otpauth://` TOTP 密钥（`0600` 权限落盘），天然受 M2 的 Profile × Vault 硬隔离矩阵约束。
2. **零 LLM 成本后台定时轮询**：通过 `sedna skill poll` 在持久 QuickJS 会话中发轻量 `fetch`（毫秒级、0 token），基于规范化结果的 SHA-256 差异检测（`--state-file`），仅在实际变化时通过 HMAC-SHA256 Webhook 唤醒外部 PA。
3. **高探索成本的稳定内部 API 配方 & `⌘L` 快捷动作**：将稳定内部 API 调用或常用动作沉淀为极简本地配方，在 `⌘L` 命令栏中输入 `skill` / `recipe` 前缀或按当前站点域名优先匹配触发。

- **完成标准（已达成）**：支持 `sedna skill init` / `save --kind` / `poll` 全链路与 `p.auth.*` 盲填占位符；`check_no_plaintext_secrets` 拦截明文密钥；`⌘L` `skill`/`recipe` 前缀检索可用；已覆盖单测与隔离真机验证（`local-recipes`）。

---

## 持续工程底座与发布门禁

- **日常门禁**：日常迭代运行 `just v`（按变更自动裁剪并缓存指纹；`just v --app` 补跑受影响真机用例）或显式全量 `just fmt-check && just clippy && just test`；真实 macOS 窗口套件（`just smoke`、`just verify`、`just ui-review`、`just preflight` / `just preflight --full`）必须在解锁的 Mac 上串行执行，详见[开发验证指南](development.md#testing-and-typechecking)与[发布说明](release.md#preflight)。
- **历史基线归档**：`v0.3.7`–`v0.4.1` 期间关于并发读取、同步表单与 Space 热切换的阶段性数据及[性能方案](reports/performance-plan-2026-12-12.zh-CN.md)、[预览版实测](reports/performance-preview-2026-12-12.zh-CN.md)保留在 `docs/reports/` 与[基准文档](benchmarks/README.md)中作为回归参考。
- **台账与路线**：已复现缺陷统一记录在 [Bug 台账](bugs.md)，长期架构边界与已交付里程碑维护在[产品路线图](agent-roadmap.md)。
