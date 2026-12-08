# Orbit Browser Bug 台账

记录用户反馈并经代码定位确认的 Bug、底层原理与待实施修复方案。**默认攒批集中修复**；每条修复并过验证门禁后更新状态为 `已修复`。

## 索引

| ID | 状态 | 标题 | 涉及模块 | 发现日期 |
|---|---|---|---|---|
| [BUG-001](#bug-001) | 已修复 | 网页全屏未进入原生全屏时永久卡死（顶栏消失、悬停侧边栏失效、交通灯叠字） | `app/src/browser/fullscreen.rs`, `app/src/browser.rs` | 2026-12-07 |

---

<a id="bug-001"></a>
## BUG-001：网页全屏未进入原生全屏时永久卡死

- **状态**：`已修复`（修复已落地工作区，提交哈希待整体验证门禁后归档）
- **发现日期**：2026-12-07
- **修复日期**：2026-12-08
- **涉及模块**：`app/src/browser/fullscreen.rs`、`app/src/browser.rs`
- **已排除干扰项**：
  - 截图右侧粉色 `文/A` 悬浮圆球为第三方翻译扩展（沉浸式翻译）注入网页 DOM 的按钮，非 Orbit 原生控件（Orbit 扩展侧边栏折叠条为 `app/src/browser/extensions/windows.rs:1219-1258` 的 `22×64` 灰色胶囊）。
  - 发现时运行版本为 `/Applications/Orbit Browser.app`（`521a64b` 基线），非 `refactor/slim-option-b` 重构引入。

### 现象与复现线索
- 窗口本身处于非 macOS 原生全屏态（屏幕顶部菜单栏与左侧台前调度可见），但：
  1. 44px 顶部工具栏（地址栏、前进/后退、侧边栏切换按钮）消失，网页顶到窗口 `y = 0`；
  2. 左上角红黄绿三个交通灯直接叠在网页左上角内容（`qqbot` 图标）上；
  3. 左侧边栏收起，且鼠标移到窗口最左侧边缘无法触发 hover-peek 自动浮出。

### 根因与代码原理
1. **状态机卡死在“进入中但未到达”**：
   - `app/src/browser/fullscreen.rs:90-146`（`on_page_fullscreen`）：网页触发 HTML5 全屏时，将 `self.links.fullscreen` 设为 `Some(PageFullscreen { window: WindowFullscreen::new(already), ... })`（非原生全屏下 `reached = false`）并调用 `window.toggle_fullscreen()`。
   - `app/src/browser/fullscreen.rs:73-77`（`WindowFullscreen::left`）与 `L167-178`（`watch_window_fullscreen`）：退出判据为 `let left = self.reached && !fullscreen; self.reached |= fullscreen;`。若 macOS 未把窗口切进原生全屏（例如台前调度 Stage Manager 拦截/取消了全屏切换，或在 250ms 轮询 `WATCH` 看到 `true` 前就退出了），`reached` 永远保持 `false`，且**没有超时退出兜底**。4 秒后提示卡片（`NOTICE_FOR`）自动消失，窗口永久卡在 `is_page_fullscreen() == true`。
2. **连锁 UI 表现**：
   - `app/src/browser.rs:6210`：`!onboarding && !self.is_agent() && !self.is_page_fullscreen()` 为 `false`，隐藏 44px 顶部工具栏；
   - `app/src/browser.rs:1240`：`sidebar_progress()` 在 `is_page_fullscreen()` 为真时直接返回 `0.0`，强制收起侧边栏；
   - `app/src/browser.rs:1185`：`peek_on_mouse_move` 在 `is_page_fullscreen()` 为真时直接 `return`，导致鼠标移到左边缘不再弹出侧边栏；
   - `app/src/browser.rs:5808`：`should_hide_traffic_lights(onboarding, fullscreen)` 未考虑 `is_page_fullscreen()`，在 `window.is_fullscreen() == false` 时仍显示交通灯，于是叠在无顶栏的网页左上角。

### 修复方案
1. **超时自动恢复**：在 `app/src/browser/fullscreen.rs` 的 `watch_window_fullscreen` 中增加进入原生全屏的超时兜底（`ENTER_TIMEOUT = Duration::from_secs(3)`）——当 `!state.window.reached && !fullscreen && state.since.elapsed() >= ENTER_TIMEOUT`（3 秒）时，自动清空 `self.links.fullscreen` 并调用 `exit_page_fullscreen` 通知网页退出全屏，恢复顶栏与侧边栏。
2. **UI 显隐统一收口**：在 `app/src/browser.rs` 中将原本分散的 `should_hide_traffic_lights`（`L5808`）以及顶栏（`L6210`）、侧边栏/hover-peek（`L1185`/`L1240`）判断收口为单一纯函数 `chrome_visibility(...) -> ChromeVisibility { show_toolbar, allow_sidebar, hide_traffic_lights }`，确保 `is_page_fullscreen()` 且非原生全屏的过渡期间同步隐藏交通灯，从结构上杜绝状态冲突。
3. **回归测试**：在 `app/src/browser/fullscreen.rs` 与 `app/src/browser.rs` 单元测试中分别补充“未进入原生全屏时 3 秒超时自动离开 `PageFullscreen`”及 `chrome_visibility` 状态组合不变量用例。

### 验证结论
- `just fmt-check` 通过。
- `cargo test -p orbit-browser -- fullscreen chrome_visibility` 通过（10 passed, 0 failed）：覆盖 `WindowFullscreen::left_or_timed_out` 3 秒超时自动退出、到达原生全屏后不误超时，以及 `chrome_visibility` 16 态组合不变量。

### 临时规避方式
- 在卡住的窗口内按 `Esc`，或按 `Cmd+T` 新开/切换标签页触发 `sync_page_fullscreen`（`app/src/browser/fullscreen.rs:215-227`），即可立即清掉卡死的 `fullscreen` 状态。
