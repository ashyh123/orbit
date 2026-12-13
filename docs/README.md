# Sedna documentation

[Quick start](../README.md#quick-start) · [Current plan · 当前计划](current-plan.md) · [Roadmap · 产品路线图](agent-roadmap.md)

## Use Sedna

| I want to… | Start here |
| --- | --- |
| Connect an external agent | [CLI and MCP setup](../README.md#for-agents) |
| Write a script or use a tool | [Agent guide](agents.md) and [MCP tool reference](agents.md#the-43-mcp-tools) |
| Understand background Spaces, access, and handoff | [What the person sees](agents.md#what-the-person-sees) and [socket boundaries](agents.md#socket-boundary-agentsock-vs-clisock) |
| Check the macOS interface | [原生控件、应用授权与键盘验收](native-ui-access.zh-CN.md) (zh-CN) |

## Work on the browser

| Task | Guide |
| --- | --- |
| Choose the next change and its acceptance criteria | [当前计划](current-plan.md) (zh-CN). [产品路线图](agent-roadmap.md) (zh-CN) covers longer-term choices and shipped milestones. |
| Find the code and its constraints | [Repository map and architecture rules](../AGENTS.md) and [project layout](development.md#layout) |
| Build a dev or preview app | [Build and run](development.md#build-and-run) |
| Choose a test or check CI coverage | [Testing and typechecking](development.md#testing-and-typechecking) and [测试与 Harness 编写规范](../.agents/rules/testing-and-harness.md) |
| Investigate a reported bug | [Bug 台账](bugs.md) (zh-CN) and [排查流程](../.agents/rules/bug-triage-workflow.md) |
| Prepare a release | [Preflight](release.md#preflight), [publishing](release.md#publishing), [disk image](../xtask/dmg/README.md), and [updates](release.md#updates) |
| Work on CEF integration | [Media codecs](codecs.md), [passkey design](passkeys.md), and [release requirements for passkeys](release.md#passkeys) |
| Work on extensions | [Extension architecture](development.md#extensions) and [bridge security](../app/src/extensions/SECURITY.md) |

## Interpret measurements

The [benchmark guide](benchmarks/README.md) covers browser startup and memory, [Space switching](benchmarks/README.md#space-switch--frame-pacing-benchmarks), [agent latency](benchmarks/README.md#agent-performance-bench-just-bench-agent), and [end-to-end tasks](benchmarks/README.md#open-ended-agent-tasks-just-bench-agent-tasks). [任务来源与评测方法](benchmarks/agent-task-sources.md) (zh-CN) explains how the task set was designed.

Dated plans and preview snapshots live in `docs/reports/`, keeping `docs/` root for evergreen guides: the [2026-12-12 performance plan](reports/performance-plan-2026-12-12.zh-CN.md) (zh-CN) records the original baseline and targets, and the [preview report](reports/performance-preview-2026-12-12.zh-CN.md) (zh-CN) records the builds tested, results, and limits of that run. See the [current plan](current-plan.md) (zh-CN) for work still open.
