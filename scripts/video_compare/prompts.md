# Orbit Browser vs Ego-Lite 视频对比提示词与操作手册

本手册用于 **Scheme A（真实 AI Agent 端到端驱动）** 的 6 题对比录制：统一在 **Antigravity** 中使用 **`hygo`** 模型驱动两个浏览器完成完全一致的真实网页任务。

---

## 1. Antigravity + `hygo` 环境配置

录制前请确保 Antigravity 当前会话模型已切换为 **`hygo`**，并分别完成两个浏览器的驱动配置：

### Orbit Browser（MCP 驱动）

1. 打开 Orbit Browser，前往 **Settings › Experimental**，开启 **Let agents use Orbit**。
2. 在 Antigravity 的 MCP 配置文件中添加 `orbit` server：

```json
{
  "mcpServers": {
    "orbit": {
      "command": "/Applications/Orbit Browser.app/Contents/MacOS/orbit",
      "args": ["mcp"]
    }
  }
}
```

3. 保存配置后重载 Antigravity MCP 连接，确认 `orbit` 工具列表可用。

### Ego-Lite（`ego-browser` Skill 驱动）

1. 确认 `ego-browser` CLI 已安装且位于 `PATH` 中（可在终端运行 `which ego-browser` 验证）。
2. 在 Antigravity 中确认 `ego-browser` skill 已启用，录制 Ego-Lite 组时直接使用该 skill 驱动浏览器。

---

## 2. 公平性与录前检查清单

每题双浏览器对比录制前，请逐项确认：

- [ ] **同一模型**：两轮均在 Antigravity 中使用相同的 **`hygo`** 模型，且开启全新对话避免上下文污染。
- [ ] **勿扰模式**：开启 macOS 勿扰模式，关闭系统通知、IM 弹窗与屏保。
- [ ] **窗口尺寸统一**：运行 `python3 scripts/video_compare/window_prep.py` 将两个浏览器窗口对齐到完全一致的位置与尺寸。
- [ ] **干净初始状态**：每题开始前新开干净标签页 / TaskSpace，关闭无关标签页、书签栏弹窗或调试面板。
- [ ] **缩放 100%**：确保两个浏览器页面缩放均为 `100%`（`Cmd + 0` 重置）。
- [ ] **无遮挡画面**：关闭桌面无关窗口，避免录屏区域出现额外浮窗。
- [ ] **就近连录**：同一题的 Orbit 与 Ego-Lite 版本尽量连续录制，减少动态网页（如 Hacker News、Hugging Face）内容漂移。

---

## 3. T1–T6 一键复制提示词

