---
trigger: always_on
description: "在 Sedna 仓库里改代码、开分支、建 worktree、合并或发版时适用。多个 Agent（Claude、Codex、Gemini）并行开发时都要遵守。"
---

# 分支、worktree 与合并规则

Sedna 采用主干开发：`main` 始终可发布，每项工作在自己的短期分支上完成，做完立刻经 PR 合回 `main`。发版只是在 `main` 上跑预检并打标签，不在发版时集中合并分支。

## 1. 主目录只用来同步

- 主目录（`git worktree list` 的第一行）停在 `main`，只执行 `git pull --ff-only`、跑检查和打标签，不在里面改代码。
- `just hooks` 安装的 `pre-commit` 钩子会拒绝在主目录的 `main` 上提交。只有发版提交可以临时设置 `SEDNA_ALLOW_MAIN_COMMIT=1`。
- 主目录出现未提交改动时，先把它们提交到新分支（`git switch -c <名字>`），再继续其他工作。不要切回 `main` 接着改。

## 2. 一项工作对应一个 worktree、一个分支、一个 PR

- 用 `just wt-new <分支名>` 开工。它先 fetch，再从最新的 `origin/main` 建 worktree，并链接 `vendor/zed`；主目录不干净时会直接拒绝。
- 开工前写清这项工作会改哪些文件。`app/src/browser.rs`、`app/src/settings.rs`、`app/src/style.rs`、`crates/orbit-agent/src/script/sdk.js` 等热点文件，同一时间只交给一个分支修改。
- 分支最多保留两天。开 PR 前先 `git rebase origin/main`，再跑 `just fmt-check && just clippy && just test`。
- 合并以后执行 `just wt-prune --yes`，删除已合并且没有未提交改动的 worktree 和本地分支。

## 3. 随时看清状态

`just wt-status` 每行列出一个 worktree：落后和领先 `origin/main` 的提交数、未提交的文件数，以及 `origin/main` 是否已经包含它（合并提交和 squash 合并都能识别）。主目录有未提交改动时，这条命令以非零状态退出。

每次开始一轮工作和准备发版前都运行一次。看到 `UNCOMMITTED IN PRIMARY` 时，先按第 1 条处理。

## 4. 并行 Agent 的分工

- 并行启动多个 Agent 之前，按模块拆分任务，确保没有两个任务改同一个文件。需要改同一个文件的任务排成先后顺序。
- 每个 Agent 只在自己的 worktree 里提交，不推送别人的分支，不合并别人的分支。
- git 只能发现文本冲突。两个分支各自改了不同文件、却改坏了同一个接口时，合并不会报冲突，所以每个 PR 都要在最新的 `origin/main` 上跑一遍检查。

## 5. 发版

1. 在主目录执行 `git pull --ff-only`，确认 `just wt-status` 没有警告。
2. 按[发布预检](../../docs/release.md#preflight)运行 `just preflight`。
3. 版本号提交走 PR，或者设置 `SEDNA_ALLOW_MAIN_COMMIT=1` 后直接提交，然后打标签。

没合进 `main` 的分支不属于这次发版，等下一次。
