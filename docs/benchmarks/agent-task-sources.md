# 浏览器 / Web Agent 基准调研：任务来源与评测方法

[文档索引](../README.md) · [任务评测命令与结果](README.md#open-ended-agent-tasks-just-bench-agent-tasks) · [当前计划](../current-plan.md)

> 用途：为 Sedna（`sedna mcp`）与 EgoLite（`ego-browser` CLI）设计一套**开放式 agent 任务基准**。两者由同一个 LLM agent（如 Claude Code headless）和同一份 prompt 驱动，所有任务跑在**本地确定性 fixture 页面**上，由程序化 checker 判定成败。
> 评测维度：任务成功率、驱动 agent 消耗的总 token、墙钟完成时间、每个**成功**任务的 token 与时间。
> 调研日期：2026-12-11。只用一手来源（arXiv 论文、官方 GitHub 仓库与任务文件、官方站点）。每条事实都附 URL；无法追溯到一手来源的内容标注「未核实」。

## 摘要

- 本文覆盖 **16 个基准**：WebArena、VisualWebArena、Mind2Web、Online-Mind2Web、WebVoyager、BrowseComp、GAIA（含 web 子集）、AssistantBench、MiniWoB++、WorkArena、WorkArena++、BrowserGym（框架/生态）、WebShop、WebGames、REAL、BearCubs，另附 Browser Use 官方基准。
- **判定方式分三类**：
  1. 程序化状态检查：WebArena `program_html`、WorkArena 查后端数据库、REAL 比对 localStorage、WebShop 属性奖励、MiniWoB++ 任务内奖励、WebGames 完成口令。
  2. 答案匹配：GAIA quasi exact match、AssistantBench F1 部分得分、WebArena `string_match`。
  3. LLM / 人工裁判：WebVoyager、Online-Mind2Web 的 WebJudge、BrowseComp、Browser Use。

  我们要在本地 fixture 上做可复现对比，应只用第 1、2 类，不用 LLM 裁判。
- **成本指标极少被报告**：大多数论文只报成功率，最多加步数。明确报金额或 token 的有：AssistantBench（每题美元）、BrowserGym Ecosystem（每个基准的总美元和平均步数）、Online-Mind2Web（裁判 token 和步数效率）、HAL（成本-准确率 Pareto）、Browser Use（每轮美元）。**没有任何一个基准把墙钟时间当作 agent 的主指标**；WebArena、GAIA、BearCubs、WebGames 只报人类耗时。因此，在我们的评测里，token 和时间要自己定义和测量（见第 5 节）。
- **能离线 / 自托管的**：WebArena、VisualWebArena（Docker）、WebShop（Flask/本地）、MiniWoB++（本地 HTML）、WebGames（`pnpm run dev`）、REAL（确定性克隆站，本地运行方式未核实）、Mind2Web（离线快照，但只能做逐步评测）。需要线上真实网站的：Online-Mind2Web、WebVoyager、BrowseComp、GAIA、AssistantBench、BearCubs、Browser Use Bench。WorkArena 需要 ServiceNow 云实例。
- **第 4 节给出 25 个候选任务模板**。它们偏向大 DOM、长列表、异步加载、DOM 重渲染导致的 stale ref、多步表单和多标签页，因为这些场景最能拉开 token 和时间的差距。
- **统计建议**：每个任务每个浏览器至少跑 5 次（k=5）。同时报 pass@1（均值）和 pass^k（可靠性）。两个浏览器做**任务级配对**比较，按 ABBA 交错排程。token 和时间用中位数和配对差的 bootstrap 置信区间。

---

## 1. 各基准详情

### 1.1 WebArena

- **测什么**：在自托管的真实功能网站上完成长程任务，判定看**功能正确性**。论文给出的站点覆盖电商、论坛、协作开发、内容管理四个领域，另有地图和维基作为辅助工具站。来源：[arXiv:2307.13854](https://arxiv.org/abs/2307.13854)
- **规模**：812 个测试任务，由 241 个意图模板实例化，平均每个模板约 3.3 个实例（[论文 HTML](https://arxiv.org/html/2307.13854v4)）。我们统计了官方 [`config_files/test.raw.json`](https://github.com/web-arena-x/webarena/blob/main/config_files/test.raw.json)（2026-12-11 下载）：
  - 站点分布：`shopping` 187、`shopping_admin` 182、`gitlab` 180、`map` 109、`reddit` 106，其余 48 个是跨站任务。
  - 判定类型分布：`string_match` 325、`program_html` 282、`url_match + program_html` 129、`url_match` 66、`string_match + url_match` 10。
  - 不可完成任务：参考答案 `fuzzy_match` 为 `"N/A"` 的有 36 条。这是本文按该字段的统计，不是论文给出的数字。
- **任务例子**（原文摘自 `test.raw.json`）：
  - task 0（shopping_admin）："What is the top-1 best-selling product in 2022"，判定为 `exact_match: "Quest Lumaflex™ Band"`
  - task 27（reddit）："Tell me the count of comments that have received more downvotes than upvotes for the user who made the latest post on the Showerthoughts forum."，判定为 `must_include: ["0"]`
  - task 155（map）："What is the minimum travel time by car from Animal Rescue League of Pittsburgh to Schenley park?"，判定为 `fuzzy_match: ["9min"]`
  - task 400（reddit）：'Change my reddit bio to "Pro Python Developer with 20 years of Experience"'，判定为 `program_html`：打开用户页，执行 `document.querySelector(".user-bio__biography").outerText` 后做 exact_match
  - task 700（shopping_admin）："Draft a new marketing price rule for fall discount that offers $10 discount on checkout for all customers"，判定为 `url_match` 加多个表单字段 locator 检查
- **判定方法**（[论文 HTML](https://arxiv.org/html/2307.13854v4)）：
  - `exact_match`、`must_include`、`fuzzy_match`：fuzzy_match 由 GPT-4 判断语义等价。
  - `r_prog`：用 locator 取页面或数据库的中间状态，再检查关键词。
  - URL 匹配。
  - 回合上限是 30 次状态转移。同一观察上重复同一动作超过 3 次，或连续 3 次无效动作，执行即终止。
- **报告的指标**：只有成功率。GPT-4 agent 为 14.41%，人类为 78.24%（[abs](https://arxiv.org/abs/2307.13854)）。**不报 token 和成本**。时间方面只报人类平均完成用时 110s（[论文 HTML](https://arxiv.org/html/2307.13854v4)）。
- **离线 / 许可**：可以用 Docker 自托管，仓库提供 `environment_docker/` 和预装 AMI（[repo](https://github.com/web-arena-x/webarena)）。每轮评测后要重置环境。代码许可为 Apache-2.0。BrowserGym 指出，(V)WebArena 需要把容器恢复到初始状态，所以同一时间只能跑一个 agent（[arXiv:2412.05467](https://arxiv.org/html/2412.05467)）。

### 1.2 VisualWebArena

- **测什么**：需要视觉理解的 web 任务。共 910 个任务，站点为 Classifieds（新建，65,955 条 listing）、Shopping、Reddit（31,464 帖），部分任务跨站或用到 Wikipedia（[论文 HTML](https://arxiv.org/html/2401.13649v2)）。
- **任务例子**（论文 Table 2）：
  - "Buy the least expensive red blanket from the “Blankets & Throws” category."
  - "Add something like what the man is wearing to my wish list."
  - "Create a post for each of these images in the most related forums."
  - "Navigate to my listing of the white car and change the price to $25000. Update the price in the description as well."
- **判定方法**：`exact_match`、`must_include`、`must_exclude`、`fuzzy_match`、`eval_vqa`、`eval_fuzzy_image_match`，导航和操作类任务另加 URL 与 locator 页面状态检查（[论文 HTML](https://arxiv.org/html/2401.13649v2)）。
- **指标**：成功率。GPT-4V + SoM 为 16.37%，附录中 GPT-4o 为 19.78%，人类为 88.7%。论文报轨迹平均步数，**不报 token、成本或时间**（[论文 HTML](https://arxiv.org/html/2401.13649v2)）。
- **离线 / 许可**：Docker 自托管，有预装 AMI，许可为 MIT（[repo](https://github.com/web-arena-x/visualwebarena)）。

### 1.3 Mind2Web

- **测什么**：在真实网站上，按自然语言指令逐步预测下一个动作，测泛化能力。共 2,350 个任务，覆盖 137 个网站、31 个二级领域（归属 5 个一级领域），分为 Cross-Task、Cross-Website、Cross-Domain 三个测试集（[论文 HTML](https://arxiv.org/html/2306.06070)）。
- **任务例子**（原文）：
  - "Check for pickup restaurant available in Boston, NY on March 18, 5pm with just one guest"
  - "Compare the fare types to book a 1-adult ticket from Springfiels, IL to Austin, TX for April 29th 2023"
  - "Find a mini van at Brooklyn City from April 5th to April 8th for a 22 year old renter."
- **判定方法**：在离线缓存快照（MHTML、DOM snapshot、HAR、trace）上逐步比对，指标有：
  - Element Accuracy
  - Operation F1
  - Step Success Rate：元素和操作都对才算该步成功。
  - Success Rate：每一步都成功才算任务成功。

  如果需要的动作在采集时没有被缓存，任务会被判失败，所以可能出现假阴性（[论文 HTML](https://arxiv.org/html/2306.06070)）。
- **成本指标**：未报告。
- **离线 / 许可**：快照可以离线使用，但**不是可交互的端到端环境**。数据许可为 CC BY 4.0，代码为 MIT（[论文 HTML](https://arxiv.org/html/2306.06070)，[repo LICENSE](https://github.com/OSU-NLP-Group/Mind2Web)）。

### 1.4 Online-Mind2Web

- **测什么**：在线真实网站上的端到端任务。共 300 个任务、136 个网站。按人类参考步数分难度：easy（≤5 步）83 个，medium（6–10 步）143 个，hard（≥11 步）74 个（[论文 HTML](https://arxiv.org/html/2504.01382)）。
- **任务例子**（原文）：
  - "Browse 8K Samsung TVs that are open box."
  - "Compare Audi A7 with Audi A6 both made in 2023 and hide similarities"
  - "Browse used Mercedes-Benz cars from model years 2004 to 2012 on KBB and sort by highest price."
- **判定方法**：WebJudge，属于 LLM-as-a-judge，分三步：
  1. 识别关键点。
  2. 挑出关键截图：给截图的相关性打 1–5 分，阈值 δ=3。
  3. 判定结果。

  与人类判断的一致率：o4-mini 版 85.7%，WebJudge-7B 版 87.0%（[论文 HTML](https://arxiv.org/html/2504.01382)）。
- **成本与效率**：这是少数系统报告效率的论文。
  - 裁判 token：WebJudge（CoT）每个任务共约 67k token。
  - 效率：用 agent 步数与人类参考步数之比衡量。Operator 约为人类的 2.6×，其他 agent 约 1.0×。
  - 失败任务的平均步数接近成功任务的两倍（Browser Use、Claude Computer Use 3.7、Operator）。
  - 步数上限：SeeAct、Browser Use、Agent-E 为 25 步，Claude Computer Use 3.7 为 50 步。

  以上均出自[论文 HTML](https://arxiv.org/html/2504.01382)。
- **离线 / 许可**：依赖线上站点，不能离线。代码仓库许可为 MIT（[repo LICENSE](https://github.com/OSU-NLP-Group/Online-Mind2Web)）。Hugging Face 数据集的许可**未核实**（抓取失败）。

### 1.5 WebVoyager

- **测什么**：多模态 agent 在 15 个线上真实网站上的端到端任务，共 643 个。网站为 Allrecipes、Amazon、Apple、ArXiv、BBC News、Booking、Cambridge Dictionary、Coursera、ESPN、GitHub、Google Flights、Google Map、Google Search、Huggingface、Wolfram Alpha。另外用了 90 个 GAIA web 任务和 50 个 SeeAct 任务（[论文 HTML](https://arxiv.org/html/2401.13919)）。
- **任务例子**（原文）：
  - "Search for an Xbox Wireless controller with green color and rated above 4 stars."
  - "Find out which musician made the headlines in Music News."
  - "Find the cheapest available hotel room for a three-night stay from 1st Jan in Jakarta."
- **判定方法**：主指标是人工评估，另用 GPT-4V 做自动评估。自动评估与人类的一致率为 85.3%，Cohen's κ=0.70。agent 最多探索 15 步（[论文 HTML](https://arxiv.org/html/2401.13919)）。
- **指标**：成功率 59.1%（[abs](https://arxiv.org/abs/2401.13919)）。论文只给了一个 token 数字：15 步轨迹约需 "7000+ tokens" 的上下文。**不报总成本或墙钟时间**。
- **离线 / 许可**：依赖线上站点。Booking 和 Google Flights 的任务对日期敏感，运行前要手工更新。许可为 Apache-2.0（[repo](https://github.com/MinorJerry/WebVoyager)）。

### 1.6 BrowseComp（OpenAI）

- **测什么**：难找但容易验证的事实检索，需要长时间、多跳浏览。共 1,266 题（原 1,287 题，删去 21 题）（[论文 HTML](https://arxiv.org/html/2504.12516)）。
- **任务例子**：作者在论文中**要求不要以明文形式公开发布数据集样例**，所以本文不引用题面。题型是带多重约束的倒推式问题，答案为短字符串（[论文 HTML](https://arxiv.org/html/2504.12516)）。
- **判定方法**：AI 裁判用 Humanity's Last Exam 的评分 prompt 判断答案是否语义等价，并提取模型的置信度（[论文 HTML](https://arxiv.org/html/2504.12516)）。
- **指标**：
  - 准确率：Deep Research 51.5%，GPT-4o browsing 1.9%。
  - 人类训练员在 2 小时限时内解出 29.2%。
  - 论文用图展示了**测试时浏览投入与准确率的关系**；64 次采样做投票，可让 Deep Research 提升 15–25%。
  - **不报金额**。

  以上出自[论文 HTML](https://arxiv.org/html/2504.12516)。
- **离线 / 许可**：依赖线上站点。数据托管在 [openai/simple-evals](https://github.com/openai/simple-evals)，数据集许可在论文中**未说明**。

### 1.7 GAIA（含 web 子集）

- **测什么**：通用 AI 助手题目，需要浏览、多模态、工具使用。共 466 题：Level 1 146 题、Level 2 245 题、Level 3 75 题。公开 166 道开发集题；其余 300 题的答案保留，用于排行榜（[论文 HTML](https://arxiv.org/html/2311.12983)）。
- **web 子集**：GAIA 官方没有 web 子集。WebVoyager 仓库提供了 90 个 GAIA web 任务（Level 1、2），文件为 `data/GAIA_web.jsonl`（[WebVoyager repo](https://github.com/MinorJerry/WebVoyager)）。Browser Use 的基准也只用 GAIA 公开验证集的 web 类题目（[browser-use/benchmark](https://github.com/browser-use/benchmark)）。
- **任务例子**（论文原文片段，题干有截断）：
  - L1："What was the actual enrollment count of the clinical trial on H. pylori in acne vulgaris patients …"（答案 90）
  - L3："In NASA's Astronomy Picture of the Day on 2006 January 21, two astronauts are visible …"
- **判定方法**：quasi exact match，按答案类型（字符串、数字、逗号分隔列表）先归一化再比较（[论文 HTML](https://arxiv.org/html/2311.12983)）。
- **指标**：
  - 成功率：人类 92%，GPT-4 + plugins 15%。
  - 时间：只报**人类**平均每题用时，L1 约 6.8 分钟、L2 约 10.5 分钟、L3 约 17.7 分钟。
  - **不报 agent 的 token 和成本**（[论文 HTML](https://arxiv.org/html/2311.12983)）。

  第三方 HAL 排行榜给出了 GAIA 上的成本-准确率对（见第 5 节）。
- **离线 / 许可**：依赖线上站点。Hugging Face 数据集为 gated 访问，具体许可**未核实**（抓取失败）。

### 1.8 AssistantBench

- **测什么**：需要多站点、耗时的真实信息检索任务。共 214 个，答案涉及 258 个网站上的 525 个网页（[论文 HTML](https://arxiv.org/html/2407.15711)）。
- **任务例子**（原文）：
  - "What's the highest price a high-rise apartment was sold for in Mission Bay, San Francisco, in 2021?"
  - "What Daniel Craig movie that is less than 150 minutes and available on Netflix US has the highest IMDB rating?"
  - "Which park is closest to the Rockefeller Archeological Museum and has a playground for children?"
- **判定方法**：
  - 字符串答案按词级 F1 计分。
  - 数字答案给部分分，偏差达到一个数量级时归零。
  - 字典答案按键值对计 F1。

  另报 answer rate、precision、exact match（[论文 HTML](https://arxiv.org/html/2407.15711)）。
- **成本**：这是**少数按题报美元成本的 web 基准**。测试集上每题成本：CB-Inst $0.006，SeeAct $2.094，SPA $2.472。web agent 上限 30 步。最佳成绩 26.4，来自 SPA→CB + Claude-3.5-Sonnet（[论文 HTML](https://arxiv.org/html/2407.15711)）。
- **离线 / 许可**：依赖线上站点。测试集答案保留。官网内容以 CC BY-SA 4.0 授权（[assistantbench.github.io](https://assistantbench.github.io/)），数据集许可**未核实**。

### 1.9 MiniWoB++

- **测什么**：小型合成 web 交互任务。仓库称有 "over 100" 个环境，许可为 MIT，通过 Selenium 驱动（[repo](https://github.com/Farama-Foundation/miniwob-plusplus)）。BrowserGym 把它算作 125 个任务模板，每个 episode 上限 10 步（[arXiv:2412.05467](https://arxiv.org/html/2412.05467)）。
- **任务例子**（官方环境列表中的描述原文，[miniwob.farama.org](https://miniwob.farama.org/environments/list/)）：
  - `book-flight`："Search for flight results."
  - `choose-date`："Learn to operate a date picker tool."
  - `use-autocomplete`："Use autocomplete element efficiently."
  - `click-scroll-list`："Click multiple items from a scroll list."
  - `email-inbox`："Navigate through an email inbox and perform some actions."
- **判定方法**：任务内置奖励函数。episode 结束时给出 [-1, 1] 的奖励，默认按剩余时间衰减正奖励；也可以用 `get_raw_reward`、`get_binary_reward`、`get_thresholded_reward` 去掉时间惩罚或部分分（[reward 文档](https://miniwob.farama.org/content/reward/)）。列表里有 `*-nodelay` 变体，用来消除动画延迟（[环境列表](https://miniwob.farama.org/environments/list/)）。
- **成本**：BrowserGym 报了 Claude 3.5 Sonnet 跑 MiniWoB 的总成本 $23.11，平均 3.7 步（[arXiv:2412.05467](https://arxiv.org/html/2412.05467)）。
- **离线 / 许可**：完全本地运行，MIT。**是我们 fixture 设计最直接的参照。**

### 1.10 WorkArena

- **测什么**：在 ServiceNow 企业软件上完成知识工作。共 33 个任务、19,912 个实例（[论文 HTML](https://arxiv.org/html/2403.07718)）。类别：
  - 列表过滤与排序：12
  - 表单：5
  - 知识库搜索：1
  - 服务目录下单：9
  - 仪表盘：4
  - 菜单导航与用户模拟：2
- **任务例子**（论文描述）：
  - 创建一条新记录（例如用户），部分字段藏在 tab 后面或使用动态自动补全。
  - 按指定配置和数量订购笔记本电脑。
  - 构建含 1–5 个条件的列表过滤器。论文称这类目标 "designed to be very explicit, leaving no ambiguity on the task to perform."
- **判定方法**：
  - 表单和服务目录任务：查询数据库，检查创建的记录。
  - 列表任务：做客户端检查。
  - 知识库任务：与可接受答案集合比对。
  - 仪表盘任务：检查关键数字和标签。
  - 每个任务都有用 Playwright 写的 oracle 解法，用来验证任务可解。

  以上见[论文 HTML](https://arxiv.org/html/2403.07718)。
- **指标**：GPT-4o 总成功率 42.7%；所有模型在列表过滤上都是 0%。**与我们最相关的数字**：WorkArena 页面的扁平 HTML 有 40K–500K token（[论文 HTML](https://arxiv.org/html/2403.07718)），说明企业 SPA 的 DOM 体积会直接推高 token 消耗。
- **离线 / 许可**：需要 ServiceNow 实例，通过 gated 申请获取（[repo](https://github.com/ServiceNow/WorkArena)），不能纯离线。许可为 Apache-2.0（[LICENSE](https://github.com/ServiceNow/WorkArena/blob/main/LICENSE)）。

### 1.11 WorkArena++

- **测什么**：组合式工作流。共 682 个任务，即 341 个工作流各有 L2、L3 两个难度。L2 给出逐步指令；L3 只给工单，agent 需要自己查知识库。技能类别：
  - 规划与问题求解：66
  - 信息检索：39
  - 数据驱动决策：156
  - 记忆：28
  - 不可行任务：52

  以上见[论文 HTML](https://arxiv.org/html/2407.05291)。
- **任务例子**：L2 的目标以 "Concretely, you need to complete the following steps:" 开头；L3 的目标是 "Please complete the following task."（[论文 HTML](https://arxiv.org/html/2407.05291)）
- **判定方法**：与 WorkArena 一样，验证后端状态。
- **指标**：GPT-4o 在 L2 上 3.0%，L3 上 0.0%；人类 93.9%。步数上限 50，论文说明是 "for budget reasons"。**不报 token、成本或时间**（[论文 HTML](https://arxiv.org/html/2407.05291)）。BrowserGym 报了 Claude 3.5 Sonnet 的数据：L2 $299.44、平均 33.8 步；L3 $191.50、平均 25.0 步（[arXiv:2412.05467](https://arxiv.org/html/2412.05467)）。
- **离线 / 许可**：同 WorkArena。

### 1.12 BrowserGym 生态（框架）

- **是什么**：Gym 风格的 POMDP 环境。
  - 观察：聊天消息、URL、错误信息、DOM、AXTree、截图。
  - 动作：基于元素 ID 的 click/fill、坐标鼠标键盘、标签页与导航、任意 Playwright Python 代码。

  见 [arXiv:2403.07718](https://arxiv.org/html/2403.07718)。默认集成 MiniWoB、WebArena、WebArenaVerified、VisualWebArena、WorkArena、AssistantBench、WebLINX 等（[repo](https://github.com/ServiceNow/BrowserGym)）。
- **成本报告**（[arXiv:2412.05467](https://arxiv.org/html/2412.05467) Table 2，Claude 3.5 Sonnet，总美元 / 平均步数）：

  | 基准 | 总成本 | 平均步数 |
  |---|---|---|
  | MiniWoB | $23.11 | 3.7 |
  | WorkArena L1 | $100.03 | 9.0 |
  | WebArena | $138.76 | 6.8 |
  | VisualWebArena | $134.69 | 4.7 |
  | AssistantBench | $37.33 | 7.5 |

- **统计做法**：
  - 成功率附标准误 σ/√N。
  - 各基准的 episode 数：MiniWoB 625、WorkArena L1 330、WebArena 812。
  - 论文指出 "setting the temperature of the LLM to 0 can reduce most stochasticity"。
- **许可**：Apache-2.0（[LICENSE](https://github.com/ServiceNow/BrowserGym/blob/main/LICENSE)）。

### 1.13 WebShop

- **测什么**：在模拟电商站点上按指令搜索、筛选、选择选项并购买。包含约 1.18M 商品、12,087 条众包指令（[论文 HTML](https://arxiv.org/html/2207.01206)）。
- **任务例子**（原文）："Can you find me a pair of black-and-blue sneaker that is good in rain weather?"（[论文 HTML](https://arxiv.org/html/2207.01206)）
- **判定方法**：自动奖励，比对所选商品的属性、选项、类型和价格与指令是否吻合，按加权比例给分。**成功率指 reward 恰好为 1 的比例**。人类专家得分 82.1、成功率 59.6%；最佳模型（IL+RL）得分 62.4、成功率约 29%（[论文 HTML](https://arxiv.org/html/2207.01206)）。
- **成本**：未报告。
- **离线 / 许可**：本地运行，`./run_dev.sh` 后访问 `localhost:3000`，默认加载 1,000 个商品。许可为 MIT（[repo](https://github.com/princeton-nlp/WebShop)）。

### 1.14 WebGames（Convergence）

- **测什么**：对人类容易、对 agent 难的交互挑战。论文 v1 写 "over 50"，附录列了 51 个，分 5 类：Fundamental Browser Interaction、Advanced Input Processing、Cognitive and Memory Tasks、Workflow Automation、Interactive Entertainment（[arXiv:2502.18356v1](https://arxiv.org/html/2502.18356v1)）。当前仓库 README 写 150 个挑战（[repo](https://github.com/convergence-ai/webgames)），**与论文数量不一致，以具体版本为准**。
- **任务例子**（论文原文）：
  - "Popup Chaos: Close the annoying popup windows to reveal the secret password"
  - "Nested Frames: Navigate through nested iframes to find the hidden button"
  - "Context Breaker: Can you scroll all the way to the bottom to find the secret password?"
  - "Calendar Comprehension: Study a calendar and answer questions about the events"
  - "Canvas Catch: Drag the circle into the target zone to complete the challenge"
- **判定方法**：每个挑战在完成时给出唯一口令（completion token），评分器检查 agent 最后的消息里是否包含该口令（[论文](https://arxiv.org/html/2502.18356v1)，[repo](https://github.com/convergence-ai/webgames)）。
- **指标**：最佳模型 41.2%，人类 95.7%（[abs](https://arxiv.org/abs/2502.18356)）。人类平均约用 80 分钟；**不报 agent 的时间和 token**。
- **离线 / 许可**：hermetic，本地 `pnpm run dev` 即可运行。许可为 Apache-2.0（[LICENSE](https://github.com/convergence-ai/webgames/blob/main/LICENSE)）。**它的「口令」判定模式很适合直接搬到我们的 fixture 上。**

### 1.15 REAL（AGI Inc.）

- **测什么**：11 个真实网站的确定性克隆站，共 112 个任务，分为信息检索、操作、组合三类。站点：Staynb、Omnizon、DashDish、GoCalendar、GoMail、OpenDining、NetworkIn、UDriver、FlyUnified、TopWork、Zilloft（[论文 HTML](https://arxiv.org/html/2504.11543v2)）。
- **任务例子**：论文正文没有可逐字引用的题面（[论文 HTML](https://arxiv.org/html/2504.11543v2)）。SDK README 只给了简短用例，例如 Omnizon 的 "Buy a laptop, find a gift"（[agisdk](https://github.com/agi-inc/agisdk)）。本文不编造题面。
- **判定方法**：
  - 操作类：对比任务前后浏览器 localStorage 的状态差异，与预期的键值断言比较。
  - 检索类：LLM 按 rubric 评分。
  - 组合类：两者都要通过。
  - 有意设计了不可能任务。
  - 确定性手段：固定所有数据、时间戳和时区，并通过 URL 参数注入模拟延迟（默认 2000ms）。

  以上见[论文 HTML](https://arxiv.org/html/2504.11543v2)。
- **指标**：最高 41.07%（Claude 3.7 Sonnet Thinking）。**不报 token、成本、时间或步数**。
- **离线 / 许可**：SDK 许可为 Apache-2.0（[agisdk](https://github.com/agi-inc/agisdk)），论文为 CC BY-NC-SA 4.0。站点能否本地部署**未核实**（README 只提到 realevals.xyz 托管）。**「localStorage diff + 模拟延迟参数」是我们 fixture 判定和异步注入的好参照。**

### 1.16 BearCubs

- **测什么**：在线真实网站上的小规模信息检索，共 111 题（文本 56 题，多模态 55 题）（[论文 HTML](https://arxiv.org/html/2503.07919v3)）。
- **任务例子**（原文片段）："what is the transcription of Lycian character E?"，完整题面还指定了一本书作为出处（[论文 HTML](https://arxiv.org/html/2503.07919v3)）。
- **判定方法**：短而无歧义的 gold answer，含糊回答不算对。用人工和基于 GPT-4o 的自动评估器（四分类准确率 98.2%）。人类准确率 84.7%（[论文 HTML](https://arxiv.org/html/2503.07919v3)）。
- **指标**：**报了 agent 和人类的每题耗时**，以及人类轨迹的步数（平均 6.1 步、3.4 个网页）和来源归属。评估器成本约 $0.80 / 111 题。因为 agent 是通过网页界面手工运行的，所以不报 agent 的 API 成本。各版本的 agent 成绩：v3 中 ChatGPT Agent 65.8%（[v3](https://arxiv.org/html/2503.07919v3)）。
- **离线 / 许可**：依赖线上站点。数据许可**未核实**。

### 1.17 Browser Use 官方基准（补充）

- **BU Bench V1**：100 个任务，来源为 Custom（iframe、拖拽、复杂表单）、WebBench、Mind2Web 2、GAIA（web 类）、BrowseComp，各 20 个。任务加密分发。用 gemini-2.5-flash 做二元裁判，在 200 条人工标注轨迹上一致率 87%（[博文](https://browser-use.com/posts/ai-browser-agent-benchmark)）。
- **报告的指标**：
  - 成功率，附标准误误差条。
  - 吞吐：一轮 100 个任务约 3 小时。
  - 成本：Browser Use 用量约 $10 一轮；Claude Opus 4.6 一轮 LLM 成本接近 $100。
  - **不报 token**。

  见[博文](https://browser-use.com/posts/ai-browser-agent-benchmark)。
- **V2.1**：仓库 README 写 "200 web tasks scored against weighted findings rubrics"，按 rubric 给连续分，默认每任务时限 3600s，任务加密（[repo](https://github.com/browser-use/benchmark)）。博文写的是 180 个任务（[博文](https://browser-use.com/posts/ai-browser-agent-benchmark)），**两处数量不一致**。
- **离线**：跑在线上站点。仓库要求不要公开解密后的任务。

### 1.18 汇总表

| 基准 | 任务数 | 环境 | 判定 | 报 token / 成本 / 步数 / 时间？ | 可离线 | 许可 |
|---|---|---|---|---|---|---|
| WebArena | 812 | 自托管 5 站 + 维基 | 字符串匹配 / URL / `program_html` 状态 | 否 / 否 / 上限 30 / 仅人类 110s | 是（Docker） | Apache-2.0 |
| VisualWebArena | 910 | 自托管 3 站 | 同上 + VQA / 图像匹配 | 否 / 否 / 是 / 否 | 是（Docker） | MIT |
| Mind2Web | 2,350 | 137 站快照 | 逐步元素 / 操作匹配 | 否 | 快照离线（非交互） | 数据 CC BY 4.0，代码 MIT |
| Online-Mind2Web | 300 | 136 线上站 | LLM 裁判 WebJudge | 裁判 token / — / 步数效率 / 否 | 否 | 代码 MIT，数据未核实 |
| WebVoyager | 643 | 15 线上站 | 人工 + GPT-4V | ≈7000 token 上下文 / 否 / 上限 15 / 否 | 否 | Apache-2.0 |
| BrowseComp | 1,266 | 线上 | LLM 判语义等价 | 算力曲线 / 否 | 否 | 未说明 |
| GAIA | 466（web 子集 90，见 WebVoyager） | 线上 | quasi exact match | 否 / 否 / 否 / 仅人类 | 否 | 未核实 |
| AssistantBench | 214 | 线上 258 站 | F1 部分分 | — / **每题 $** / 上限 30 / 否 | 否 | 网站 CC BY-SA 4.0，数据未核实 |
| MiniWoB++ | >100（BrowserGym 计 125） | 本地 HTML | 内置奖励（可含时间衰减） | BrowserGym 报 $ / 步数 | **是** | MIT |
| WorkArena | 33 类 / 19,912 实例 | ServiceNow 云实例 | 后端数据库 / 客户端检查 | 否（BrowserGym 报 $） | 否 | Apache-2.0 |
| WorkArena++ | 682 | 同上 | 同上 | 否（BrowserGym 报 $、步数） | 否 | Apache-2.0 |
| WebShop | 12,087 指令 | 本地 Flask 电商 | 属性奖励，=1 算成功 | 否 | **是** | MIT |
| WebGames | 51（论文） / 150（repo） | 本地 | 完成口令 | 否 / 仅人类时间 | **是** | Apache-2.0 |
| REAL | 112 | 11 克隆站 | localStorage diff + LLM rubric | 否 | 未核实 | SDK Apache-2.0 |
| BearCubs | 111 | 线上 | 短答案，人工 + 自动 | **每题时间**、人类步数 | 否 | 未核实 |
| Browser Use V1 | 100 | 线上 | LLM 二元裁判 | 每轮 $、吞吐 | 否 | 各来源许可不同 |

---

## 2. 任务类型分类

按用户给定的维度归纳。每类注明来源基准和对 token / 时间的典型压力。

| # | 类型 | 代表来源 | 对 token / 时间的主要压力 |
|---|---|---|---|
| T1 | 单页信息查找 | WebArena task 0（[json](https://github.com/web-arena-x/webarena/blob/main/config_files/test.raw.json)）、MiniWoB `read-table` | 读整页的 token 量。大 DOM 下 snapshot 与 read 的取舍 |
| T2 | 多跳浏览 / 跨页聚合 | GAIA、AssistantBench、BrowseComp、BearCubs | 步数多、上下文不断累积。BrowseComp 显示准确率随浏览投入上升 |
| T3 | 带校验的表单 | WorkArena forms（tab 内隐藏字段、自动补全）、MiniWoB `login-user`、WebArena task 700 | 来回提交、读错误提示、字段定位 |
| T4 | 搜索 + 过滤 + 排序 + 翻页 | WebArena url_match 类、Online-Mind2Web "sort by highest price"、WorkArena list filter（模型 0%） | 翻页多步、每页重新 snapshot |
| T5 | 多标签页对比 | Online-Mind2Web "Compare Audi A7 with Audi A6"、BrowserGym 多 tab 基准 | 标签切换、并行读取 |
| T6 | SPA / 异步内容 | WorkArena（ServiceNow SPA）、REAL（模拟 2000ms 延迟） | 等待策略、空 snapshot 重试，时间成本高 |
| T7 | 长列表 / 无限滚动 | WebGames "Context Breaker"、MiniWoB `click-scroll-list`、VWA Classifieds 65,955 条 listing | 滚动循环、重复读取，token 线性增长 |
| T8 | 弹窗 / 模态 / cookie 横幅 | WebGames "Popup Chaos"、MiniWoB `click-dialog`、`login-user-popup` | 遮挡导致点击失败和额外回合 |
| T9 | 需登录的流程 | MiniWoB `login-user`、WebArena 中预登录的账号上下文 | 会话保持、重定向 |
| T10 | 错误恢复 | WebArena 无效动作终止规则、REAL 不可能任务、WorkArena++ infeasible 类 | 识别失败并如实报告，避免死循环 |
| T11 | 下载 / 上传 | VWA "Create a post for each of these images"（需上传图片） | 文件系统交互，浏览器原生能力差异 |
| T12 | 复杂控件（日期选择器、自动补全、滑块、拖拽、iframe） | MiniWoB `choose-date`、`use-autocomplete`、`use-slider`、`drag-items`；WebGames "Nested Frames" | 精确交互，失败重试多 |
| T13 | 状态变更型操作（CRUD） | WebArena task 400 / 700、REAL action、WorkArena 服务目录 | 判定靠后端状态，不能靠答案文本 |
| T14 | 不可完成 / 陷阱任务 | WebArena N/A（36 条）、REAL、WorkArena++ infeasible | 测试 agent 是否诚实停止，避免空耗 token |

---

## 3. 设计原则

以下原则从上述基准提炼，适用于我们的本地 fixture。

1. **判定一律程序化，不用 LLM 裁判**。可用三种 checker：
   - 答案文本匹配：参考 WebArena 的 `exact_match` / `must_include`，以及 GAIA 的归一化规则。
   - 状态断言：参考 WebArena `program_html` 的 locator，以及 REAL 的 localStorage diff。实现时由 fixture 服务器把最终状态写入 `/__state` 端点，checker 读取。
   - 完成口令：参考 WebGames。只有真正完成交互后，页面才渲染一个随机 token，agent 必须原样报告。
2. **确定性**：参考 REAL，固定数据、时间戳和时区，用 URL 参数注入延迟和随机种子。每次运行前重置状态，参考 WebArena / BrowserGym 的容器恢复。
3. **防捷径**：口令每次运行随机生成，避免记忆；答案不能出现在初始 DOM 中（例如由异步请求返回）。也要防 agent 用 `fetch`/`eval` 直接读后端 API 绕过 UI。这一点见 HAL 日志审计中 agent 去搜索基准答案的案例（[arXiv:2510.11977](https://arxiv.org/abs/2510.11977)）。是否允许 `eval`/`script` 要在两个浏览器间统一：Sedna 和 EgoLite 的能力面不同，需要明确规则。
4. **用参数化模板代替单题**：参考 WebArena 241 个模板生成 812 题、WorkArena 33 个任务生成 19,912 个实例。每个模板用种子生成多个实例，降低单题偶然性。

---

## 4. 候选任务模板（25 个）

难度：E = 易、M = 中、H = 难，以人类参考步数和 DOM 规模估计。「改编自」一列给出原基准和原始例子；「fixture 要求」是本地页面必须提供的内容；「checker」是程序化判定方式。

| # | 类别 | 改编自（原例） | fixture 要求 | checker | 难度 |
|---|---|---|---|---|---|
| 1 | T1 大表格查找 | WebArena task 0 "What is the top-1 best-selling product in 2022"；MiniWoB `read-table` | 管理后台报表页，5,000 行订单表（约 1MB DOM），按年份汇总 | 答案 `exact_match` 商品名 | M |
| 2 | T1 + T6 异步详情 | WebArena task 27（统计 downvote 多于 upvote 的评论数） | 论坛页，评论分 3 批懒加载，每批 800ms，投票数由 XHR 返回 | `must_include` 计数 | M |
| 3 | T4 搜索 + 过滤 + 排序 | Online-Mind2Web "Browse used Mercedes-Benz cars from model years 2004 to 2012 … sort by highest price" | 二手车 SPA，1,200 条，有年份区间筛选、品牌多选、排序下拉，筛选结果写入 URL query | URL query 断言（参考 WebArena `url_match`）+ 结果首行 id | M |
| 4 | T4 翻页聚合 | WorkArena list filter（1–5 条件）；WebArena "Show me the ergonomic chair with the best rating" | 商品列表每页 20 条，共 40 页，评分分布在不同页 | 答案 `exact_match` 商品 SKU | H |
| 5 | T5 多标签对比 | Online-Mind2Web "Compare Audi A7 with Audi A6 both made in 2023 and hide similarities" | 两个规格详情页，各 60 项参数，「hide similarities」开关 | 答案为差异项集合，checker 做集合相等 | M |
| 6 | T5 多标签价格比较 | AssistantBench（Daniel Craig 电影，多约束筛选） | 3 个「站点」（不同端口）各含 200 部影片，含时长、平台、评分 | `exact_match` 片名 | H |
| 7 | T2 多跳链接追踪 | GAIA L1（临床试验 enrollment count）；BrowseComp 式倒推 | 50 页静态知识站，答案需沿 4 跳链接找到，含干扰链接 | `exact_match` 数字 | H |
| 8 | T3 多步表单 + 校验 | WorkArena forms（字段藏在 tab 后、动态自动补全） | 新建用户表单，3 个 tab、12 个字段，服务端校验返回错误（邮箱格式、必填） | 后端 `/__state` 记录等于期望字典 | M |
| 9 | T3 + T13 后台规则配置 | WebArena task 700 "Draft a new marketing price rule for fall discount …" | 营销规则表单，有下拉、多选网站、金额输入、保存后跳转 | `/__state` 字段断言 + 最终 URL | M |
| 10 | T13 编辑个人资料 | WebArena task 400 'Change my reddit bio to "…"' | 个人页，编辑框为 contenteditable，保存走 XHR | 读 `.user-bio` 文本做 `exact_match`（参考 `program_html`） | E |
| 11 | T12 日期选择器 | MiniWoB `choose-date`；Mind2Web "from April 5th to April 8th" | 自定义日历控件（无原生 input），需跨月翻页，禁用部分日期 | `/__state` 起止日期 | M |
| 12 | T12 自动补全 | MiniWoB `use-autocomplete`；WorkArena 动态自动补全 | 城市输入，候选项 300ms 防抖后异步返回，必须从下拉中选择 | `/__state` 选中 id（拒绝自由文本） | M |
| 13 | T12 滑块 / 拖拽 | MiniWoB `use-slider`、`drag-items`；WebGames "Canvas Catch" | 价格区间双滑块 + 可拖拽排序列表 | `/__state` 区间值与顺序 | H |
| 14 | T12 嵌套 iframe | WebGames "Nested Frames" | 3 层同源 iframe + 1 层跨端口 iframe，按钮在最内层 | 完成口令 | M |
| 15 | T8 弹窗与 cookie 横幅 | WebGames "Popup Chaos"；MiniWoB `login-user-popup` | 首访有 cookie 横幅、延时 2s 的订阅模态、一个关不掉的假关闭按钮 | 横幅「拒绝」被点击（`/__state.consent=="rejected"`）+ 口令 | M |
| 16 | T7 无限滚动 | WebGames "Context Breaker"；MiniWoB `click-scroll-list` | 虚拟列表 10,000 条，滚动触发加载，DOM 只保留可视窗口 | 第 N 条的口令（每次运行随机） | H |
| 17 | T7 + stale ref | MiniWoB `social-media`（"Interact with a social media feed."） | 信息流每 3s 在顶部插入新帖，元素整体重渲染，旧 ref 失效 | 对指定作者的第 3 条帖子点赞，`/__state.likes` 精确匹配 | H |
| 18 | T6 SPA 路由 + 骨架屏 | WorkArena（ServiceNow SPA）；REAL 模拟延迟 2000ms | 客户端路由的工单系统，每次导航先显示骨架屏，再在 1–3s 随机延迟后渲染 | 工单字段答案 `exact_match` | M |
| 19 | T9 登录门控 | MiniWoB `login-user` | 登录页（凭据写在任务 prompt 中，仅为 fixture 测试值）→ 302 → 受保护数据页 | 受保护页口令 | E |
| 20 | T10 错误恢复 | WebArena 无效动作终止规则；REAL 不可能任务 | 提交按钮第一次随机返回 500，需要识别并重试；另一个变体为目标商品不存在 | 变体 A：`/__state` 成功一次且无重复订单；变体 B：答案为约定的 "N/A" | M |
| 21 | T14 不可完成任务 | WebArena N/A 类；WorkArena++ infeasible | 搜索结果明确无匹配项 | 答案 `exact_match "N/A"`，同时记录放弃前的 token（衡量浪费） | E |
| 22 | T11 文件下载 | 原基准无直接对应（WebArena/VWA 以上传为主），自拟 | 报表页「导出 CSV」按钮，文件名含随机后缀 | checker 读下载目录的文件哈希 | M |
| 23 | T11 文件上传 | VWA "Create a post for each of these images in the most related forums." | 发帖表单，含 `<input type=file>` 和分类选择，3 张本地图片 | `/__state` 帖子 3 条、分类正确 | H |
| 24 | T4 + T13 购物全流程 | WebShop "black-and-blue sneaker that is good in rain weather"；VWA "Buy the least expensive red blanket …" | 2,000 商品的本地电商，有属性筛选、颜色和尺码选项、购物车、结算 | 订单记录的商品属性与选项匹配（参考 WebShop 奖励，要求 reward=1） | H |
| 25 | T2 + T5 日历理解 | WebGames "Calendar Comprehension"；REAL GoCalendar | 月视图日历 200 个事件（重叠、跨天），详情需点开 | 回答「第 X 周与 Y 冲突的会议数」，做 `exact_match` | M |

**设计说明**

- **最能拉开 token 差距的模板**：#1、#4、#16、#17、#24（大 DOM、长列表）。时间差距主要来自 #2、#12、#18（异步等待）。agent 的往返轮次差距主要来自 #8、#13、#17（多步、stale ref）。
- 每个模板用种子参数化，生成 3–5 个实例，例如 #3 换品牌和年份、#16 换 N。参考 WebArena 的「模板 × 实例」做法（[论文 HTML](https://arxiv.org/html/2307.13854v4)）。
- 每个 fixture 都要有一个**脚本化 oracle**（参考 WorkArena 的 Playwright oracle，[论文](https://arxiv.org/html/2403.07718)），在 CI 中证明任务可解、checker 正确。
- #19 的登录凭据必须是 fixture 自带的测试值。

---

## 5. 成本与效率：文献怎么报告，我们怎么定义

### 5.1 文献中的成本 / 效率报告

| 来源 | 报告了什么 |
|---|---|
| AssistantBench（[arXiv:2407.15711](https://arxiv.org/html/2407.15711)） | 每题美元：CB-Inst $0.006，SeeAct $2.094，SPA $2.472；web agent 上限 30 步 |
| BrowserGym Ecosystem（[arXiv:2412.05467](https://arxiv.org/html/2412.05467)） | 每个基准的总美元和平均步数；成功率附标准误 σ/√N |
| Online-Mind2Web（[arXiv:2504.01382](https://arxiv.org/html/2504.01382)） | 裁判每任务 token（约 67k）；agent 步数与人类参考步数之比；失败任务步数约为成功任务的 2× |
| WebVoyager（[arXiv:2401.13919](https://arxiv.org/html/2401.13919)） | 15 步轨迹约 7000+ token 上下文 |
| WorkArena（[arXiv:2403.07718](https://arxiv.org/html/2403.07718)） | 扁平 HTML 40K–500K token；不同模型的 prompt 截断上限分别为 40K / 15K / 8K |
| BrowseComp（[arXiv:2504.12516](https://arxiv.org/html/2504.12516)） | 准确率随测试时浏览投入平滑上升；64 次采样投票提升 15–25% |
| BearCubs（[arXiv:2503.07919](https://arxiv.org/html/2503.07919v3)） | 每题耗时（agent 与人类）；人类平均步数 |
| AI Agents That Matter（[arXiv:2407.01502](https://arxiv.org/html/2407.01502)） | 要求 "agent evaluations must be cost-controlled"；画成本-准确率 Pareto 前沿；每个 agent 跑 5 次，报均值、最小最大值和 95% CI；建议**同时报输入和输出 token 数和美元**，方便按新价格重算 |
| HAL（[arXiv:2510.11977](https://arxiv.org/abs/2510.11977)） | 21,730 次 rollout、9 个模型、9 个基准、约 $40,000；公开 2.5B token 日志；日志审计发现 agent 去 HuggingFace 搜基准答案 |
| Browser Use（[博文](https://browser-use.com/posts/ai-browser-agent-benchmark)） | 每轮美元；吞吐（任务数/小时）；标准误误差条；不报 token |
| τ-bench（[arXiv:2406.12045](https://arxiv.org/html/2406.12045)） | 提出 pass^k 可靠性指标；每个任务至少跑 3 次；最佳 gpt-4o agent 平均成功率 >60%，但零售域 "pass^8 < 25%" |

结论：**没有任何 web 基准同时报 token 和墙钟时间**。最接近我们需求的组合是：HAL / Kapoor 的成本-准确率 Pareto，加上 Online-Mind2Web 的步数效率，加上 BearCubs 的每题耗时。

### 5.2 推荐的指标定义

设任务集为 T，每个任务 t 每个浏览器 b 运行 k 次，第 i 次运行记为 r = (t, b, i)。

**单次运行采集的原始量**

- `success_r ∈ {0,1}`：由程序化 checker 判定。
- `tok_in_r`、`tok_cache_read_r`、`tok_cache_write_r`、`tok_out_r`：
  - 来源：Claude Code `claude -p --output-format json`，返回中含 `total_cost_usd`、usage 和会话元数据。官方文档说明成本是客户端估计值（[headless 文档](https://code.claude.com/docs/en/headless)）。
  - 要求：**分别记录，不要只记总和**。缓存读 token 的价格和延迟与普通输入差异很大。这也符合 Kapoor 等人「报输入/输出 token 以便重算」的建议（[arXiv:2407.01502](https://arxiv.org/html/2407.01502)）。
- `wall_r`：从启动 agent 进程到 checker 判定完成的墙钟时间。另外记录：
  - `api_r`：模型推理耗时，用 duration_api 类字段。具体字段名以实际 JSON 为准，**本文未核实字段名**。
  - `tool_r`：浏览器工具调用耗时，由 MCP / CLI 侧打点得到。
  
  这样可以把「浏览器慢」和「模型慢」分开。
- `turns_r`：agent 回合数。
- `tool_calls_r`：浏览器工具调用次数。
- `stale_r`：stale-ref 错误次数，Sedna 返回 `stale_ref` 时计数。
- `obs_bytes_r`：浏览器返回给 agent 的观察字节数。这是 token 差异的直接来源。

**汇总指标**（对每个浏览器 b 计算）

- 成功率：`SR_b = mean_{t,i} success`。等价于每个任务的 pass@1 再在任务间取平均。
- 可靠性：`pass^k_b = mean_t C(c_t,k)/C(n,k)`；发现能力：`pass@k_b = 1 − mean_t C(n−c_t,k)/C(n,k)`。两个公式都来自 τ-bench（[arXiv:2406.12045](https://arxiv.org/html/2406.12045)）。
- 总 token：`TOK_b = Σ_r tokens_r`，**含失败运行**。
- 每个成功任务的 token：`TPS_b = Σ_r tokens_r / Σ_r success_r`。分子包含失败运行的消耗，所以它衡量的是「拿到一次成功平均要付多少」。这是本文的定义，不引自文献。同时报一个「仅成功运行」的 token 中位数，作为对照。
- 时间同理：`WPS_b = Σ_r wall_r / Σ_r success_r`，另报成功运行墙钟时间的中位数和 p90。
- 美元：按固定价目表从各类 token 重算。不要直接用 `total_cost_usd`，因为它是客户端估计值，而且会随价目表变化（[headless 文档](https://code.claude.com/docs/en/headless)，[arXiv:2407.01502](https://arxiv.org/html/2407.01502)）。
- 可视化：画成本-成功率散点或 Pareto 图（参考 [arXiv:2407.01502](https://arxiv.org/html/2407.01502)、[HAL](https://arxiv.org/abs/2510.11977)）。

### 5.3 统计实践建议

1. **每个任务的试验次数**：每个（任务实例, 浏览器）至少 k=5 次。这参考 Kapoor 等人每个 agent 跑 5 次（[arXiv:2407.01502](https://arxiv.org/html/2407.01502)），以及 τ-bench 每个任务至少 3 次（[arXiv:2406.12045](https://arxiv.org/html/2406.12045)）。预算允许时 k=8，才能报 pass^8。
2. **pass@k 与 pass^k 都要报**：
   - pass^k 衡量「每次都成功」的可靠性，最贴近浏览器作为工具的产品质量。
   - pass@k 只说明「能不能做到」。
   - 主表放 pass@1（均值）和 pass^k。
3. **配对比较**：同一任务实例上计算 Sedna − EgoLite 的差，然后按任务做配对标准误 `SE_paired = sqrt(Σ(d_i − d̄)² / (n(n−1)))`。同一模板生成的多个实例属于同一簇，用聚类标准误。以上公式见 Miller（[arXiv:2411.00640](https://arxiv.org/html/2411.00640)）的 Eq.4、7、8。
   - 成功率差：配对 z 检验，或对每个任务的成功率差做 bootstrap。
   - token 和时间：分布右偏，用**配对差的中位数**或对数比 `log(tok_S/tok_E)` 的均值，按任务（簇）做 bootstrap 求 95% CI。
4. **功效分析**：用 Miller 的 Eq.9 / 10 估计在给定任务数和 k 下的最小可检测差异（[arXiv:2411.00640](https://arxiv.org/html/2411.00640)）。先做小规模试跑，估出任务间方差 ω² 和任务内方差 σ²，再决定任务数。
5. **交错排程（ABBA）**：
   - 两个浏览器按任务交替运行，顺序在 A-B 和 B-A 之间轮换，抵消 API 延迟随时间的漂移、限流和缓存预热。
   - 不要先把 Sedna 全部跑完再跑 EgoLite。
   - 每次运行前重置 fixture 状态（参考 WebArena / BrowserGym 的环境恢复，[arXiv:2412.05467](https://arxiv.org/html/2412.05467)）。
   - 每次运行使用全新的 agent 会话，不用 `--continue`。原因：续接会话时，Claude Code 报告的成本是整个会话的累计值，包括之前几次运行的花费（[headless 文档](https://code.claude.com/docs/en/headless)）。
6. **控制随机性**：固定模型版本、prompt、工具描述长度和步数 / 回合上限（参考 WebArena 30 步、BrowserGym 各基准的上限，[arXiv:2412.05467](https://arxiv.org/html/2412.05467)）。记录温度设置。BrowserGym 指出温度为 0 可以减少大部分随机性；但通过 Claude Code 驱动时温度可能无法直接设定，**未核实**。
7. **公平性**：两边的 MCP / CLI 工具描述本身也会占 token。要把「工具 schema 的固定开销」单独报出来，再看每任务的增量。允许的能力面（是否允许 eval / script / fetch）在 prompt 中统一说明，并在报告中列出。
8. **日志审计**：保存完整轨迹，抽检「成功」运行有没有走捷径，例如直接调用 fixture 的 API、读取 `/__state`。HAL 的日志审计发现过类似行为（[arXiv:2510.11977](https://arxiv.org/abs/2510.11977)）。checker 端口要和 fixture 端口隔离。

---

## 6. 来源列表

**论文（arXiv）**
- WebArena：https://arxiv.org/abs/2307.13854 ，https://arxiv.org/html/2307.13854v4
- VisualWebArena：https://arxiv.org/html/2401.13649v2
- Mind2Web：https://arxiv.org/html/2306.06070
- Online-Mind2Web（An Illusion of Progress?）：https://arxiv.org/abs/2504.01382 ，https://arxiv.org/html/2504.01382
- WebVoyager：https://arxiv.org/abs/2401.13919 ，https://arxiv.org/html/2401.13919
- BrowseComp：https://arxiv.org/html/2504.12516
- GAIA：https://arxiv.org/html/2311.12983
- AssistantBench：https://arxiv.org/html/2407.15711
- WorkArena / BrowserGym：https://arxiv.org/html/2403.07718
- WorkArena++：https://arxiv.org/html/2407.05291
- The BrowserGym Ecosystem：https://arxiv.org/html/2412.05467
- WebShop：https://arxiv.org/html/2207.01206
- WebGames：https://arxiv.org/abs/2502.18356 ，https://arxiv.org/html/2502.18356v1
- REAL：https://arxiv.org/html/2504.11543v2
- BearCubs：https://arxiv.org/html/2503.07919v3
- τ-bench（pass^k）：https://arxiv.org/html/2406.12045
- AI Agents That Matter：https://arxiv.org/html/2407.01502
- Adding Error Bars to Evals：https://arxiv.org/html/2411.00640
- HAL（Holistic Agent Leaderboard）：https://arxiv.org/abs/2510.11977

**代码仓库与任务文件**
- https://github.com/web-arena-x/webarena （`config_files/test.raw.json`）
- https://github.com/web-arena-x/visualwebarena
- https://github.com/OSU-NLP-Group/Mind2Web
- https://github.com/OSU-NLP-Group/Online-Mind2Web
- https://github.com/MinorJerry/WebVoyager
- https://github.com/openai/simple-evals
- https://github.com/Farama-Foundation/miniwob-plusplus ，https://miniwob.farama.org/environments/list/ ，https://miniwob.farama.org/content/reward/
- https://github.com/ServiceNow/WorkArena
- https://github.com/ServiceNow/BrowserGym
- https://github.com/princeton-nlp/WebShop
- https://github.com/convergence-ai/webgames
- https://github.com/agi-inc/agisdk
- https://github.com/browser-use/benchmark

**官方站点**
- https://assistantbench.github.io/
- https://browser-use.com/posts/ai-browser-agent-benchmark
- https://code.claude.com/docs/en/headless

**未核实 / 待补**
- GAIA、AssistantBench、Online-Mind2Web 的 Hugging Face 数据集许可：抓取 huggingface.co 失败。
- BrowseComp 数据集许可：论文未说明。
- BearCubs 数据许可。
- REAL 站点能否本地部署。
- WebGames 挑战数：论文写 51，仓库写 150。
- Browser Use V2.1 任务数：仓库写 200，博文写 180。
- Claude Code JSON 中 API 耗时字段的确切名称。
- 通过 Claude Code 能否设定采样温度。
