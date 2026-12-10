---
trigger: model_decision
description: "在 Sedna 仓库中编写、修改、重构或运行单元测试、集成测试、E2E/Smoke/Agent Harness、基准测试或 GitHub Actions CI 配置时适用。"
---

# Sedna Testing, Harness & CI Standards

在 Sedna 中新增或修改测试、验证脚本、基准测试或 CI 工作流时，统一遵循以下工程原则：

## 1. 测试分层与落点
- **纯逻辑下沉到 Rust 单测**：URL/配置/导入解析（`browser_import*`）、协议帧、权限状态机、脚本变换、`xtask` 发布逻辑优先写 `#[cfg(test)]` 单测，不依赖启动完整 `.app`。
- **协议与运行时集成测试**：跨模块或黑盒协议测试放在 crate 级 `tests/` 目录（如 `crates/orbit-agent/tests/`）；GPUI 状态机优先评估 `#[gpui::test]`，减少对 Python 旁路读 JSON 的依赖。
- **真实浏览器 / Agent E2E**：仅将依赖真实 CEF 进程、IOSurface/OSR 渲染、CDP 或 `agent.sock`/`cli.sock` 的端到端验证放在 `scripts/` Harness 中。

## 2. Hermetic 与确定性优先
- **PR 回归严禁依赖公网**：所有 PR/回归测试必须使用本地确定性 Fixture（扩展 `scripts/agent_fixtures.py` 或本地 HTTP/HTTPS server），禁止在回归用例里请求外部网站。
- **禁止新增固定 `time.sleep()` 等待**：统一使用带超时上限的条件轮询 / 事件等待（`wait_until` / `_poll_until`），只在必须模拟真实空闲/节流窗口时例外并写明注释原因。
- **严格隔离与无泄漏清理**：
  - 每次隔离运行必须使用独立临时 `HOME`、独立 profile 目录与私有 `0700` socket 目录。
  - Unix socket 路径必须先经 `os.path.realpath(...)` 解析（避开 macOS `/tmp -> /private/tmp`）并断言 `len(path) <= 103` 字节。
  - 临时目录与输出目录必须在 `finally` 中自动清理（仅当显式传入 `--keep-scratch` 时保留），严禁裸 `tempfile.mkdtemp()` 泄漏。
  - 涉及窗口/OSR 像素校验的 Harness 运行前必须执行 `screen_is_locked()` 预检，锁屏时明确失败退出而非产生误报。
- **消除用例间隐式顺序耦合**：新用例不得依赖前序用例遗留的标签页、Cookie 或进程状态；涉及进程重启或破坏性操作的用例必须显式隔离。

## 3. 单一真相源与反重复
- **不跨脚本复制基建**：应用启动、进程组 SIGTERM→SIGKILL 清理、条件轮询、`sedna` CLI 路径解析与 `screen_is_locked()` 应逐步收口到共享 Python 模块，禁止再向 `smoke_test.py` 或 `verify.py` 复制粘贴同类样板。
- **MCP 工具清单单一真相源**：工具列表以 `crates/orbit-agent/src/tools.rs` 为准；禁止在不同测试文件或文档中维护多份手工拷贝并任其漂移。
- **保证测试可被自动发现**：新增 Python 子包内的 `test_*.py` 必须能被 CI 测试命令自动发现（例如补充 `__init__.py` 或显式注册），禁止“写了单测但 CI 静默跳过”。

## 4. 失败可观测性与结构化报告
- **失败诊断包（Retain-on-Failure）**：E2E 用例失败时，尽量保存可直接供人和 Coding Agent 定位的上下文（失败瞬间截图、DOM/AX snapshot、相关 `app.log`/`cef.log` 片段、崩溃报告），而非只在整轮结束时截一张桌面图。
- **结构化产物**：E2E Harness 应输出机器可读结果（JSON，并逐步补齐 JUnit XML 以接入 CI 趋势/抖动追踪）。
- **清理过期 xfail**：`EXPECTED_FAILURES` 命中 `FIXED` 时应显式告警或支持严格模式失败，避免过时豁免长期堆积。

## 5. 三层验证工作流：本地快速门禁 vs. CI 确定性门禁 / 本地 E2E
- **Tier 1 — 本地开发与 Coding Agent 默认门禁**：`just fmt-check && just clippy && just test`（Rust workspace 测试 + `scripts/` 精简 Python 契约测试）。
- **CI 确定性门禁（仅编译、单测、文档与打包，不跑 E2E）**：Draft PR 仅运行快速 Linux 检查（`fmt`、`python-tests`、`orbit-agent-linux`），待 Ready for Review 后再触发 macOS 检查（`clippy`、`cargo test --workspace`、`cargo doc --workspace --no-deps`、统一 `--workspace --bins` + `xtask bundle --no-build` 打包）。
- **Tier 2 & Tier 3 — 本地 E2E、Release 构建与性能基准**：浏览器 Smoke E2E（`just bundle && just smoke`，23 项检查）、Agent/Space/OSR E2E（`just verify`，覆盖 `AGENTS.md` 与 `scripts/agent_harness_pkg/verify.py` 中的 12 项核心检查，支持 `--only`、`--leak` 循环泄漏探测、`--sleep` 标签/空间休眠策略检查（约 10 分钟，各自启动独立 Sedna）与 `--live` 连接运行中的 Sedna）、真实负载 Space 切换帧率与卡顿基准（`just perf-space` / `scripts/perf_space.py`）以及 wall-clock 性能基准（`bench.py`、Agent 端 `just bench-agent` / `scripts/agent_bench.py`）均在本地 macOS 机器上运行；Release Thin-LTO 打包验证在 `nightly.yml` 中运行，避免每次 `main` push 触发双倍 macOS runner 竞争。

## 6. GitHub Actions CI 规范
- 所有 Workflow / Job 必须显式声明最小 `permissions:` 与 `timeout-minutes:`。
- 缓存 key 必须绑定真实输入：`vendor/zed` 绑定 `scripts/vendor-gpui.sh` + `patches/*.patch` 哈希；`.cef` 绑定 `Cargo.lock` 中 `cef` 版本，禁止硬编码版本号；macOS Rust 缓存统一共享 `macos-ci-v2`（配合 `CARGO_PROFILE_DEV_OPT_LEVEL=0`、`CARGO_PROFILE_DEV_DEBUG=0` 与依赖 `opt-level=1`）。
- 文档检查（`cargo doc --workspace --no-deps`）需纳入 CI 覆盖。
