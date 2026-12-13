# Sedna 产品路线图

[文档索引](README.md) · [当前计划与验收标准](current-plan.md) · [Agent 接口](agents.md) · [性能与任务基准](benchmarks/README.md)

Sedna 是一款以 macOS 为主的原生浏览器。用户自选外部 Agent，通过本地 MCP 或 CLI 操作浏览器。Sedna 不内置模型、聊天界面或模型订阅，不要求模型 API 密钥，也不调用外部 AI 服务。

## 优先解决的问题

| 方向 | 用户应当能做到什么 | 取舍 |
| --- | --- | --- |
| 后台任务 | 用户继续在前台输入和切换标签。Agent 能确认每次操作生效，在需要人处理时交还控制权 | 优先处理漏点、重复提交、旧截图和任务清理，再缩短等待 |
| 日用浏览 | 在命令栏输入、切换 Space、唤醒标签时保留焦点和页面状态 | 用实际按键、可见内容和可操作时间验收。单个函数的耗时只用于定位 |
| 脚本和 MCP | 用少量调用完成多步任务，出错时知道哪一步生效 | 保持 Slim 为默认工具列表。先改进现有脚本接口、回执和示例，控制工具数量 |
| 分发和维护 | 在 Mac 上安装、升级和恢复浏览器 | 先验证构建身份和发布流程。Windows、Linux 继续维护构建与测试基础，目前仅正式发布 macOS 版 |

具体排期和验证进度只在[当前计划](current-plan.md)维护。下列候选项没有绑定发布版本。

## 未完成

- **操作回放（Replay）**。先让开发者按步骤查到动作、等待、结果和失败原因。再评估是否需要 GPUI 时间轴、`IOSurface` 关键帧、快照差异和从指定步骤导出 QuickJS 脚本。
- **多标签实时预览（Agent Wall）**。原设想是让用户同时查看 4 到 9 个后台标签，点选后放大或接管。先验证并发截图是否及时、缩略图能否释放，以及前台输入是否受影响。
- **站点自定义（Local Site Boosts）**。按域名保存本地 CSS 和 JavaScript，作为独立候选功能保留。
- **扩展侧边栏稳定性**。[BUG-002](bugs.md#bug-002) 的应用层修复已完成。CEF 158 的 `OffscreenDocument` 超时仍需在升级或打补丁时复验。
- **跨平台运行验证**。Windows 和 Linux 已有打包路径，Windows 已接入命名管道。构建通过后仍需验证各平台的窗口、输入、会话和资源清理。见[平台与 CI 范围](development.md#ci-and-release-checks)。
- **macOS 发行**。仓库有[自编译媒体编解码器的流程](codecs.md)。正式发行仍需核对所用 CEF 包，并完成 [Developer ID 签名、公证和 Sparkle 更新验证](release.md)。Passkeys 的授权条件见[发布说明](release.md#passkeys)。

## 已发布的里程碑

| 版本或阶段 | 已有能力 |
| --- | --- |
| 阶段 0 至 4 | 本地验证、Space 切换基准、`os_signpost`、消息泵卡顿记录。通过 `RendererBridge` 共享内存、`dirty_epoch` 和差异快照减少重复读取，通过 OSR 和 `IOSurface` 截图 |
| 阶段 5 至 8 | QuickJS-NG 脚本和命名会话、`batch`、原生页面接管、导入、文件传输、弹窗、动作回执、TaskSpace、取消和逐标签锁。CLI 支持安装、配置与诊断 |
| 阶段 9 至 10 的主体 | 本地录制与脚本、`page.watch`、`fetchAll`、WebMCP、Agent 画中画、Space 徽标、固定上下文、广告过滤、键盘提示、站点路由和休眠 |
| v0.3.6 | 修复浏览器、扩展和 Agent 的多项问题，增加标签与 Space 休眠检查。见 [Bug 台账](bugs.md) |
| v0.3.7 | 改进脚本与页面读取，减少多步任务中的调用，增加[真实 Agent 任务评测](benchmarks/README.md) |

开发历史中曾以 v0.4.0 称呼的一批改动（含 `e2b3982`）已随 v0.3.5 发布。早期对照数据见 [Phase 6 报告](benchmarks/agent/phase6-vs-egolite.json)。可用 `git log -- docs/agent-roadmap.md` 查阅各阶段的原始规划。

## 范围边界

浏览器保持本地 BYO-Agent 模式。外部模型仅用于用户自选的客户端或独立评测。云账号同步服务端和无头云爬虫服务不在产品范围内。