> 每题的 `Orbit 版` 与 `Ego-Lite 版` 仅首行浏览器驱动声明不同，任务正文与 [tasks.json](file:///Users/ashyh666/.gemini/antigravity/scratch/orbit/scripts/video_compare/tasks.json) 逐字一致。

### T1 · GitHub 开源项目速查

**Orbit 版**
```text
请使用 Orbit MCP 工具操作 Orbit Browser 完成以下任务：
打开 https://github.com ，搜索并进入仓库 zed-industries/zed。先打开 Releases 页面，提取最新正式版（非 Pre-release / Preview）的版本号、发布日期和前 3 条主要更新亮点；然后进入 Issues 页面，按最近评论时间（Most recently commented）排序，提取排在第一位的 Open Issue 标题。最后用中文简洁整理输出以上结果。
```

**Ego-Lite 版**
```text
请使用 ego-browser 驱动 Ego-Lite 完成以下任务：
打开 https://github.com ，搜索并进入仓库 zed-industries/zed。先打开 Releases 页面，提取最新正式版（非 Pre-release / Preview）的版本号、发布日期和前 3 条主要更新亮点；然后进入 Issues 页面，按最近评论时间（Most recently commented）排序，提取排在第一位的 Open Issue 标题。最后用中文简洁整理输出以上结果。
```

---

### T2 · Apple 官网选配 MacBook

**Orbit 版**
```text
请使用 Orbit MCP 工具操作 Orbit Browser 完成以下任务：
打开 https://www.apple.com/shop/buy-mac/macbook-pro ，选择 14-inch MacBook Pro 与 Space Black（深空黑）配色进入定制页面。在默认基础配置上，将统一内存（Unified Memory）向上升级一档，并将固态硬盘（SSD Storage）向上升级一档。完成后滚动至页面底部的配置摘要区域，读取最终配置明细与总价，用中文简洁输出。
```

**Ego-Lite 版**
```text
请使用 ego-browser 驱动 Ego-Lite 完成以下任务：
打开 https://www.apple.com/shop/buy-mac/macbook-pro ，选择 14-inch MacBook Pro 与 Space Black（深空黑）配色进入定制页面。在默认基础配置上，将统一内存（Unified Memory）向上升级一档，并将固态硬盘（SSD Storage）向上升级一档。完成后滚动至页面底部的配置摘要区域，读取最终配置明细与总价，用中文简洁输出。
```

---

### T3 · Hugging Face 模型筛选对比

**Orbit 版**
```text
请使用 Orbit MCP 工具操作 Orbit Browser 完成以下任务：
打开 https://huggingface.co/models ，在左侧任务筛选中选择 Text Generation，并将排序方式设为 Trending。依次打开排名前 2 位的模型卡片页面，提取每个模型的名称、参数规模/架构标签、开源协议（License）以及近期下载量，最后用中文输出一份简明对比。
```

**Ego-Lite 版**
```text
请使用 ego-browser 驱动 Ego-Lite 完成以下任务：
打开 https://huggingface.co/models ，在左侧任务筛选中选择 Text Generation，并将排序方式设为 Trending。依次打开排名前 2 位的模型卡片页面，提取每个模型的名称、参数规模/架构标签、开源协议（License）以及近期下载量，最后用中文输出一份简明对比。
```

---

### T4 · Wikipedia 多跳知识查证

**Orbit 版**
```text
请使用 Orbit MCP 工具操作 Orbit Browser 完成以下任务：
打开 https://en.wikipedia.org/wiki/Chromium_(web_browser) 。从页面中的链接跳转到 Blink 渲染引擎词条，查证其首次发布年份以及它所分叉自（forked from）的引擎名称；再跳转至 V8 JavaScript 引擎词条，查证其最初的首席设计师（original lead designer）。最后用中文分条总结这 3 项查证结果。
```

**Ego-Lite 版**
```text
请使用 ego-browser 驱动 Ego-Lite 完成以下任务：
打开 https://en.wikipedia.org/wiki/Chromium_(web_browser) 。从页面中的链接跳转到 Blink 渲染引擎词条，查证其首次发布年份以及它所分叉自（forked from）的引擎名称；再跳转至 V8 JavaScript 引擎词条，查证其最初的首席设计师（original lead designer）。最后用中文分条总结这 3 项查证结果。
```

---

### T5 · Hacker News Top 4 多标签并发速览

**Orbit 版**
```text
请使用 Orbit MCP 工具操作 Orbit Browser 完成以下任务（可并行打开多个标签页以提升效率）：
打开 https://news.ycombinator.com ，读取首页排名前 4 的条目，在多个标签页中并行打开这 4 条新闻对应的评论区（comments）页面。分别提取每条讨论中排在最前面的热评作者及其核心观点，最后用中文整理为 4 条要点摘要。
```

**Ego-Lite 版**
```text
请使用 ego-browser 驱动 Ego-Lite 完成以下任务：
打开 https://news.ycombinator.com ，读取首页排名前 4 的条目，在多个标签页中并行打开这 4 条新闻对应的评论区（comments）页面。分别提取每条讨论中排在最前面的热评作者及其核心观点，最后用中文整理为 4 条要点摘要。
```

---

### T6 · 中途人工接管与无缝续跑

**Orbit 版**
```text
请使用 Orbit MCP 工具操作 Orbit Browser 完成以下任务：
打开 https://news.ycombinator.com ，先浏览首页热门讨论列表并准备挑选一篇深入阅读。执行中途我会人工接管浏览器，手动向下滚动并点进我感兴趣的某条讨论页面，随后将控制权交还给你。收到交还后，请基于当前已打开的页面继续执行，提取该帖标题、发帖人与前 3 条高赞评论的核心观点，并用中文输出简洁总结。
```

**Ego-Lite 版**
```text
请使用 ego-browser 驱动 Ego-Lite 完成以下任务：
打开 https://news.ycombinator.com ，先浏览首页热门讨论列表并准备挑选一篇深入阅读。执行中途我会人工接管浏览器，手动向下滚动并点进我感兴趣的某条讨论页面，随后将控制权交还给你。收到交还后，请基于当前已打开的页面继续执行，提取该帖标题、发帖人与前 3 条高赞评论的核心观点，并用中文输出简洁总结。
```

---

## 4. T6 人工接管分镜脚本（Cue Sheet）

为了保证双屏对比时节奏对齐、画面观感清晰，录制 T6 时请严格按以下时间节点操作（总时长约 40 秒）：

| 时间节点 | 阶段 | 画面与操作动作 | Orbit Browser 操作方式 | Ego-Lite 操作方式 |
| --- | --- | --- | --- | --- |
| `00s – 08s` | Agent 启动浏览 | 发送 T6 提示词，Agent 自动打开 HN 首页并开始读取/浏览列表。 | 保持观察，等待首页渲染完成且 Agent 开始读取页面。 | 保持观察，等待首页渲染完成且 Agent 开始读取页面。 |
| `08s – 11s` | **触发人工接管** | 录制者主动打断并接管浏览器控制权。 | 点击悬浮控条上的 **`Take over`** 按钮，或直接按 **`Esc`** 键暂停 Agent 接管。 | 触发人工接管流程（暂停/切入浏览器前台手动接管）。 |
| `11s – 24s` | 人工滚动选帖 | 录制者手动向下滚动首页约 1–2 屏，挑选一条评论数较多的讨论，点击其 `comments` 链接进入详情页并停顿 1 秒展示。 | 直接用鼠标滚轮与左键操作，画面可见接管状态指示。 | 直接在浏览器窗口中滚动并点击目标讨论的 `comments` 链接。 |
| `24s – 27s` | **交还控制权** | 录制者将控制权交还给 Agent。 | 点击悬浮控条上的 **`Hand back`** 按钮，将当前标签页控制权一键交还。 | 通过 `waitForControl` / 对话框确认已选好页面，指示 Agent 继续接管执行。 |
| `27s – 40s` | Agent 无缝续跑 | Agent 自动识别当前已打开的讨论页，读取标题、作者与前 3 条高赞评论并输出中文总结。 | 观察 Agent 直接在当前页继续读取并完成输出，无需重新打开页面。 | 观察 Agent 恢复接管当前页并完成总结输出。 |

> **拍摄提示**：T6 两轮尽量挑选评论结构相近的帖子（或同一条帖子），便于后期同屏对比接管响应速度与交还后的续跑流畅度。
