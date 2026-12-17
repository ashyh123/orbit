# Sedna 产品路线图

[文档索引](README.md) · [当前计划与验收标准](current-plan.md) · [Agent 接口](agents.md) · [性能与任务基准](benchmarks/README.md)

Sedna 是一款 **macOS-only** 原生浏览器，定位为纯本地的 **Personal Agent（PA）脚手架与安全身份网关（Runtime Identity Gateway & Session Substrate）**。用户自选外部 Agent，通过本地 MCP、CLI 或本地 API 复用浏览器中的常驻已登录 Space、Profile、Cookie、受控凭证盲填代理与轻量本地配方。Sedna 不内置模型、聊天界面或模型订阅，不要求模型 API 密钥，也不调用外部 AI 服务。

## 优先解决的问题

| 方向 | 用户应当能做到什么 | 取舍 |
| --- | --- | --- |
| macOS 单端专注 | 在单一平台上把构建、测试、发布与日常稳定性打磨到极致 | 已在 M0 移除 Windows / Linux 代码与多端 CI，集中全部精力打磨 Mac 端体验 |
| UI 基础重构 | 侧栏、顶栏、命令栏与新标签页拥有统一的原生质感与清晰信息密度 | 在不引入复杂 AI 面板的前提下先重构基础浏览界面（M1），保持响应速度与焦点稳定性 |
| PA 脚手架与安全身份网关 | 在不向大模型暴露明文密码的前提下，让外部 PA 复用常驻已登录 Space 与 Profile/Cookie 打通任意站点；测试/隔离空间严格零凭证可见 | 不写死少数站点爬虫，也不自造密码管理器；向下对接 macOS Keychain / 1Password / Passkey，在浏览器内核层做原子盲填与 Profile 硬隔离（M2） |
| 轻量本地配方边界 | 仅在“零明文登录配方、零 token 后台轮询、高探索成本内部 API”三类窄场景沉淀确定性脚本 | 不建重型通用 Skills 平台，避免与外部 PA 的 Skills/Memory 双脑分裂；高层编排归还外部 PA（M3 按需收敛） |

具体排期和验证进度只在[当前计划](current-plan.md)维护。下列候选项没有绑定具体发布版本。

## 未完成

- **操作回放（Replay）**。先让开发者按步骤查到动作、等待、结果和失败原因。再评估是否需要 GPUI 时间轴、`IOSurface` 关键帧、快照差异和从指定步骤导出 QuickJS 脚本。
- **多标签实时预览（Agent Wall）**。原设想是让用户同时查看 4 到 9 个后台标签，点选后放大或接管。先验证并发截图是否及时、缩略图能否释放，以及前台输入是否受影响。
- **站点自定义（Local Site Boosts）**。按域名保存本地 CSS 和 JavaScript，作为独立候选功能保留。
- **扩展侧边栏稳定性**。[BUG-002](bugs.md#bug-002) 的应用层修复已完成。CEF 158 的 `OffscreenDocument` 超时仍需在升级或打补丁时复验。
- **Windows / Linux 跨平台支持（已暂停并清理）**。已在 M0 移除多端构建与跨平台分支，待 macOS 端打磨成熟后再评估是否重启。
- **macOS 发行**。仓库有[自编译媒体编解码器的流程](codecs.md)。正式发行仍需核对所用 CEF 包，并完成 [Developer ID 签名、公证和 Sparkle 更新验证](release.md)。Passkeys 的授权条件见[发布说明](release.md#passkeys)。

## 已发布的里程碑

| 版本或阶段 | 已有能力 |
| --- | --- |
| 阶段 0 至 4 | 本地验证、Space 切换基准、`os_signpost`、消息泵卡顿记录。通过 `RendererBridge` 共享内存、`dirty_epoch` 和差异快照减少重复读取，通过 OSR 和 `IOSurface` 截图 |
| 阶段 5 至 8 | QuickJS-NG 脚本和命名会话、`batch`、原生页面接管、导入、文件传输、弹窗、动作回执、TaskSpace、取消和逐标签锁。CLI 支持安装、配置与诊断 |
| 阶段 9 至 10 的主体 | 本地录制与脚本、`page.watch`、`fetchAll`、WebMCP、Agent 画中画、Space 徽标、固定上下文、广告过滤、键盘提示、站点路由和休眠 |
| v0.3.6 – v0.3.9 | 修复浏览器、扩展和 Agent 多项问题；升级 Toolbar Spaces 实时状态、Spaces Overview 置顶与主菜单重设计；新增 `just preflight` 与发布流水线 |
| v0.4.0 – v0.4.1 | 修复 App Nap/休眠卡死、Mac 空闲睡眠阻止、阅读模式、离开确认与表单休眠保护（`BUG-058`–`071`）；上线 Agent 页面结构感知（`p.describe` / `p.collections` / `p.changes`）、解耦 `gpui-pilot` UI 审阅引擎并修复 `BUG-066`、`BUG-072`–`087` |
| M0（macOS-only） | 移除 Windows / Linux 跨平台代码、构建路径与自动多端 CI，全面切换为本地分级验证（`just v`）并专注 macOS 单端演进 |

开发历史中曾以 v0.4.0 称呼的一批早期改动（含 `e2b3982`）曾随 v0.3.5 发布。早期对照数据见 [Phase 6 报告](benchmarks/agent/phase6-vs-egolite.json)。可用 `git log -- docs/agent-roadmap.md` 查阅各阶段的原始规划。

## 范围边界

浏览器保持纯本地 BYO-Agent / Personal Agent 脚手架与安全身份网关模式。外部模型仅用于用户自选的客户端或独立评测。不自造独立云密码管理器；云账号同步服务端和无头云爬虫服务不在产品范围内。
