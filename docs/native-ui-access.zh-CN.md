# 如何让 @Computer 检查 Sedna 的 macOS 原生界面

[文档索引](README.md) · [当前计划](current-plan.md) · [本地预览版](development.md#local-preview) · [预览版实测](reports/performance-preview-2026-12-12.zh-CN.md)

开发版和预览版可用 [`just ui-review`](ui-review.zh-CN.md) 在隔离实例里直接操作 GPUI 控件。下方流程用于核对系统辅助功能、真实窗口与前台焦点。

**当前状态**　预览版已有独立应用标识、包签名校验和空间概览的控件语义。2026-12-12 检查安装版时，宿主未批准访问。预览版的原生控件树和键盘操作仍待 @Computer 验收。

用户在 ChatGPT / Codex 桌面端批准 Computer Use 访问指定应用。macOS 另行控制执行方的屏幕录制和辅助功能权限。Sedna 无法代替宿主批准访问。

## 本机先做什么

1. 在桌面端打开 **Settings → Computer use → Control**，检查 **Any App** 是否已安装并开启。若客户端显示 Computer Use 插件页，在该页检查启用状态。按 [OpenAI 的 Computer Use 说明](https://learn.chatgpt.com/docs/computer-use)，应用级确认在任务访问时出现，**Always-allowed apps** 显示已长期允许的应用。仅本次检查可选一次性允许，无需长期授权。
2. 在 macOS **系统设置 → 隐私与安全性** 中检查 **Codex Computer Use** 的辅助功能与屏幕录制权限。若受组织管理，还要核对[工作区的应用访问规则](https://help.openai.com/en/articles/20001510-manage-browser-and-computer-use-in-your-enterprise-workspace)。在 Sedna 里打开 Agent 接口、修改项目沙箱或增加 MCP 工具都无法完成这一步。
3. 用绝对路径指定目标。下面以安装版为例。检查预览版时，先用 `just preview` 构建并打开应用，用 `realpath "target/preview/Sedna Preview.app"` 取得路径，替换示例中的安装路径。先验证只读，再做交互。

> @Computer 请访问 `/Applications/Sedna.app`。先只读取当前原生窗口的控件树，告诉我能否识别侧栏、地址栏和空间概览。不要读取网页正文或复述已打开的标签标题。

若宿主仍直接拒绝且没有弹窗，记录发生时间、宿主版本、目标路径、签名状态和错误。向宿主侧排查批准策略。此时还没取得 UI，不能据此推断 Sedna 的 AX 树为空。无需重置全机隐私权限。

## 2026-12-12 的现场证据

- @Computer 能列出运行中的 Sedna。按 `io.github.ashyh123.sedna` 查找时报告五个匹配路径，按完整路径 `/Applications/Sedna.app` 请求三次均返回 `Computer Use was not approved to use Sedna`。前者是目标选择歧义，后者是访问未获批准。尚无证据表明它们有相同根因。
- 当时只读检查了下列三份包，未包含后续的预览版。三份包的 plist 都是 `io.github.ashyh123.sedna`，浏览器与 CLI 二进制的 SHA-256 与原始输出保存在本机测量包的 `identity.txt` 中。

| 应用 | 签名标识 | 包签名严格校验 | 观察 |
|---|---|---|---|
| `/Applications/Sedna.app` | `orbit_browser` | 退出码 1 | linker-signed，Info.plist 未绑定，无密封资源 |
| `target/bundle/orbit-browser.app` | `orbit_browser` | 退出码 1 | 与安装版的主程序及 CLI 分别匹配 |
| `target/release-bundle/Sedna.app` | `io.github.ashyh123.sedna` | 退出码 0 | 包级 ad hoc 签名，无 Team ID |

```sh
app=/Applications/Sedna.app
plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist"
codesign -dvv "$app"
codesign --verify --deep --strict "$app"
```

安装版报错为 `code has no resources but signature indicates they must be present`。这可以证明包的签名校验失败。**没有证据表明签名通过就会弹出 @Computer 授权框**，也不能把 ad hoc 校验通过当成 Developer ID 签名或公证。参见 [Apple 的代码签名说明](https://developer.apple.com/library/archive/technotes/tn2206/_index.html)。

## 预览版已实现的部分

### 应用身份与安装

- [打包命令](../xtask/src/main.rs)区分开发包、本地预览包和发行包。预览版名为 `Sedna Preview`。[应用与 Helper 标识](../xtask/src/info_plist.rs)分别为 `io.github.ashyh123.sedna.preview` 和以该 ID 开头的子标识。用户配置与 socket 目录见[本地预览指南](development.md#local-preview)。安装版和旧开发包仍可能同名，定位时继续使用完整路径。
- [安装流程](../xtask/src/install.rs)检查正式版标识，拒绝用预览版替换安装版。`install_into` 调用 [`verify_bundle`](../xtask/src/sign.rs) 校验来源和复制后的临时副本，再次确认应用已退出后才替换。签名发行仍走[发布预检和签名流程](release.md#preflight)。
- 包校验和应用访问授权分开记录。[AXIsProcessTrustedWithOptions](https://developer.apple.com/documentation/applicationservices/1459186-axisprocesstrustedwithoptions) 检查调用进程。如果由 Sedna 调用，得到的只是 Sedna 自身的状态。

### 原生控件与待验收行为

[空间概览](../app/src/browser/spaces_overview.rs)已给关闭、空间卡片、删除和新建控件声明按钮角色、可访问名称和键盘焦点。以下行为仍需实机验证。

| 位置 | 代码中已有的支持 | 实机检查 |
| --- | --- | --- |
| 概览关闭和新建 | 按钮名称支持中英文 | Tab 和 Shift-Tab 能逐项移动。关闭后焦点回到浏览器，新建仅触发一次 |
| 空间卡片 | 按稳定 Space ID 寻址，名称包含当前空间和需要接管的状态 | 排序变化后仍能打开目标空间，Esc 能退出概览 |
| 删除入口 | 独立的同级按钮，名称包含空间名 | 选择卡片不会触发删除。删除沿用原确认流程 |
| 地址栏、命令栏和 CEF 页面 | [输入框](../app/src/text_input.rs)和[建议列表](../app/src/command_bar.rs)提供控件语义 | ⌘L 后能定位文本框，中文合成不中断，Esc 返回。分别检查聚焦、键入和设值，密码字段不暴露值 |
| 标签和分屏 | [标签选中态](../app/src/browser.rs)和[分隔条](../app/src/browser/split.rs) | 同名标签可区分，当前窗格可定位，隐藏窗格不抢焦点 |

若按名称找到控件却无法触发，先核对角色、ID 和命中区域，再检查 GPUI 的动作分发。为特殊控件增加 `on_a11y_action` 时，复用原业务动作并检查是否重复触发。GPUI 补丁按[仓库约定](../AGENTS.md#repository-map)维护。

## 分层验收

1. 包校验成功，完整路径唯一可确定。保留个人安装和设置，不从项目里改宿主权限。
2. 用 [Xcode Accessibility Inspector](https://developer.apple.com/documentation/accessibility/accessibility-inspector) 检查原生层级、名称、边界、焦点和动作。测试空窗口、两个同名标签、三窗格、私密窗口与待交接空间。不要把私密内容、AX 树全文或截图写到性能日志。
3. 用户批准 @Computer 后，在独立临时窗口检查 ⌘T、⌘L、Esc、侧栏、概览和分屏，记录是否能稳定定位和操作，完成后只关测试窗口。若 Inspector 可见而 @Computer 在选取应用时被拒，回到宿主批准层排查。若已获批却只有窗口没有控件，再查 AccessKit 激活、GPUI 弹窗和 CEF 子视图边界。
4. 将授权状态、原生可访问性、网页 MCP 可用性作为三个独立结果报告。Sedna 保持零内置 AI，签名版开发开关和现有 socket 边界不变。
