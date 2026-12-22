# Sedna Bug 台账

[文档索引](README.md) · [当前计划](current-plan.md) · [排查与登记流程](../.agents/rules/bug-triage-workflow.md)

记录用户反馈并经代码定位确认的 Bug、底层原理与待实施修复方案。**默认攒批集中修复**；每条修复并过验证门禁后更新状态为 `已修复`，并把条目压缩为根因、修复、验证与提交摘要（完整排查过程留在 git 历史中）。

## 索引

| ID | 状态 | 标题 | 涉及模块 | 发现日期 |
|---|---|---|---|---|
| [BUG-001](#bug-001) | 已修复 | 网页全屏未进入原生全屏时永久卡死（顶栏消失、悬停侧边栏失效、交通灯叠字） | `app/src/browser/fullscreen.rs`, `app/src/browser.rs` | 2026-12-07 |
| [BUG-002](#bug-002) | 部分修复 | 拓展区（Extension Side Panel）运行一段时间后无法连接本地网页且读不到网页内容 | `crates/gpui-cef/`, `app/src/browser/idle.rs`, `app/src/browser/extensions.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-08 |
| [BUG-003](#bug-003) | 已修复 | 在拓展内使用 Typeless 语音输入时，光标可见但文字无法输入到输入框 | `app/src/browser/extensions/windows.rs`, `app/src/browser/extensions.rs`, `app/src/browser.rs`, `crates/gpui-cef/src/platform/cef/native.rs` | 2026-12-08 |
| [BUG-004](#bug-004) | 已修复 | 扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界（右侧溢出裁切、动态尺寸不重定位） | `app/src/browser/extensions.rs`, `app/src/browser/extensions/popover.rs`, `app/src/browser/extensions/menus.rs`, `app/src/window_chrome.rs` | 2026-12-08 |
| [BUG-005](#bug-005) | 已修复 | [P1 安全/崩溃] UTF-8 字节切片 Panic 与 URL 权威解析（`\` 分隔符）缺陷 | `crates/gpui-cef/src/platform/cef/adblock.rs`, `crates/orbit-agent/src/script/transform.rs`, `app/src/url.rs`, `app/src/extensions/access.rs` | 2026-12-10 |
| [BUG-006](#bug-006) | 已修复 | [P1 安全] Web-to-Native `page_channel` `Symbol.for` 劫持与 CRX ZIP 校验绕过 | `app/src/page_channel.rs`, `app/src/browser/share.rs`, `app/src/extensions/crx.rs`, `app/src/extensions.rs` | 2026-12-10 |
| [BUG-007](#bug-007) | 已修复 | [P2 安全/隐私] `Sedna.log` 泄露完整访问 URL 及 Adblock 选择器 `@import` 注入 | `crates/gpui-cef/src/platform/cef/{page,adblock}.rs`, `app/src/browser/extensions/windows.rs`, `app/src/feedback.rs` | 2026-12-10 |
| [BUG-008](#bug-008) | 已修复 | [P1 并发/内存] CEF 桥接并发安全缺陷（Pump 重入、IO 线程持 `Rc<PageState>`、OSR 缓冲回收撕裂与 `nsapp` 异常未恢复） | `crates/gpui-cef/src/platform/cef/{pump,page,capture,copy,nsapp,devtools_pipe,devtools_ffi,mod}.rs`, `crates/gpui-cef/src/devtools_router.rs` | 2026-12-10 |
| [BUG-009](#bug-009) | 已修复 | [P1 内存/性能] GPU `sprite_atlas` 纹理泄漏、`AgentIsland` 主线程空转及子窗口孤儿泄漏 | `app/src/browser/{agent_pip,space_preview,agent_island,meeting,share,shared}.rs`, `app/src/browser.rs`, `app/src/window_chrome.rs` | 2026-12-10 |
| [BUG-010](#bug-010) | 已修复 | [P1 逻辑/内存] `idle.rs` 归档与冻结竞态/30s 抖动、`Level::Warning` 误杀音频及标签关闭清理遗漏 | `app/src/browser/idle.rs`, `app/src/browser.rs`, `app/src/downloads.rs` | 2026-12-10 |
| [BUG-011](#bug-011) | 已修复 | [P1 逻辑] 分屏多窗格跨 Space 污染、关闭活动窗格白屏与 `Cmd+9`/拖拽/全屏/Little 窗口状态机缺陷 | `app/src/browser/{split,tabdrag,fullscreen,little,session,links}.rs`, `app/src/browser.rs` | 2026-12-10 |
| [BUG-012](#bug-012) | 已修复 | [P1 逻辑/安全] WAL Cookie 库只读导入失败、导入并发下标越界/死锁、Profile 切换漏迁 Favorites 与 `CloneSpace` 误删在用目录 | `app/src/browser_import/{cookies,history,firefox}.rs`, `app/src/browser/{import,profiles,agent}.rs`, `app/src/sync.rs` | 2026-12-10 |
| [BUG-013](#bug-013) | 已修复 | [P1 并发/逻辑] Agent `FastRouter` 绕过暂停/线程池饿死/路由错乱、持久任务泄漏与 `Page::attach_with_ffi` 线程泄漏 | `app/src/agent/{fast_router,tools,page,server,mod,snapshot,pinned_context}.rs`, `app/src/browser/agent.rs`, `app/src/page_scripts/agent_renderer.js` | 2026-12-10 |
| [BUG-014](#bug-014) | 已修复 | [P1 逻辑/并发] `sedna` CLI/MCP 取消与断连竞态、QuickJS 转换器语法错误、`sedna record` 失效与 `wait.conditions` 契约漂移 | `crates/orbit-agent/src/{mcp,client,tools,protocol,bin/orbit}.rs`, `crates/orbit-agent/src/script/{transform,sdk.js,runtime,session_host}.rs` | 2026-12-10 |
| [BUG-015](#bug-015) | 已修复 | [P1 逻辑/UI] 扩展 Hub 死窗口锁死安装、弹窗误关与跨 Profile 侧边栏残留、`shim.js` 破坏 `lastError` 及更新检查无超时 | `app/src/browser/extensions.rs`, `app/src/browser/extensions/{windows,menus,updates}.rs`, `app/src/extensions/{shim,host}.js` | 2026-12-10 |
| [BUG-016](#bug-016) | 已修复 | [P1 UI/UX] GPUI 主界面交互与视觉缺陷（Emoji 框失焦、浅色 `Graphite` 光标不可见、Hub 状态点偏色、`TextInput` 无横向滚动、`TRACKED_PARENTS` 丢悬停与 `SiteInfo` 错位） | `app/src/browser/{space_dialog,hub,site_info,rename}.rs`, `app/src/{style,command_bar,text_input,ui}.rs`, `crates/gpui-cef/src/platform/cef/native.rs` | 2026-12-10 |
| [BUG-017](#bug-017) | 已修复 | [P2 UI/UX] 内置网页与悬浮层缺陷（`welcome` 缺样式与切语言覆写、`SettingsWindow` 越界/不刷新、`AgentPip` 遮挡与串帧、`hint_mode` 盲区与偏移） | `app/src/extensions/{welcome.html,welcome.css,welcome.js,settings.js}`, `app/src/browser/{settings_window,agent_pip}.rs`, `app/src/page_scripts/hint_mode.js` | 2026-12-10 |
| [BUG-018](#bug-018) | 已修复 | [P1 工程/跨平台] CI/打包/跨平台与测试基建缺陷（Nightly 缺 `--skip-preflight`、开源声明漏 `sedna` 依赖、Windows 管道缺 Owner 校验与 `SetTimer` 饿死） | `.github/workflows/nightly.yml`, `xtask/src/{notices,bundle}.rs`, `crates/orbit-agent/src/socket.rs`, `crates/gpui-cef/src/platform/cef/pump.rs`, `scripts/` | 2026-12-10 |
| [BUG-019](#bug-019) | 已修复 | [P1] 混合表单遇错仍触发保存，回执却称未提交 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-12 |
| [BUG-020](#bug-020) | 已修复 | [P1] 筛选表格行后，子定位器可能点击另一行 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-12 |
| [BUG-021](#bug-021) | 已修复 | [P2] 文字筛选后集合只返回首项，空集抛异常 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-12 |
| [BUG-022](#bug-022) | 已修复 | [P1] 组合框将精确选项误选为较早的部分匹配项 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-12 |
| [BUG-023](#bug-023) | 已修复 | [P1] 内存警告下开放式 Shadow DOM 中的文本草稿丢失 | `app/src/browser/idle.rs` | 2026-12-12 |
| [BUG-024](#bug-024) | 已修复 | [P2] 同源二级 iframe 更新文字时等待超时 | `app/src/page_scripts/agent_renderer.js`、`app/src/agent/page.rs` | 2026-12-12 |
| [BUG-025](#bug-025) | 已修复 | [P1] 常用站点把页面标题当作目标网址 | `app/src/browser/ntp.rs`、`app/src/ntp_store.rs` | 2026-12-12 |
| [BUG-026](#bug-026) | 已修复 | [P1] 另一窗口修改主题会覆盖刚保存的快捷方式 | `app/src/browser/ntp.rs`、`app/src/ntp_store.rs` | 2026-12-12 |
| [BUG-027](#bug-027) | 已修复 | [P1] 私密窗口空白页读取普通历史，快捷方式写回共用配置 | `app/src/browser/{links,extensions,ntp}.rs`、`app/src/ntp_store.rs` | 2026-12-12 |
| [BUG-028](#bug-028) | 已修复 | [P2] ⌘T 实际打开搜索引擎首页，与命令栏引导不符 | `app/src/browser.rs`、`app/src/browser/ntp.rs`、`README.md`、`app/src/extensions/settings.js` | 2026-12-12 |
| [BUG-029](#bug-029) | 已修复 | [P2] 对话框提示文案与断言不一致，阻断 just test | `app/src/agent/replies.rs` | 2026-12-12 |
| [BUG-030](#bug-030) | 已修复 | [P3] README 中 Slim 工具数量前后不一致 | `README.md`、`crates/orbit-agent/tests/docs_tools.rs` | 2026-12-12 |
| [BUG-031](#bug-031) | 已修复 | [P2] 顶部标签模式没有原生网页操作提示的显示位置 | `app/src/browser.rs`、`app/src/browser/top_tabs.rs` | 2026-12-12 |
| [BUG-032](#bug-032) | 已修复 | [P1] 切换/删除 Space 与空间概览竞态导致原生网页（NSView）穿透盖住 Spaces Overview | `app/src/browser.rs`, `app/src/browser/spaces_overview.rs` | 2026-12-13 |
| [BUG-033](#bug-033) | 已修复 | [P1] 组合框的关联列表尚未挂载时，误选其他列表中的同名项并提交 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-13 |
| [BUG-034](#bug-034) | 已修复 | [P1] `last().all()` 将最后一项替换成第一项，导致点击错误 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-13 |
| [BUG-035](#bug-035) | 已修复 | [P1] 仅修改原生下拉框时，标签休眠后丢失未提交的选择 | `app/src/browser/idle.rs` | 2026-12-13 |
| [BUG-036](#bug-036) | 已修复 | [P1] 另一窗口删除前一项后，编辑快捷方式会覆盖下一项 | `app/src/browser/ntp.rs`、`app/src/ntp_store.rs` | 2026-12-13 |
| [BUG-037](#bug-037) | 已修复 | [P2] `nth()` 等待忽略索引，不存在的第五项被判定可见 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-13 |
| [BUG-038](#bug-038) | 已修复 | [P2] 同源 iframe 中的文字能等到，随后 `read()` 却读不到 | `app/src/agent/page.rs` | 2026-12-13 |
| [BUG-039](#bug-039) | 已修复 | [P2] `agent-page-reading` 在 iframe 等待超时时仍通过 | `scripts/agent_harness_pkg/verify.py` | 2026-12-13 |
| [BUG-040](#bug-040) | 已修复 | [P2] 自动补全只等 80 ms，正常的延迟候选被报为不存在 | `crates/orbit-agent/src/script/sdk.js` | 2026-12-13 |
| [BUG-041](#bug-041) | 已修复 | [P1] 右键关闭、批量清除等操作跳过网页离开确认，未保存的输入丢失 | `app/src/browser.rs`, `app/src/browser/page_requests.rs`, `app/src/browser/leaving.rs`, `app/src/browser/page_events.rs` | 2026-12-13 |
| [BUG-042](#bug-042) | 已修复 | [P1] 普通网页与空白新标签分屏后，浏览器空闲时仍逐帧尝试加载 | `app/src/browser/split.rs` | 2026-12-13 |
| [BUG-043](#bug-043) | 已修复 | [P1] 删除只含收藏的空间时提示没有标签，删除后也无法通过 ⌘⇧T 恢复 | `app/src/browser.rs` | 2026-12-13 |
| [BUG-044](#bug-044) | 已修复 | [P2] 同一网址固定两次后，恢复会话丢失分屏并选错活动标签 | `app/src/browser/session.rs`、`app/src/session.rs` | 2026-12-13 |
| [BUG-045](#bug-045) | 已修复 | [P2] 新标签页共用搜索草稿和快捷方式编辑框，切空间仍会带过去 | `app/src/browser.rs`、`app/src/browser/ntp.rs` | 2026-12-13 |
| [BUG-046](#bug-046) | 已修复 | [P2] 在新标签页的搜索框里按 ⌘Z，会重新打开刚关闭的网页 | `app/src/browser.rs`、`app/src/text_input.rs` | 2026-12-13 |
| [BUG-047](#bug-047) | 已修复 | [P2] 固定或收藏空白新标签后，首次导航会改写固定网址 | `app/src/browser.rs`、`app/src/browser/ntp.rs` | 2026-12-13 |
| [BUG-048](#bug-048) | 已修复 | [P2] ⌘⇧T 恢复标签后按 ⌘Z，同一次关闭会再次恢复 | `app/src/browser.rs`、`app/src/browser/session.rs` | 2026-12-13 |
| [BUG-049](#bug-049) | 已修复 | [P2] 清除恰好一个后台标签后撤销，会抢走当前页焦点 | `app/src/browser.rs` | 2026-12-13 |
| [BUG-050](#bug-050) | 已修复 | [P0] 前台启动在提前打开的窗口里 panic（`NtpPrefsStore` 尚未初始化） | `app/src/ntp_store.rs`、`app/src/browser/ntp.rs`、`app/src/main.rs`、`scripts/smoke_test.py` | 2026-12-13 |
| [BUG-051](#bug-051) | 已修复 | [P2 UI/UX] 侧边栏与顶部标签栏混入一键布局切换按钮（且复用“收起侧边栏”图标），应收敛至外观设置 | `app/src/browser.rs`、`app/src/browser/top_tabs.rs`、`app/src/browser/pages.rs` | 2026-12-13 |
| [BUG-052](#bug-052) | 已修复 | [P1] 清除标签等待确认时退出，未参与清除的页面会跳过离开确认 | `app/src/browser/leaving.rs` | 2026-12-14 |
| [BUG-053](#bug-053) | 已修复 | [P1] 删除空间等待确认时移入的标签会被一并关闭，未询问其中的草稿 | `app/src/browser.rs` | 2026-12-14 |
| [BUG-054](#bug-054) | 已修复 | [P2] 清除后台标签时点了离开，触发提示的页面却留下并抢走焦点 | `app/src/browser.rs` | 2026-12-14 |
| [BUG-055](#bug-055) | 已修复 | [P2] 固定的新标签访问网页并休眠后，分屏仍把它当空白页 | `app/src/browser/split.rs` | 2026-12-14 |
| [BUG-056](#bug-056) | 已修复 | [P2] 两个没有标签的空间仍会共用新标签页搜索草稿 | `app/src/browser/ntp.rs`、`app/src/browser.rs` | 2026-12-14 |
| [BUG-057](#bug-057) | 已修复 | [P2] 中文输入提交后撤销，会把未提交的拼音写回搜索框 | `app/src/text_input.rs` | 2026-12-14 |
| [BUG-058](#bug-058) | 已修复 | [P1 渲染/生命周期] 切到别的 App 或台前调度后台一段时间后切回，当前网页彻底卡死无响应，需刷新或重进 | `xtask/src/info_plist.rs`、`crates/gpui-cef/src/platform/cef/{mod,native,pump,shared}.rs`、`app/src/browser.rs` | 2026-12-14 |
| [BUG-059](#bug-059) | 已修复 | [P1 功能/阅读模式] 阅读模式（`sedna://reader`）仅截取文章尾部部分段落，丢失前半段正文、配图、小标题及站点/作者信息 | `crates/orbit-core/src/reader.js`、`crates/orbit-core/src/reader.rs` | 2026-12-14 |
| [BUG-060](#bug-060) | 已修复 | [P2 测试/台前调度] 台前调度开启且窗口铺满屏幕宽度时，smoke「Fullscreen fills the screen」偶发失败 | `app/src/browser/tabs.rs`、`crates/gpui-cef/src/platform/cef/mod.rs`、`scripts/smoke_test.py`、`scripts/test_smoke_fullscreen.py` | 2026-12-14 |
| [BUG-061](#bug-061) | 已修复 | [P1 能耗/电源] 关闭 App Nap 的活动标志用错，Sedna 运行期间阻止 Mac 空闲睡眠；后台闲置时 CEF pump 仍常驻全速唤醒 | `crates/gpui-cef/src/platform/cef/{mod,pump}.rs` | 2026-12-14 |
| [BUG-062](#bug-062) | 已修复 | [P1] 等待离开确认时在另一页输入，退出或批量关闭会跳过该页确认 | `crates/orbit-browser-core/src/leaving.rs`、`app/src/browser/{leaving,tabs,spaces}.rs`、`app/src/main.rs`、`crates/gpui-cef/src/platform/cef/{mod,page}.rs`、`crates/orbit-helper/src/page_scripts/drafts.js` | 2026-12-14 |
| [BUG-063](#bug-063) | 已修复 | [P1] 多行单选列表选第一项后休眠，唤醒时选择丢失 | `crates/orbit-browser-core/src/idle.rs`、`app/src/browser/idle.rs` | 2026-12-14 |
| [BUG-064](#bug-064) | 已修复 | [P1] 富文本编辑器失焦后，内存警告可让标签休眠并丢失草稿 | `crates/orbit-browser-core/src/idle.rs`、`app/src/browser/idle.rs`、`crates/orbit-helper/src/page_scripts/drafts.js` | 2026-12-14 |
| [BUG-065](#bug-065) | 已修复 | [P2] 未操作的滑块和颜色选择器会阻止标签在内存警告时休眠 | `crates/orbit-browser-core/src/idle.rs`、`app/src/browser/idle.rs` | 2026-12-14 |
| [BUG-066](#bug-066) | 已修复 | [P2] 同标签跨站跳转到无 favicon 站点时残留上一站图标，未恢复默认地球图标 | `crates/gpui-cef/src/platform/cef/{shared,mod}.rs`、`app/src/browser.rs`、`app/src/browser/{tabs,engines,profiles,agent,links}.rs` | 2026-12-15 |
| [BUG-067](#bug-067) | 已修复 | [P1] 取消整次退出后，已同意离开的标签再次编辑，下一次关闭会直接丢失草稿 | `app/src/browser/{page_requests,page_events}.rs`、`crates/gpui-cef/src/platform/cef/{handlers,mod,shared}.rs` | 2026-12-15 |
| [BUG-068](#bug-068) | 已修复 | [P1] 文本框每次输入都同步默认值时，休眠会丢失尚未保存的文字 | `crates/orbit-browser-core/src/idle.rs`、`crates/orbit-helper/src/page_scripts/drafts.js` | 2026-12-15 |
| [BUG-069](#bug-069) | 已修复 | [P1] 选择后被网页临时禁用的列表会在休眠后丢失选择 | `crates/orbit-browser-core/src/idle.rs`、`crates/orbit-helper/src/page_scripts/drafts.js` | 2026-12-15 |
| [BUG-070](#bug-070) | 已修复 | [P2] 输入到一半的数字和日期被当成空字段，休眠后内容消失 | `crates/orbit-browser-core/src/idle.rs` | 2026-12-15 |
| [BUG-071](#bug-071) | 已修复 | [P2] 未编辑的日期时间和邮箱控件会阻止标签休眠 | `crates/orbit-browser-core/src/idle.rs` | 2026-12-15 |
| [BUG-072](#bug-072) | 已修复 | [P1] 验证空跑、无可比指标或没有有效热切换时仍可能通过 | `scripts/agent_harness_pkg/`、`scripts/{smoke_test,perf_space}.py` | 2026-12-15 |
| [BUG-073](#bug-073) | 已修复 | [P0] 页面查找框（FindBar）按 Enter 触发 TextInput 换行 panic 导致浏览器崩溃 | `app/src/text_input.rs`、`app/src/browser/{find_bar,folders,sidebar}.rs` | 2026-12-16 |
| [BUG-074](#bug-074) | 已修复 | [P1] 侧边栏筛选后点“清除”会关闭筛选结果之外的标签 | `app/src/browser/{sidebar,tabs}.rs` | 2026-12-16 |
| [BUG-075](#bug-075) | 已修复 | [P2] 后台新开或撤销清除后，分屏仍提示“请先打开另一个标签页” | `app/src/browser/split.rs` | 2026-12-16 |
| [BUG-076](#bug-076) | 已修复 | [P2] 顶部标签栏或侧栏分屏组选择“重命名”后没有编辑框 | `app/src/browser/{rename,top_tabs,split}.rs` | 2026-12-16 |
| [BUG-077](#bug-077) | 已修复 | [P3] 仅有两个分屏标签时“清除”仍可点，点击后没有反馈 | `app/src/browser/{sidebar,tabs}.rs` | 2026-12-16 |
| [BUG-078](#bug-078) | 已修复 | [P2] 侧栏筛选只匹配分屏组的主标签，搜另一页时整组消失 | `app/src/browser/{sidebar,tabs}.rs` | 2026-12-16 |
| [BUG-079](#bug-079) | 已修复 | [P2] ⌘⇧T 重新打开具名标签时丢失自定义名称和原位置 | `app/src/browser/{closed_tabs,tabs,spaces}.rs` | 2026-12-16 |
| [BUG-080](#bug-080) | 已修复 | [P1] 中文菜单中两个“取消固定”分别保留和关闭标签 | `app/src/browser/menus.rs` | 2026-12-16 |
| [BUG-081](#bug-081) | 已修复 | [P2] Esc 无法关闭标签右键菜单，切换标签后旧菜单仍在 | `app/src/browser/{menus,tabs,find_bar,spaces,space_preview,sidebar,top_tabs,split}.rs`、`app/src/browser.rs` | 2026-12-16 |
| [BUG-082](#bug-082) | 已修复 | [P1] Rust 客户端用 within 断言时把可见子控件判为消失 | `crates/gpui-pilot/src/{client,protocol}.rs` | 2026-12-16 |
| [BUG-083](#bug-083) | 已修复 | [P1] gpui-pilot MCP 重连会覆盖本轮已保存的步骤和报告 | `crates/gpui-pilot/src/client.rs` | 2026-12-16 |
| [BUG-084](#bug-084) | 已修复 | [P2] gpui-pilot 等待超过指定超时时间后仍可成功 | `crates/gpui-pilot/src/client.rs` | 2026-12-16 |
| [BUG-085](#bug-085) | 已修复 | [P2] Rust 客户端丢失文档承诺的 disconnected 错误码 | `crates/gpui-pilot/src/{client,mcp}.rs` | 2026-12-16 |
| [BUG-086](#bug-086) | 已修复 | [P1] 导出 gpui-pilot 到非空目录会覆盖已有项目文件并删除 target | `scripts/export_gpui_pilot.sh` | 2026-12-16 |
| [BUG-087](#bug-087) | 已修复 | [P2] 导出说明的本地 GPUI 覆盖方式无法在缺少 Zed Git 缓存时离线生成锁文件 | `scripts/export_gpui_pilot.sh`、`docs/ui-review.zh-CN.md`、`crates/gpui-pilot/README.md` | 2026-12-16 |
| [BUG-088](#bug-088) | 已修复 | [P2] 超长或含换行网页标题双击重命名后未编辑失焦被误锁为自定义名称 | `app/src/browser/{rename,menus}.rs` | 2026-12-17 |
| [BUG-089](#bug-089) | 已修复 | [P2] 侧边栏收起后悬停滑出时顶部按钮与红绿灯及右侧顶栏错位 | `app/src/browser/{toolbar,sidebar}.rs`、`app/src/browser.rs` | 2026-12-17 |
| [BUG-090](#bug-090) | 已修复 | [P2] 从“设置及更多”打开页面查找或新建标签页，键盘焦点留在原处 | `app/src/browser/hub.rs` | 2026-12-17 |
| [BUG-091](#bug-091) | 已修复 | [P2] 侧栏空间切换条会裁掉当前空间，滚动也无法找回选中标记 | `app/src/browser/spaces.rs`、`app/src/browser.rs` | 2026-12-17 |
| [BUG-092](#bug-092) | 已修复 | [P2] 空间较多时标签右键菜单超出窗口，“关闭标签页”被裁掉 | `app/src/browser/menus.rs` | 2026-12-17 |
| [BUG-093](#bug-093) | 已修复 | [P2] 删除中间的空间再快速新建，会生成同名同色的移动目标 | `app/src/browser/{spaces_overview,space_dialog,menus}.rs` | 2026-12-17 |
| [BUG-094](#bug-094) | 已修复 | [P3] 历史记录把内置页面的扩展 ID 当作站点名显示 | `app/src/extensions/history.js`、`app/src/extensions.rs` | 2026-12-17 |
| [BUG-095](#bug-095) | 已修复 | [P2] 顶部标签栏溢出后，切到首尾或恢复标签不会滚到选中项 | `app/src/browser/{top_tabs,tabs,spaces}.rs`、`app/src/browser.rs` | 2026-12-17 |
| [BUG-096](#bug-096) | 已修复 | [P2] 新标签页的自定义面板在最小窗口被横向裁掉，关闭按钮不可见 | `app/src/browser/ntp.rs` | 2026-12-17 |
| [BUG-097](#bug-097) | 已修复 | [P3] 短窗口的新标签页字标被裁切，向上滚动也无法完整显示 | `app/src/browser/ntp.rs` | 2026-12-17 |
| [BUG-098](#bug-098) | 已修复 | [P3] 使用 Bing 时可选中 Google 标志，实际仍显示 Sedna 且无说明 | `app/src/browser/ntp.rs` | 2026-12-17 |
| [BUG-099](#bug-099) | 已修复 | [P2] 新标签页点“自定义”收起面板时会误打开下面的最近网页 | `app/src/browser/ntp.rs` | 2026-12-17 |
| [BUG-100](#bug-100) | 已修复 | [P2] 默认设置下侧栏“筛选标签页与历史记录”找不到刚关闭的网页 | `app/src/browser/sidebar.rs` | 2026-12-17 |
| [BUG-101](#bug-101) | 已修复 | [P2] 切换空间后沿用上一空间的侧栏筛选词，当前标签没有可见项或空结果提示 | `app/src/browser/{spaces,sidebar}.rs` | 2026-12-17 |
| [BUG-102](#bug-102) | 已修复 | [P3] 侧栏筛选有文字时，语义按钮名为“关闭筛选”但点击只清空文字 | `app/src/browser/sidebar.rs` | 2026-12-17 |
| [BUG-103](#bug-103) | 已修复 | [P1] Pilot 等待超时后错用迟到的回复，已执行的操作报失败，窗口列表返回快照 | `crates/gpui-pilot/src/client.rs` | 2026-12-17 |
| [BUG-104](#bug-104) | 已修复 | [P2] Pilot 后台实例页内查找更新匹配序号，正文未滚到屏外命中位置 | `crates/gpui-cef/src/platform/cef/{mod,page}.rs` | 2026-12-17 |
| [BUG-105](#bug-105) | 已修复 | [P2] Pilot 把整数坐标与等值的小数坐标判为不同，窗口尺寸断言误报 | `crates/gpui-pilot/src/protocol.rs` | 2026-12-17 |
| [BUG-106](#bug-106) | 已修复 | [P2] 首次页内查找结束后显示 0/N，需要额外按 Enter 才定位第一处 | `crates/gpui-cef/src/platform/cef/{mod,page}.rs` | 2026-12-17 |
| [BUG-107](#bug-107) | 已修复 | [P2] 侧栏“最近记录”与原生新标签页（`orbit://newtab`）按钮缺少 `.aria_label(...)`，语义树中 `name` 全为空 | `app/src/browser/sidebar.rs`、`app/src/browser/ntp.rs` | 2026-12-17 |
| [BUG-108](#bug-108) | 已修复 | [P2] `gpui-pilot` 的 `ui.scroll` 无法滚动 OSR 网页正文视口（未暴露网页区域命中节点且不支持坐标滚动） | `crates/gpui-cef/src/platform/cef/mod.rs` | 2026-12-17 |
| [BUG-109](#bug-109) | 已修复 | [P2] OSR 模式下按 `pagedown` / `pageup` / `home` / `end` 无法滚动网页，`key_down_event` 误将键名首字母填入 `unmodified_character` | `crates/gpui-cef/src/platform/cef/{input,mod}.rs` | 2026-12-17 |
| [BUG-110](#bug-110) | 已修复 | [P2] 窄窗口（`480×600`）展开侧栏时地址栏被压窄至约 `40px`，网址不可见且站点设置图标溢出叠压右边框 | `app/src/browser/toolbar.rs` | 2026-12-17 |
| [BUG-111](#bug-111) | 已修复 | [P3] 侧栏底部 `+` 按钮（`sidebar-space-add`）图标/ID 与语义标签（“空间概览”）及点击行为不一致 | `app/src/browser/spaces.rs` | 2026-12-17 |
| [BUG-112](#bug-112) | 已修复 | [P2] Pilot 钉选窗口在连接存活期间关闭时静默回退到主窗口，未返回文档承诺的 `selection_required: true` | `crates/gpui-pilot/src/client.rs` | 2026-12-17 |
| [BUG-113](#bug-113) | 已修复 | [P2] Pilot 等待静止界面变化时，临近截止仍发起读取导致断连 | `crates/gpui-pilot/src/client/observe.rs` | 2026-12-18 |
| [BUG-114](#bug-114) | 已修复 | [P2] 安静模式下 Agent 操控指示（灵动岛、发光框、光标）和 Esc 接管波及同 Space 其他标签页 | `app/src/browser/{agent,agent_island}.rs` | 2026-12-19 |
| [BUG-116](#bug-116) | 已修复 | [P1] Agent Space / Session / Task 生命周期错配（`release`/`set_warm`/空闲断连导致重复建 Space 与重复开标签） | `crates/orbit-agent/assets/SKILL.md`, `crates/orbit-agent/src/script/{session_host.rs,sdk.d.ts}`, `crates/orbit-agent/src/{bin/orbit.rs,tools.rs,mcp.rs}`, `app/src/agent/{mod.rs,tools/tabs.rs,tools/tasks.rs,tools/workspace.rs}`, `app/src/browser/{spaces.rs,agent.rs}` | 2026-12-21 |
| [BUG-117](#bug-117) | 已修复 | [P1] 活跃 `--session` 连接在 `release({ keep })` / `detach` 后跳过 `.binding.json` 自动重附着，15 分钟内轮询仍重复建 Space | `crates/orbit-agent/src/script/session_host.rs` | 2026-12-21 |

---

<a id="bug-001"></a>
## BUG-001：网页全屏未进入原生全屏时永久卡死

- **状态**：`已修复`（`0b5c170`）；修复日期 2026-12-08；涉及 `app/src/browser/fullscreen.rs`、`app/src/browser.rs`
- **根因**：`WindowFullscreen` 以 `reached && !fullscreen` 判定退出；若 macOS（如台前调度）未真正进入原生全屏，`reached` 永远为 `false` 且无超时兜底，窗口卡在 `is_page_fullscreen()`，顶栏、侧边栏、hover-peek 被隐藏而交通灯仍显示。
- **修复**：`ENTER_TIMEOUT` 3 秒未进入原生全屏即自动退出 `PageFullscreen`；顶栏/侧边栏/交通灯显隐收口为纯函数 `chrome_visibility(...)`。
- **验证**：`cargo test -p orbit-browser -- fullscreen chrome_visibility`（10 passed），覆盖超时退出与 16 态显隐不变量。
- **完整排查记录**：`git show 0b5c170:docs/bugs.md`

---

<a id="bug-002"></a>
## BUG-002：拓展区（Extension Side Panel）运行一段时间后无法连接本地网页且读不到网页内容

- **状态**：`部分修复`（应用层根因 B/C 已修：`e070513`、`11ddae6`；根因 A 为预编译 CEF 158 C++ `browser_info_manager.cc:853` Alloy `OffscreenDocument` 10s 超时，Rust 侧 `Settings`/`ImplBrowserProcessHandler`/`ImplRequestContextHandler`/`ImplClient` 无可用开关或回调可绕过，需后续升级或补丁 CEF C++）
- **发现日期**：2026-12-08
- **修复日期**：2026-12-08
- **涉及模块**：`crates/gpui-cef/`、`app/src/browser/idle.rs`、`app/src/browser/extensions.rs`、`app/src/extensions/shim.js`、`app/src/extensions/host.js`、`app/src/extensions/access.rs`

### 现象与复现线索
- 拓展区（如 ChatGPT 侧边栏）使用一段时间后，无法连接到本地网页，且读取不到网页内容。
- 运行日志交叉实证：
  - `chrome_debug.log:378-379`：CEF `browser_info_manager.cc:853` 连续两次卡满 10 秒超时（`Timeout of new browser info response`）；
  - `chrome_debug.log:11, 20`：`host.html` 抛出 `Uncaught ReferenceError: __orbitReply is not defined`，随后精确 30 秒超时（`Failed to initialize Chrome side panel destination.`）；
  - `Sedna.log`：主线程出现 `190+` 次 `pump stall`（峰值 `cef=15354.7ms`）；
  - `session.json`：Today 列表存在 7 个标签页（超过当时的 `MOST_AWAKE = 6` 硬上限；该上限已在 `a1b62fe` 移除）。

### 根因与代码原理（四层协同导致）

> 以下行号、常量与行为记录的是 2026-12-08 分析时的代码。此后根因 B、C 已修复（见修复方案中的完成标记），`idle.rs` 也在 `a1b62fe` 改为按内存压力卸载：常驻的 `MOST_AWAKE = 6` 上限已删除，仅在 macOS `Warning` 内存压力下按 LRU 保留 3 个（`WARN_PRESSURE_CAP`），`tab_sleep_minutes` 默认值由 30 改为 120。

1. **根因 A（P0，直接打死“读取网页内容”）：CEF Alloy `OffscreenDocument` 子帧 10 秒超时 > 扩展 `js-kernel` 5 秒超时**
   - ChatGPT 扩展读取和操作网页的核心执行器运行在 `chrome.offscreen.createDocument("js-kernel-offscreen.html")` 中，其内部嵌套两层沙箱 iframe（`js-kernel-host.html` → `js-kernel.html`），并设下 **5 秒（`5e3`）**初始化硬超时（超时即抛 `JsKernelInitializationTimeoutError`）。
   - CEF Alloy 模式下，`OffscreenDocument` 的子帧不走 `CefBrowserHost` 正常创建流程，渲染进程发起同步 `GetNewBrowserInfo` 时无 `CefBrowserInfo` 应答，被 `cef/libcef/browser/browser_info_manager.cc:853` 阻塞整整 **10 秒**才超时放行（`10s > 5s`）。
   - 每当冷启动、MV3 Service Worker 空闲重启重建 `offscreen`、或任务内 `js-kernel` 重置时，都会必然触发初始化失败，导致网页读取内核彻底瘫痪。
2. **根因 B（P1，核心“一段时间过后”衰减机制）：`idle.rs` 后台冻结与休眠卸载对扩展完全无感知**
   - `app/src/browser/idle.rs:36-51, 274-315, 525-572`：`TICK = 30s`、`MOST_AWAKE = 6`、`TAB_FREEZE_DELAY = 120s`、`SPACE_FREEZE_DELAY = 30s`。`agent_holds` 仅检查内置 MCP Agent 锁与 `agent::page::Page::has_live_state`，**完全不检查扩展侧边栏或 `chrome.debugger` 活动**。
   - **后台冻结**：切走标签页 30–120 秒后，后台页被 `Page.setWebLifecycleState("frozen")`。扩展调用 `chrome.scripting`/`tabs.sendMessage`/`debugger` 时不会触发 `Webview::unfreeze()`（`crates/gpui-cef/src/platform/cef/mod.rs:1638-1644`），目标页 JS 线程挂起无响应。
   - **后台休眠**：Today 超过 6 个标签页或空闲 60 分钟时，`sleep_tab` 直接 `tab.webview.take()` 销毁底层 CEF `WebContents` 并派发 `tabs.onRemoved(oldTabId)`；切回时 `load_tab` 重建 `Webview` 并分配**全新 `tabId`**，扩展侧边栏旧绑定永久失联（若是 window-scoped 侧边栏，收到 `tabs.onRemoved` 还会把存活标志 `d` 永久置为 `false`）。
3. **根因 C（P1，扩展桥底层竞态丢包）：`host.html` 重载/重启导致 `__orbitReply` 丢失与已 `ack` 调用死等 30 秒**
   - `app/src/browser/extensions.rs:1052-1056`：收到 `{ enabled, on: true }` 时未判重，无条件 `host.load_url(&url)` 重载已就绪的 `host.html`。
   - `app/src/browser/extensions.rs:1339, 1350`：注入 `__orbitHold(...)` 与 `__orbitReply(...)` 未加可选链（`window.__orbitReply?.(...)`），窗口重载瞬间直接抛出 `ReferenceError` 丢包。
   - `app/src/extensions/shim.js:85-131`：收到 `ack` 后已清掉重发定时器；当 `host.html` 重载发回新的 `hello` 时，只重发 `listen`，**不重发** `pending` 中已 `ack` 但未收到 `reply` 的在途调用，导致相关调用硬等 30 秒超时失败。
4. **根因 D（P2，主线程长时卡顿与协议边界）**
   - `crates/gpui-cef/src/platform/cef/pump.rs` 运行在主线程，`Sedna.log` 实测出现 `190+` 次 `pump stall`（峰值 `cef=15354.7ms`），会级联打穿扩展 15 秒长轮询与消息通道。
   - 若“本地网页”指 `file://` 本地文件，`app/src/extensions/access.rs:54-56`（仅放行 `http://`/`https://`）与 ChatGPT 扩展自身 `Tt(e)` 会双层拦截；而 `http://localhost:*` / `http://127.0.0.1:*` 则均被允许。

### 修复方案（按优先级 P0 → P2）
1. **P0 — 解决 CEF Alloy `OffscreenDocument` 10 秒超时**：在 `crates/gpui-cef` 补齐 Alloy 模式下扩展 `OffscreenDocument` 及其子帧的 `CefBrowserInfo` / `RenderFrameHost` 生命周期放行（或确认 CEF 158 `browser_info_manager.cc:853` 对隐藏扩展子帧的快速返回路径），避免 `GetNewBrowserInfo` 阻塞满 10 秒。
2. **P1 — 让 `idle.rs` 感知扩展活动并自动解冻**（已完成，`11ddae6`：`BrowserWindow::extension_holds` 让侧边栏/扩展访问持有的标签页免于冻结与休眠，扩展桥访问标签页时调用 `unfreeze_tab`）：
   - 在 `BrowserWindow::tab_use` / `agent_holds`（`app/src/browser/idle.rs:274-315`）中把关联了打开的扩展侧边栏或 `chrome.debugger` 的标签页纳入防冻结/防休眠保护；
   - 扩展桥访问或聚焦标签页时自动调用 `webview.unfreeze()`。
3. **P1 — 消除 `host.html` 重载竞态与丢包**（已完成，`e070513`、`11ddae6`：可选链 `__orbitHold?.`/`__orbitReply?.`，`hello` 后重投在途调用）：
   - `app/src/browser/extensions.rs:1052-1056` 增加 URL/加载状态判重，避免无条件重载已就绪的 `host.html`；
   - `app/src/browser/extensions.rs:1339, 1350` 改为 `window.__orbitHold?.(...)` / `window.__orbitReply?.(...)`；
   - `app/src/extensions/shim.js:85-89` 在收到重载后的 `hello` 时，对 `pending` 中已 `ack` 未回包的调用重新投递并恢复超时/重发保护。
4. **P2 — 主线程卡顿采样与协议提示**：采样排查 15.3s `cef=` 阻塞源；若用户需读取本地 HTML，引导使用 `http://127.0.0.1:<port>` 而非 `file://`。

### 临时规避方式
- 根因 B/C 修复后，冻结与休眠不再影响侧边栏正在访问的标签页，无需再控制标签页数量或停留时间；剩余的失败主要来自根因 A（冷启动、Service Worker 重启后首次读取网页超时），可稍等后重试；
- 一旦扩展侧边栏卡住，先关闭并重新打开侧边栏（必要时重载扩展）；本地文件改用本地 HTTP 服务（`http://localhost:...`）。

### 待与用户确认项
1. 你说的“本地网页”是指 `http://localhost:*` / `http://127.0.0.1:*` 本地开发服务、`file://` 本地 HTML 文件，还是浏览器当前打开的普通标签页？
2. 失连通常发生在切走标签页/切 Space 几分钟后，还是停留在当前页面静置 10 分钟以上后？

---

<a id="bug-003"></a>
## BUG-003：在拓展内使用 Typeless 时光标可见但文字无法输入到输入框

- **状态**：`已修复`（`e070513`、`c348f3f`）；修复日期 2026-12-08；涉及 `app/src/browser/extensions/windows.rs`、`app/src/browser/extensions.rs`、`app/src/browser.rs`、`app/src/actions.rs`、`crates/gpui-cef/src/platform/cef/native.rs`
- **根因**（三层同时堵死剪贴板 `Cmd+V`、`CGEvent` 逐字输入、辅助功能三条输入路径）：
  1. 扩展侧边栏不是标签页，`BrowserWindow::edit` 把 `Paste` 等编辑动作无条件发给 `active_webview()`（主标签页）；
  2. `PopupWindow` / `ExtensionWindow` 未挂编辑动作处理，`PopupWindow`（`NSPanel`）的菜单动作还会落到背后的主窗口；
  3. `NativeView::take_keyboard(false)` 不检查 `has_keyboard()` 就抢回 `firstResponder`，`take_keyboard(true)` 把容器 `CefBrowserHostView` 而非 `RenderWidgetHostViewCocoa` 设为第一响应者。
- **修复**：通用 `on_webview_edit_actions(el, page)` 把 6 个编辑动作直接派发给目标 Webview 并阻断冒泡；`take_keyboard` 加守卫并递归查找可接收焦点的子视图。
- **验证**：`on_webview_edit_actions` 与 `take_keyboard` 单测。
- **完整排查记录**：`git show c348f3f:docs/bugs.md`

---

<a id="bug-004"></a>
## BUG-004：扩展弹窗（`PopupWindow`）打开后无法自适应当前窗口与屏幕边界

- **状态**：`已修复`（`11ddae6`、`c348f3f`）；修复日期 2026-12-08；涉及 `app/src/browser/extensions.rs`、`app/src/browser/extensions/popover.rs`、`app/src/browser/extensions/menus.rs`、`app/src/window_chrome.rs`
- **根因**：扩展图标已迁到工具栏右侧，但 4 个入口仍按旧左侧边栏“左上角向右展开”定位且无边界钳制；动态尺寸只 `resize` 不重算原点、不参考工作区；`open_popup` 漏传 `display_id`；`POPUP_SIZE_SCRIPT` 测量脆弱且未乘 `zoom_factor`。
- **修复**：纯函数 `compute_popup_bounds(anchor, content_size)` 右对齐并双向钳制进 `visible_bounds()`；`window_chrome.rs` 新增经 `on_next_turn` 异步执行的原子 `set_popup_frame`（避免 `BorrowMutError` 与 `320×120` 闪现），透传 `display_id`，并加固尺寸脚本。
- **验证**：8 项 `compute_popup_bounds` 单测及 `a_window_is_clamped_to_stay_fully_inside_its_screen`。
- **完整排查记录**：`git show c348f3f:docs/bugs.md`

---

<a id="bug-005"></a>
## BUG-005：UTF-8 字节切片 Panic 与 URL 权威解析（`\` 分隔符）缺陷

- **状态**：`已修复`（`48549fa`、`3a5c855`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/adblock.rs`、`crates/orbit-agent/src/script/transform.rs`、`app/src/url.rs`、`app/src/extensions/access.rs`
- **根因**：`adblock::ends_with_ignore_ascii_case` 对非 ASCII 主机做字节切片 Panic；`transform.rs` 对非字母数字多字节字符仅前进 1 字节导致下轮 `&src[start..]` 越界；`url::{display_host, host_range}` 与 `access::Address::parse` 漏掉 `\` 权威分隔符、大小写 `scheme` 及 IPv6 `[...]` 端口解析。
- **修复**：`adblock` 改用 `as_bytes()` 比较；`transform.rs` 按 `char::is_alphanumeric()` / `ch.len_utf8()` 消费标点；`url.rs` 与 `access.rs` 统一 `['/', '?', '#', '\\']`、小写 `scheme` 与 IPv6 `[...]` 解析。
- **验证**：`just fmt-check && just clippy && just test`（全量单测通过，含新增 UTF-8/反斜杠/IPv6 回归用例）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-006"></a>
## BUG-006：Web-to-Native `page_channel` `Symbol.for` 劫持与 CRX ZIP 校验绕过

- **状态**：`已修复`（`48549fa`、`3a5c855`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/mod.rs`、`app/src/bin/helper.rs`、`app/src/page_scripts/*.js`、`app/src/page_channel.rs`、`app/src/browser/{page_events,share,notifications,extensions/store_page}.rs`、`app/src/extensions/{crx.rs,../extensions.rs}`
- **根因**：`page_channel` 依赖可被网页篡改的 `window[Symbol.for(...)]` 并在多桥接间共用 Token；CRX `check_zip` 仅扫描尾部 `PK\x05\x06` 而未校验 `comment_len`、`cd_offset + cd_size == end` 及流式解压真实字节。
- **修复**：将网页桥接迁至私有词法 IIFE + `CefProcessMessage("orbit.page.reply")`（`window` 零暴露，Token 在 `JSON.stringify` 外拼接）并按命名空间隔离 `PageChannels`；移除 `/usr/bin/unzip`，在 `crx.rs` 实现严格 EOCD/模式校验与 `flate2` 纯 Rust 流式解压限额及 CRC-32 校验。
- **验证**：`just test`（含跨命名空间 Token 隔离、`is_secure`、伪造 EOCD/ZIP 炸弹/符号链接拒绝及 Deflate CRC 单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-007"></a>
## BUG-007：`Sedna.log` 泄露完整访问 URL 及 Adblock 选择器 `@import` 注入

- **状态**：`已修复`（`48549fa`、`3a5c855`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/{page,adblock}.rs`、`app/src/browser/extensions/windows.rs`、`app/src/feedback.rs`
- **根因**：`page.rs:515` 与 `extensions/windows.rs:863` 在 `INFO`/`WARN` 日志输出完整拦截 URL；`adblock::sanitize_cosmetic_selector` 未拦截 `;`/`@`/`/*`/`\` 且无自定义规则文件/URL 长度上限。
- **修复**：将含 URL 日志降级为 `log::debug!`，并在 `feedback::log_to_send` 增加 `scheme://` 与 `USERPROFILE` 脱敏；`adblock.rs` 拒绝 `;`/`@`/`/*`/`*/`/`\` 并限制选择器长度/数量、4 MiB 自定义规则读取及 16 KiB URL 检查上限。
- **验证**：`just test`（含 CSS 注入/规则上限/URL 脱敏单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-008"></a>
## BUG-008：CEF 桥接并发安全缺陷（Pump 重入、IO 线程持 `Rc<PageState>`、OSR 缓冲回收撕裂与 `nsapp` 异常未恢复）

- **状态**：`已修复`（`6307882`）；修复日期 2026-12-10；涉及 `crates/gpui-cef/src/platform/cef/{pump,page,capture,copy,nsapp,devtools_pipe,devtools_ffi,mod}.rs`、`crates/gpui-cef/src/devtools_router.rs`、`app/src/bin/helper.rs`
- **复核补修**（2026-12-10）：`6307882` 在 `tick` 被重入拒绝时 `schedule(0.)`，重复定时器在嵌套 run loop（原生菜单、面板、拖拽）里会以 0 延迟反复触发、CPU 空转。改为只置 `REENTRANCY_PENDING`，由外层 `TickGuard` 释放时补调度（`crates/gpui-cef/src/platform/cef/pump.rs` `tick`）。
- **根因**：60Hz `CFRunLoopTimer` 无重入守卫且可丢弃 `RUNTIME_EVENTS`；`InnerRequestHandler` 将 `!Send` `Rc<PageState>` 暴露给 CEF IO 线程；`OsrFrameHandle` 未保留 `CVPixelBuffer` 且 `encode_cached` 存在 `seed` TOCTOU 及缺少 `scale_factor`；`nsapp` `send_event` 与 `Runtime::start` 错误路径缺少 RAII 恢复；`devtools_pipe` EOF 未调 `router.end_all()` 且 `helper.rs` 丢弃 `execute_process` 退出码。
- **修复**：`pump.rs` 增加 `IN_TICK` RAII 守卫与 `RuntimeListenerGuard`；`page.rs` 用 `UiThreadOnly` 将跨线程析构投递回 UI 线程；`capture.rs`/`copy.rs` 持有 `CVPixelBuffer`、用锁内 `seed`、`scale_factor` 缓存键、Metal 空指针校验与失败 `flush(0)`；`nsapp`/`mod.rs` 改用 RAII/后置标记；`devtools_router`/`pipe`/`ffi` 原子关闭并透传 `helper.rs` 退出码。
- **验证**：`just fmt-check && just clippy && just test`（全量通过，含 `pump`/`capture`/`devtools_router`/`devtools_pipe` 新单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-009"></a>
## BUG-009：GPU `sprite_atlas` 纹理泄漏、`AgentIsland` 主线程空转及子窗口孤儿泄漏

- **状态**：`已修复`（`6307882`）；修复日期 2026-12-10；涉及 `app/src/browser/{agent_pip,space_preview,agent_island,meeting,share,shared}.rs`、`app/src/browser.rs`、`app/src/window_chrome.rs`、`crates/gpui-cef/src/platform/cef/shared.rs`
- **根因**：`AgentPipWindow` 覆盖预览图未 `drop_image`；窗口更新期间 `cx.drop_image(img, None)` 跳过正在更新的当前窗口且 `FrameSlot::stale_cpu` 仅存 1 帧；`AgentIslandWindow` 每帧重配玻璃层且隐藏后无限轮询；`CallWindow`/`SharePicker` 缺释放监听且 `window_chrome::COVERS` 存裸指针。
- **修复**：`AgentPipWindow`、`space_preview`、`shared` 与 `browser` 统一通过 `cx.defer` 延迟驱逐 `sprite_atlas` 纹理并校验空间存活；`FrameSlot::stale_cpu` 改为 `Vec`；`AgentIslandWindow` 缓存主题配置并在隐藏时停轮询/停动画；`CallWindow`/`SharePicker` 补齐释放清理，`window_chrome` 改用 `NSUserInterfaceItemIdentifier` 查找子视图。
- **验证**：`just test` + `just smoke`（23 ok）+ `just verify --leak`（12 ok，`cycle-leak-probe` 6 轮 RSS `1260.4 -> 1260.4 MB`，delta `+0.0 MB`）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-010"></a>
## BUG-010：`idle.rs` 归档与冻结竞态/30s 抖动、`Level::Warning` 误杀音频及标签关闭清理遗漏

- **状态**：`已修复`（`6307882`）；修复日期 2026-12-10；涉及 `app/src/browser/idle.rs`、`app/src/browser.rs`、`app/src/downloads.rs`
- **复核补修**（2026-12-10）：`c2b7099` 让 `Warning` 下被询问的标签在下一次巡检未回答即休眠，但询问在内存通知到达时发出，可能仅在巡检前几毫秒，有未保存内容的页面来不及回答就被卸载。现在每个压力询问记下发出时间，至少给 `PRESSURE_ANSWER_WINDOW`（10s）回答，未到期的留到下一次巡检并继续接受回答（`split_pressure_asks`，测试 `pressure_ask_just_before_a_look_waits_for_its_answer`）。
- **根因**：`tend_idle_tabs` 同 tick 先 `ask_if_idle` 解冻又立即 `freeze_tab`，且回答 `"true"` 的标签每 30s 抖动；`Level::Warning` 未保护 `playing_audio` 却放过已结束 Agent Space；`archive_tabs`/`clear_unpinned`/`delete_space` 漏清关联状态；`Downloads::List` 漏判瞬时终态且内存中无界增长。
- **修复**：`to_freeze` 排除 `idle.asked` 并引入 `300s` `BUSY_BACKOFF`；`stays_awake()` 保护 `playing_audio`，`Level::Warning` 纳入空闲 Agent Space；`sleep_tab`/`on_idle_answer` 补齐异步前二次校验；抽离 `teardown_tab_page` 并限制 `self.closed`/`recent_cleared_urls`/`Downloads::List` 内存上限。
- **验证**：`just test`（含 `idle`/`browser`/`downloads` 新单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-011"></a>
## BUG-011：分屏多窗格跨 Space 污染、关闭活动窗格白屏与 `Cmd+9`/拖拽/全屏/Little 窗口状态机缺陷

- **状态**：`已修复`（`9e932bb`）；修复日期 2026-12-10；涉及 `app/src/browser/{split,tabdrag,fullscreen,little,session,links}.rs`、`app/src/browser.rs`
- **根因**：`Splits.layout`/`extra_panes` 为窗口全局状态致跨 Space 污染；`remove_from_split` 先删后算 `base_pair_in_view()` 致白屏；`Splits::together`/`agent_split_join` 漏隐藏原生视图；`Cmd+9` 按 `tabs().len()` 索引更短的 `sidebar_order()`；`fullscreen`/`tabdrag`/`little`/`links` 存在过渡定时器、置顶分区与 `NO_TAB` 挂靠漏洞。
- **修复**：`Splits` 改为按 `space_id` 隔离多窗格布局；`remove_from_split` 先算回退并经 `activate()` 切换；`Cmd+9` 改用 `sidebar_order().last()`；统一 `close_tab`/`tear_off`/`fullscreen`/`tabdrag`/`little`/`links` 守卫与清理。
- **验证**：`just fmt-check && just clippy && just test`（含 `split`/`fullscreen`/`browser` 新单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-012"></a>
## BUG-012：WAL Cookie 库只读导入失败、导入并发下标越界/死锁、Profile 切换漏迁 Favorites 与 `CloneSpace` 误删在用目录

- **状态**：`已修复`（`9e932bb`）；修复日期 2026-12-10；涉及 `app/src/browser_import/{cookies,history,firefox,plan,tests,../browser_import}.rs`、`app/src/browser/{import,profiles,agent}.rs`、`app/src/sync.rs`
- **复核补修**（2026-12-10）：`9e932bb` 迁走标签后 `SpaceControl::drop` 仍立即 `remove_dir_all`，而 CEF 异步关闭浏览器，目录可能仍在使用；切换 profile 模式时也直接删旧 clone 目录；修复方案中的启动清理未实现。现在 clone 目录经 `profiles::retire_clone_folder` 宽限 10s 后删除，切换模式时仍有标签在用则不删；启动时 `sweep_orphan_clone_folders` 删除创建进程已不在的 `agent-clone-*` 目录（测试 `sweep_removes_only_clone_folders_of_processes_that_are_gone`、`clone_profile_in_use_only_counts_tabs_on_that_clone`）。首版启动清理在 `cef.start` 之前启动，与 `cef_initialize` 并发删除 profile 目录下的文件，使有残留 clone 目录时 Sedna 无法启动（`cef_initialize() failed`）；已改为在引擎启动成功后再清理，交给已在运行实例的启动不会清理。
- **根因**：`read_cookie_db` 以只读打开 WAL 副本且未过滤容器/CHIPS 分区字段；`SpacePlan::target` 存易失 `Vec` 下标且 `IMPORTING` 缺 RAII 保护；`set_space_profile` 漏迁 `favorites`；`CloneSpace` 保留标签后直接 `remove_dir_all` 删掉在用临时目录；`sync::parse` 未过滤控制字符 `profile`。
- **修复**：`read_cookie_db` 改用读写副本并过滤 `originAttributes`/`top_frame_site_key`；`SpacePlan::target` 改为稳定 `space_id` 并引入 `ImportGuard`；`set_space_profile` 与 `CloneSpace` 保留路径同步迁移标签/Favorites；`sync::parse` 校验 `sanitize_profile`。
- **验证**：`just test`（含 WAL Cookie/分区/NULL 标题/`ImportGuard`/Arc/Profile 单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-013"></a>
## BUG-013：Agent `FastRouter` 绕过暂停/线程池饿死/路由错乱、持久任务泄漏与 `Page::attach_with_ffi` 线程泄漏

- **状态**：`已修复`（`c1a3254`）；修复日期 2026-12-10；涉及 `app/src/agent/{fast_router,tools,page,server,mod,snapshot,pinned_context}.rs`、`app/src/browser/agent.rs`、`app/src/page_scripts/agent_renderer.js`
- **根因**：`agent_stop`/`toggle_agent_pause`/`hand_off` 未同步更新 `FastConn::paused`；全应用共享 4 个 `agent-fast-*` 线程且 `Page::eval` 不检查取消标记；`page_of` 对显式 `tab` 覆盖 `active_tab`、`agent_enters` 切空间未刷新 `fast_router`、热路径抢跑在途慢路径；`task_create`/`task_claim` 未先分离旧工作区且 UI 关闭分离任务 Space（`connection == 0`）未清理 `Agents::tasks`；`Page::attach_with_ffi` 存在 TOCTOU 重复起线程、`batch`/iframe 丢失 `frame_id` 或发射幻影 ref、`pinned_context` 缓存错误文案、`agent_renderer.js` 缺少 `WeakRef` 清扫与观察器拆卸。
- **修复**：同步 `set_agent_paused` 并为 `FastRouter` 增加 `busy_workers` 池满回退与 per-connection `slow_pending` RAII 屏障；修复 `start_connection` 失败清理、`on_agent_space_closed` 按 `space_id` 清理 `Tasks`、`agent_enters`/`attach_space_for_connection` 重置、`detach_current_workspace` 与 `page_of` 显式标签守卫；引入 `Page::attach_with_ffi` 单飞锁、`eval_cancellable`、`run_renderer_tx_with_frame`、`screenshot_with_session`、iframe 预算/密钥字段检查、`pinned_context` 非错误缓存与 `agent_renderer.js` `FinalizationRegistry` + `pagehide`/detach teardown。
- **验证**：`just fmt-check && just clippy && just test` + `just bundle && just smoke`（23 ok）+ `just verify --leak`（12 ok，RSS `1259.6 MB -> 1259.6 MB`，delta `-0.1 MB`）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-014"></a>
## BUG-014：`sedna` CLI/MCP 取消与断连竞态、QuickJS 转换器语法错误、`sedna record` 失效与 `wait.conditions` 契约漂移

- **状态**：`已修复`（`c1a3254`）；修复日期 2026-12-10；涉及 `crates/orbit-agent/src/{mcp,client,tools,protocol,record,doctor,bin/orbit}.rs`、`crates/orbit-agent/src/script/{transform,sdk.js,sdk.d.ts,runtime,session_host}.rs`、`crates/orbit-agent/assets/SKILL.md`
- **根因**：`mcp.rs` 延迟注册 `in_flight` 导致即时 `notifications/cancelled` 竞态丢弃、持锁跨 `Client::connect` 且无 `id` 非法请求缺少 `-32600` 响应；`client.rs` 的 `open`/`waiting` 分锁致断连漏唤醒且 `should_auto_launch` 受 `ORBIT_DEV_AGENT_SOCKET` 污染、`/usr/bin/open` 产生僵尸子进程；`transform.rs` auto-return 注释末尾缺换行、`rewrite_fn_decl` 缺分号且破坏提升、`extract_object_prop_binding` 误匹配三元 `:`；`runtime.rs` 缺原子中断标记、NUL 守卫、`_pending` 清理、未捕获 Promise 跟踪与空闲 TTL 重启；`session_host.rs` 先释放 `flock` 后写 `.meta`；`wait.conditions`、`sdk.js`、`sedna record`（未调 `take_over` 且读 `active`）、`sedna run` 丢弃 `out.image` 与提示文案漂移。
- **修复**：`mcp.rs` 同步注册 `in_flight`、解锁连接、`subscribe: false` 与 `-32600`/`id: null`；`client.rs` 合并 `WaitingState` 锁与 `AUTO_LAUNCH_LOCK`、基于 `default_profile_dir()` 判定自动拉起、`/usr/bin/open` `Stdio::null()` + `.status()` 回收并探测 `cli.sock`；`cli.rs` 将 `resolve_cli_choice` 移出主线程；修复 `transform.rs`、`runtime.rs`、`session_host.rs` 并对齐 `wait.conditions`（`kind`）、`sdk.js`/`sdk.d.ts`、`sedna record`/`run` 图像输出及 `SKILL.md`。
- **验证**：`just fmt-check && just clippy && just test`（含 `transform`/`runtime`/`mcp`/`client`/`protocol`/`docs_tools`/`cli_dx` 单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-015"></a>
## BUG-015：扩展 Hub 死窗口锁死安装、弹窗误关与跨 Profile 侧边栏残留、`shim.js` 破坏 `lastError` 及更新检查无超时

- **状态**：`已修复`（`9e932bb`）；修复日期 2026-12-10；涉及 `app/src/browser/extensions.rs`、`app/src/browser/extensions/{windows,menus,updates}.rs`、`app/src/extensions/{shim,host}.js`、`app/src/extensions.rs`
- **根因**：`Hub::windows` 仅在 `extensions` 非空时清理致安装/聚焦锁死；`PopupWindow` 激活监听未校验窗口 ID 且缺释放清理；跨 Profile 切换未隐藏旧侧边栏；`MENUS`/快捷键跨 Profile 混用；`shim.js` `failWith` 破坏 `lastError` accessor、`host.js` `seen` 无界；`ureq` 无超时可锁死 `checking_updates`。
- **修复**：入口清理死窗口与观察器句柄；`PopupWindow` 按 `window_id` 精确关闭并加 `on_release`；跨 Hub 隐藏非当前 Profile 侧边栏；`MENUS`/快捷键按 Profile 隔离聚合；修复 `shim.js`/`host.js` 并为 `ureq` 配置超时与原子 staging 路径。
- **验证**：`just test`（含 `popup_matches_window`/`MENUS` 分区/staging nonce/`sidePanel` 单测）+ `just smoke`（23 ok）+ `just verify`（11 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-016"></a>
## BUG-016：GPUI 主界面交互与视觉缺陷（Emoji 框失焦、浅色 `Graphite` 光标不可见、Hub 状态点偏色、`TextInput` 无横向滚动、`TRACKED_PARENTS` 丢悬停与 `SiteInfo` 错位）

- **状态**：`已修复`（`627e749`）；修复日期 2026-12-10；涉及 `app/src/browser/{space_dialog,hub,site_info,rename}.rs`、`app/src/{style,command_bar,text_input,ui}.rs`、`crates/gpui-cef/src/platform/cef/native.rs`
- **根因**：`space_dialog.rs` 外层拦截鼠标事件未在 Emoji 输入框阻断冒泡；`SpaceTheme::glow()` 忽略 `is_dark()` 致浅色 `Graphite` 对比度低；`hub.rs` 将 24-bit RGB 传入期望 32-bit RGBA 的 `status_dot`；`TextInput` 缺 `scroll_offset_x`、`character_index_for_point` 坐标基准错误、程序性改文未清 `marked_range`/`completion`，`rename.rs` 未在 IME 组合态跳过 Enter/Esc；`TRACKED_PARENTS` 裸指针缓存发生 ABA 误判；`SiteInfo` 硬编码旧左侧 `(10, 86)` 且无滚动。
- **修复**：Emoji 搜索框补全 `on_mouse_down` `stop_propagation()` 与聚焦；`SpaceTheme::glow()` 改为 `glow_for_mode(is_dark())`；`ui::rgb_to_rgba` 转换 Hub 状态点颜色；`TextInput` 新增 `scroll_offset_x`、修正点击命中与状态清理并在 `rename.rs` 尊重 IME 组合态；`native.rs` 移除 `TRACKED_PARENTS` 改查 `[parent trackingAreas]`；`site_info.rs` 按地址栏动态锚定并钳制窗口边界与 `overflow_y_scroll()`。
- **验证**：`just fmt-check && just clippy && just test`（含对比度/`TextInput` 横向滚动/`SiteInfo` 锚点/`trackingAreas` 单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-017"></a>
## BUG-017：内置网页与悬浮层缺陷（`welcome` 缺样式与切语言覆写、`SettingsWindow` 越界/不刷新、`AgentPip` 遮挡与串帧、`hint_mode` 盲区与偏移）

- **状态**：`已修复`（`627e749`）；修复日期 2026-12-10；涉及 `app/src/extensions/{welcome.html,welcome.css,welcome.js,settings.js}`、`app/src/browser/{settings_window,agent_pip}.rs`、`app/src/page_scripts/hint_mode.js`
- **根因**：`welcome.css` 缺失 `.guide`/`.drop` 样式，`welcome.js` 切换语言重跑 `applyI18n` 覆写扫描状态且完成后未复位 `importing`；`settings_window.rs` 未钳制 `visible_bounds()`、`settings.js` 未随 Space 广播刷新 `#agent-spaces` 且校验前清空输入；`agent_pip.rs` 用 `display.bounds()`、硬编码英文状态并缺异步解码代次校验；`hint_mode.js` 未遍历同源 iframe、缺 `scroll`/`resize`/`blur` 清理与 `<html>` 变换补偿。
- **修复**：补齐 `welcome.css` `.guide`/`.drop` 样式并修复 `welcome.js` 语言切换状态与 `importing` 复位；`settings_window.rs` 钳制 `visible_bounds()`，`settings.js` 刷新 `#agent-spaces` 并先校验再清空输入；`agent_pip.rs` 改用 `visible_bounds()`、结构化本地化状态枚举与 `(space_id, capture_gen)` 防串帧守卫；`hint_mode.js` 支持同源 iframe 遍历、事件清理与 `<html>` 变换补偿。
- **验证**：`node --check` + `just fmt-check && just clippy && just test`（含 `clamp_bounds_to_visible`/`is_capture_current` 单测）+ `just smoke`（23 ok）+ `just verify --leak`（12 ok）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

<a id="bug-018"></a>
## BUG-018：CI/打包/跨平台与测试基建缺陷（Nightly 缺 `--skip-preflight`、开源声明漏 `sedna` 依赖、Windows 管道缺 Owner 校验与 `SetTimer` 饿死）

- **状态**：`已修复`（`627e749`）；修复日期 2026-12-10；涉及 `.github/workflows/nightly.yml`、`xtask/src/{notices,bundle,preflight}.rs`、`crates/orbit-agent/src/socket.rs`、`crates/gpui-cef/src/platform/cef/pump.rs`、`scripts/{backup-profile.sh,symbolize-crash.sh,smoke_test.py,test_verify_and_scripts.py,agent_harness_pkg/verify.py}`、`justfile`
- **根因**：`nightly.yml` 缺 `--skip-preflight`；`notices::shipped` 仅遍历 `orbit-browser` 遗漏 `orbit-agent` 依赖；`bundle.rs` 原地覆盖 Mach-O 易致 Apple Silicon vnode 缓存失效；Windows 命名管道缺用户 SID 隔离与服务端 `OWNER_SECURITY_INFORMATION` 校验，Windows `pump.rs` `SetTimer` 可被高频调度推迟饿死；`backup-profile.sh`/`symbolize-crash.sh`/`justfile` 残留旧路径与平台假定，`verify.py` 存在 20ms 硬超时、掩盖异常的 `finally` 与全局扫描 `__session-host` 误报。
- **修复**：`nightly.yml` 补 `--skip-preflight`；`notices::shipped` 合并 `orbit-browser` 与 `orbit-agent` 依赖；`bundle.rs` 原子替换 Mach-O 刷新 inode；`socket.rs` Windows 分支按用户 SID 隔离命名管道并校验服务端 Owner SID；`pump.rs` 引入 `TimerDeadline` 仅在 `wanted < next_fire` 时重设 `SetTimer`；修复 `backup-profile.sh`（删 `*.sock`）、`symbolize-crash.sh`、`justfile`、`smoke_test.py` 与 `verify.py`（500ms 确定性轮询、非掩盖 `finally`、隔离态进程扫描）。
- **验证**：`just fmt-check && just clippy && just test`（含 `xtask`/`socket`/`pump` 单测与 80 项 Python 契约测试）+ `just bundle && just smoke`（23 ok）+ `just verify --leak`（12 ok，RSS `1262.8 MB -> 1263.2 MB`，delta `+0.5 MB`，`orphan_session_hosts=0`）。
- **完整排查记录**：`git show 05fbd6c:docs/bugs.md`

---

## 2026-12-12 排查范围

本轮检查基于 `b266ab6` 上的本地工作树。BUG-019 至 BUG-024 使用 `just bundle` 生成的开发包、隔离的临时 HOME 和本地测试页。浏览器和 CLI 的 SHA-256 前 12 位分别为 `fc2cc1eb0217` 和 `6f8ff635619d`。BUG-025、BUG-026 直接运行了 Rust 映射或存储逻辑。标注“静态追踪”的条目尚未通过 macOS 原生窗口操作复验。

同一开发包上，现有的 `agent-form-fill`、`agent-playwright-aliases` 和 `agent-page-reading` 三项检查均通过。另用本地页面测试 BUG-019 至 BUG-024 的边界情况，每项执行两次，结果一致。表单通过 `preventDefault()` 和本地计数器记录提交，没有向外发送数据。

<a id="bug-019"></a>
## BUG-019　混合表单遇错仍触发保存，回执却称未提交

- **状态**：`已修复`（`e63caa2`）；修复日期 2026-12-12；涉及 `crates/orbit-agent/src/script/sdk.js`、`crates/orbit-agent/tests/sdk_bugs.rs`
- **根因**：`Page.fill` 预先把字段写入 `filled`，普通字段批次失败后仅置位 `preBatchFailed`，未中止后续组合框操作与提交，回执却否定真实提交。
- **修复**：新增 `stepMeta` 与 `recordBatchResults` 按步骤结果登记 `filled`；默认 `stop_on_error: true` 时前批或组合框失败立即中止后续操作并跳过提交，`submitOk` 严格反映真实提交步骤结果。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`（5 passed）、`just test`、`just verify --only agent-form-fill`（ok）。

---

<a id="bug-020"></a>
## BUG-020　筛选表格行后，子定位器可能点击另一行

- **状态**：`已修复`（`e63caa2`）；修复日期 2026-12-12；涉及 `crates/orbit-agent/src/script/sdk.js`、`crates/orbit-agent/tests/sdk_bugs.rs`
- **根因**：`Locator.locator()` 拼接子选择器时丢弃了父级的 `_filters` 和 `index`。
- **修复**：`Locator` 改用链式 `_chain` 保存每段 `{ expr, filters, index }`，统一通过共享 `_evalLocatorChain` 逐段解析并限定子元素范围。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`、`just verify --only agent-playwright-aliases`（ok）。

---

<a id="bug-021"></a>
## BUG-021　文字筛选后集合只返回首项，空集抛异常

- **状态**：`已修复`（`e63caa2`）；修复日期 2026-12-12；涉及 `crates/orbit-agent/src/script/sdk.js`、`crates/orbit-agent/tests/sdk_bugs.rs`
- **根因**：集合读取在求值前先调用单元素标记逻辑，只取首项并在空集时抛错。
- **修复**：`_evalLocatorChain` 区分 `mode: "mark"`（操作定位）与 `mode: "read"`（完整集合读取），`count`/`all`/`allInnerTexts`/`allTextContents` 对 0/1/多项均返回准确结果且空集不抛错。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`、`just verify --only agent-playwright-aliases`（ok）。

---

<a id="bug-022"></a>
## BUG-022　组合框将精确选项误选为较早的部分匹配项

- **状态**：`已修复`（`e63caa2`）；修复日期 2026-12-12；涉及 `crates/orbit-agent/src/script/sdk.js`、`crates/orbit-agent/tests/sdk_bugs.rs`
- **根因**：组合框与自动补全在全局 `[role=option]` 中按子串取首项，未限定关联 listbox 且未优先完整匹配。
- **修复**：新增 `_resolveComboboxOption`，优先限定在触发器（及最近 `[role=combobox]` 祖先）`aria-controls`/`aria-owns` 指向的 listbox 内（显式 listbox 存在但为空时不回退全局），优先精确匹配，歧义或缺失时返回明确错误并写入 `not_filled`。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`、`just verify --only agent-form-fill`（ok）。

---

<a id="bug-023"></a>
## BUG-023　内存警告下开放式 Shadow DOM 中的文本草稿丢失

- **状态**：`已修复`（`3494344`）；修复日期 2026-12-12；涉及 `app/src/browser/idle.rs`、`scripts/agent_fixtures.py`、`scripts/agent_harness_pkg/verify.py`
- **根因**：`HAS_WORK_IN_IT` 探测脚本不穿透开放式 `shadowRoot`，且未校验 `checkbox`/`radio` 的 `checked !== defaultChecked`，导致开放式 Shadow DOM 中的未保存草稿在 `Warning` 内存压力下被误判为空闲并卸载。
- **修复**：新增递归 `rootBusy(root, shadowDepth)`（深度上限 8），遍历所有开放式 `shadowRoot` 并检查表单脏状态（排除 `hidden`）；在 `/sleep-shadow-draft` fixture 与 `tab-freeze-usability` 中增加常规 DOM 与开放式 Shadow DOM 双草稿对照验证。
- **验证**：`node -e` 7 项 mock-DOM 检查通过、`cargo test -p orbit-browser -- idle`（43 passed）、`just fmt-check && just clippy && just test`（全量 + 95 项 Python 契约测试通过）、`just smoke`（23 ok）、`just verify --only tab-freeze-usability`（ok）。

---

<a id="bug-024"></a>
## BUG-024　同源二级 iframe 更新文字时等待超时

- **状态**：`已修复`（`1ae8ade`）；修复日期 2026-12-12；涉及 `app/src/page_scripts/agent_renderer.js`、`scripts/agent_fixtures.py`、`scripts/agent_harness_pkg/verify.py`
- **根因**：`evaluateSingleWatchCondition` 与 `ensureWatchListeners` 只覆盖主文档（或直接子帧），漏掉嵌套同源二级 iframe 与动态替换/重载的 iframe。
- **修复**：新增循环安全的 `collectSameOriginFrameDocs(rootDoc, 3)` 与 `syncWatchFrameObservers()`，递归观察文档根并在所有 `iframe`/`frame` 挂载 `load` 监听（`teardownWatchListeners` 全量卸载清理）。
- **验证**：`node -e` mock-DOM 全量测试通过、16 项 Python 契约测试通过、`just verify --only agent-page-reading`（含一级/二级/动态替换 iframe `waitForText`）ok。

---

<a id="bug-025"></a>
## BUG-025　常用站点把页面标题当作目标网址

- **状态**：`已修复`（`4b89b9f`）；修复日期 2026-12-12；涉及 `app/src/browser/ntp.rs`、`app/src/ntp_store.rs`
- **根因**：`ntp.rs` 构造 `(url, title)` 元组，而 `ntp_store::resolve_shortcuts` 按 `(name, url)` 解包，导致带空格标题被过滤、单词标题变成 `https://<title>`。
- **修复**：引入具名结构体 `TopSite { name, url }` 与纯函数 `top_sites_from_history`，空/空白标题回退到 `display_host(&url)`。
- **验证**：`cargo test -p orbit-browser -- ntp`（8 passed，含单词标题、带空格标题、路径/查询参数保留与空标题回退单测）、`just fmt-check && just clippy && just test`、`just smoke`（23 ok）。

---

<a id="bug-026"></a>
## BUG-026　另一窗口修改主题会覆盖刚保存的快捷方式

- **状态**：`已修复`（`4b89b9f`）；修复日期 2026-12-12；涉及 `app/src/browser/ntp.rs`、`app/src/ntp_store.rs`、`app/src/main.rs`
- **根因**：每个 `BrowserWindow` 各自缓存一份 `NtpPrefs`，修改任一字段均整份覆写同一文件，导致多窗口相互覆盖较新字段。
- **修复**：新增全局共享实体 `NtpPrefsStore`（在 `main.rs` 初始化，窗口通过 `cx.observe` 订阅刷新），`NtpPrefsStore::update` 复用 `update_ntp_prefs_at` 先读最新磁盘状态再按字段合并并原子写回。
- **验证**：`cargo test -p orbit-browser -- ntp`（含 `update_ntp_prefs_at_merges_multi_window_updates` 跨窗口合并单测）、`just fmt-check && just clippy && just test`、`just smoke`（23 ok）。

---

<a id="bug-027"></a>
## BUG-027　私密窗口空白页读取普通历史，快捷方式写回共用配置

- **状态**：`已修复`（`4b89b9f`）；修复日期 2026-12-12；涉及 `app/src/browser/ntp.rs`、`app/src/browser.rs`、`app/src/ntp_store.rs`
- **根因**：私密 Space 的 `profile: None` 被映射到 Main；NTP 空白页与侧栏最近列表未区分 `is_private()` 直接读取普通历史/归档与主档案 Favicon 磁盘缓存，快捷方式读写共用 `ntp_prefs.json`。
- **修复**：私密窗口 NTP 改用仅驻留内存的 `private_prefs`（默认 `show_resume: false`），跳过 `History::global` 与 `load_cached_favicon`；`collect_recent_candidates` 在私密窗口仅返回会话内 `self.closed`，跳过全局 `archive` 与 `History`。
- **验证**：`cargo test -p orbit-browser -- ntp` 与 `recent`（含 `private_ntp_prefs_and_history_stay_isolated_from_shared_disk_state`、`private_recent_candidates_excludes_archive_and_history`）、`just fmt-check && just clippy && just test`、`just smoke`（23 ok）。

---

<a id="bug-028"></a>
## BUG-028　⌘T 实际打开搜索引擎首页，与命令栏引导不符

- **状态**：`已修复`（`eed8f03`）；修复日期 2026-12-12；涉及 `app/src/browser.rs`、`app/src/browser/ntp.rs`、`app/src/extensions/settings.js`、`README.md`
- **根因**：`NewTab`（`⌘T`）直接打开默认搜索引擎首页，而文档与设置文案引导用 `⌘T` 打开命令栏。
- **修复**：按主流 Chrome 交互统一：新增 `NEW_TAB_URL = "orbit://newtab"`，`⌘T` 与 `+` 创建未加载的 NTP 标签页并聚焦 NTP 搜索框（`activate` 合并共用收尾逻辑避免重复），隐藏原始协议名显示为“新标签页/New Tab”，从 NTP 或命令栏导航原地复用该标签；同步把命令栏提示改为 `⌘L` / `⌘K`。
- **验证**：`cargo test -p orbit-browser -- new_tab`、`just fmt-check && just clippy && just test`、`just smoke`（23 ok）。

---

<a id="bug-029"></a>
## BUG-029　对话框提示文案与断言不一致，阻断 just test

- **状态**：`已修复`（已在 `origin/main` 同步）；核实日期 2026-12-12；涉及 `app/src/agent/replies.rs`
- **根因**：提示文案更新为 `page.dialog(true)` / `page.once(...)` 后旧单测断言未同步。
- **修复**：`origin/main` 已将 `dialog_message_names_the_dialog_and_the_way_out` 断言与新文案对齐。
- **验证**：`just test` 全量通过。

---

<a id="bug-030"></a>
## BUG-030　README 中 Slim 工具数量前后不一致

- **状态**：`已修复`（`eed8f03`）；修复日期 2026-12-12；涉及 `README.md`、`crates/orbit-agent/tests/docs_tools.rs`
- **根因**：`README.md` 命令参考仍写 `Slim, 7-tool`，且 `docs_tools.rs` 未校验 Slim/Micro 工具数量。
- **修复**：更新 `README.md` 为 `Slim, 3-tool`，并在 `docs_tools.rs` 新增 `docs_quote_real_slim_and_micro_tool_counts` 动态校验 Slim/Micro 数量并拦截过期 `7-tool`。
- **验证**：`cargo test -p orbit-agent --test docs_tools`（5 passed）。

---

<a id="bug-031"></a>
## BUG-031　顶部标签模式没有原生网页操作提示的显示位置

- **状态**：`已修复`（`eed8f03`）；修复日期 2026-12-12；涉及 `app/src/browser.rs`、`app/src/browser/top_tabs.rs`
- **根因**：原生网页模式下 Toast 仅渲染在侧栏底部并关闭浮层；顶部标签模式隐藏侧栏后无任何显示槽位。
- **修复**：新增纯函数 `ToastPlacement` / `toast_placement(has_toast, windowed, top_tabs)`，在顶部标签栏模式为原生网页渲染紧凑的 `top-strip-toast` 药丸，保证每种布局下恰好显示一次。
- **验证**：`cargo test -p orbit-browser -- toast`、`just fmt-check && just clippy && just test`、`just smoke`（23 ok）。

---

<a id="bug-032"></a>
## BUG-032　切换或删除 Space 与空间概览竞态导致原生网页穿透盖住 Spaces Overview

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/browser/spaces_overview.rs`
- **根因**：`activate()` 未检查 `self.spaces_overview`，休眠标签延迟激活定时器和删/切 Space 会直接 `set_hidden(false)` 并抢走 `Esc` 焦点；进入概览时也未兜底隐藏全部已加载的原生网页视图。
- **修复**：新增 `webview_should_be_hidden(crashed, spaces_overview)` 并在 `activate()` 强守隐藏与焦点不变量；延迟激活回调补 `!this.spaces_overview` 检查；`enter_space_at`/`step_space` 在概览态先关闭概览；`enter_spaces_overview_now` 兜底隐藏所有已加载 windowed webview（保留后台 OSR）；`close_spaces_overview` 在 `active.is_none()` 时补唤醒活动标签。
- **验证**：`cargo test -p orbit-browser -- webview_should_be_hidden` 及全量检查。

---

<a id="recheck-2026-12-13"></a>
## 2026-12-13 双版本复核

本地工作树基于 `b266ab6`，含未提交改动，落后 `origin/main` 的 `d7b3085`（v0.3.9）28 个提交。BUG-019 至 BUG-031 的索引状态对应本地工作树。远端已针对这 13 项做了修复，另有 BUG-032 的触发路径仍在。以下区分实际操作与代码检查。

| 编号 | 本地工作树或现有开发包 | v0.3.9 独立构建与复核 |
|---|---|---|
| 019–022 | 本地测试页复现误提交、点错行、计数错误和错选城市 | `e63caa2` 后，缺字段未提交、点中 Amy、筛选返回 2 项且空集为 0、精确选中 York。两轮均通过 |
| 023 | 内存警告后 Shadow DOM 文本框草稿丢失 | `3494344` 后普通和开放式 Shadow DOM 文本框均保留草稿，另见 BUG-035 |
| 024 | 同源二级 iframe 首次等待超时 | `1ae8ade` 后一至三级首次等待均命中，替换子帧后命中。逐项核对了 `happened`，另见 BUG-038、039 |
| 025–026 | 运行 Rust 映射与存储逻辑，标题 Docs 成为 `https://Docs`，另一窗口改主题后快捷方式从 1 条变为 0 条 | `4b89b9f` 后标题、网址映射和跨窗口字段合并测试通过，另见 BUG-036 |
| 027 | 静态检查仍见共用历史与配置读写 | `4b89b9f` 后私密窗口偏好、历史和最近记录隔离测试通过 |
| 028、031 | 静态检查仍打开搜索引擎首页，顶部标签缺少原生页面提示区 | `eed8f03` 后 ⌘T 打开内置新标签页并聚焦搜索，顶部有提示位置。核对代码、新标签页与提示布局单测，未实按快捷键或目测原生窗口 |
| 029 | 对话框断言已通过 | `702c860` 的提示与断言通过验证 |
| 030 | `README.md:185` 仍写 Slim 为 7 个工具 | `eed8f03` 后修正为 3 个，工具数量契约测试通过 |
| 032 | 静态检查仍见 `app/src/browser.rs:1949–1957,2839,2970` | `app/src/browser.rs:1991–1999,2912,3044` 的两条触发路径均在[后续浏览器复核](#native-2026-12-13)中复现 |

两边的 `just test` 都通过。本地通过 1,729 项 Rust 测试和 107 项 Python 测试，v0.3.9 通过 1,731 项 Rust 测试和 95 项 Python 测试。浏览器用例逐个使用隔离的临时 HOME 与本地页面，表单阻止实际提交并记录事件。本地现有开发包的浏览器与 CLI 的 SHA-256 前 12 位为 `fa6b664ac49d` 和 `ab330b4a4395`，远端源码独立构建为 `395b2e3a7a65` 和 `5af1a67fc728`。以下 BUG-033 至 BUG-040 均在 v0.3.9 验证，行号对应 `d7b3085`。

<a id="bug-033"></a>
## BUG-033　组合框的关联列表尚未挂载时，误选其他列表中的同名项并提交

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `crates/orbit-agent/src/script/sdk.js`
- **根因**：`_resolveComboboxOption` 把声明了 `aria-controls`/`aria-owns` 但尚未挂载的 ID 过滤掉后退回全文档查找，误点其他列表中的同名项并触发提交。
- **修复**：只要声明了关联 ID 就严禁退回全文档查找；容器未挂载或选项为空时返回 `{ pending: true }`，交由 `_waitForComboboxOption` 有限轮询，超时报错且禁止提交。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`（9 passed）。

---

<a id="bug-034"></a>
## BUG-034　`last().all()` 将最后一项替换成第一项，导致点击错误

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `crates/orbit-agent/src/script/sdk.js`
- **根因**：`Locator.prototype.all()` 计算出长度 1 后调用 `this.nth(0)`，覆盖了末段原有的 `-1`/指定索引。
- **修复**：末段已含显式索引时，命中直接返回 `[this]`，未命中返回 `[]`。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`（9 passed）。

---

<a id="bug-035"></a>
## BUG-035　仅修改原生下拉框时，标签休眠后丢失未提交的选择

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser/idle.rs`
- **根因**：`HAS_WORK_IN_IT` 的 `rootBusy` 仅检查 `textarea, input`，漏检原生 `<select>`。
- **修复**：新增 `selectChanged`（覆盖 `disabled`、`multiple`、显式 `defaultSelected` 与无默认属性时首个非禁用项），并纳入 `rootBusy`（同步覆盖开放式 Shadow DOM）。
- **验证**：`cargo test -p orbit-browser -- has_work_in_it` 及 `just verify --only tab-freeze-usability`。

---

<a id="bug-036"></a>
## BUG-036　另一窗口删除前一项后，编辑快捷方式会覆盖下一项

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser/ntp.rs`、`app/src/ntp_store.rs`
- **根因**：`ShortcutModalState` 保存了打开弹窗时的数组下标 `editing_custom_index`，并发删除前项后下标漂移指向下一项。
- **修复**：为 `NtpShortcut` 增加稳定非零 `id`（加载与变更时通过 `ensure_shortcut_ids` 自动迁移旧数据），弹窗改存 `editing_shortcut_id` + `original_shortcut`；抽离 `apply_shortcut_edit` 按 ID 更新并在目标已删除或被修改时返回 `Deleted`/`Conflict`、保留弹窗提示重新打开；删除快捷方式也改为按 `custom_id` 移除。
- **验证**：`cargo test -p orbit-browser -- ntp` 及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-037"></a>
## BUG-037　`nth()` 等待忽略索引，不存在的第五项被判定可见

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `crates/orbit-agent/src/script/sdk.js`
- **根因**：`Locator._isSimple()` 未排除带 `index` 的单段定位器，导致 `waitFor()` 走快捷分支丢掉了 `nth`。
- **修复**：在 `_isSimple()` 中要求 `index` 为空，使带索引定位器统一走 `_evalLocatorChain` 完整链式求值。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`（9 passed）。

---

<a id="bug-038"></a>
## BUG-038　同源 iframe 中的文字能等到，随后 `read()` 却读不到

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/agent/page.rs`
- **根因**：`Page::read()` 仅读取顶层 `document.body.innerText`，与 `waitForText` / `sdk.js` 的同源子帧范围不一致。
- **修复**：抽离 `PAGE_READ_JS` 递归读取顶层及同源 `iframe`/`frame`（深度 3、`Set` 防环、捕获跨域异常、`\n\n` 拼接），并在 `format_read_output` 保留 `MAX_READ` 截断。
- **验证**：`cargo test -p orbit-browser -- page_read_js` 及 `just verify --only agent-page-reading`。

---

<a id="bug-039"></a>
## BUG-039　`agent-page-reading` 在 iframe 等待超时时仍通过

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `scripts/agent_harness_pkg/verify.py`、`scripts/test_verify_and_scripts.py`
- **根因**：`check_agent_page_reading` 丢弃三次 `waitForText` 返回值并硬编码 `iframeWaitOk: true`。
- **修复**：逐项返回 `w1`/`w2`/`w3` 与替换后 `iframeText = await p.read()`，由纯函数 `_validate_iframe_reading(out)` 严格校验三个等待标记及预期/旧文本。
- **验证**：`python3 -m unittest scripts/test_verify_and_scripts.py`（17 passed）及 `just verify --only agent-page-reading`。

---

<a id="bug-040"></a>
## BUG-040　自动补全只等 80 ms，正常的延迟候选被报为不存在

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `crates/orbit-agent/src/script/sdk.js`
- **根因**：`_runOneComboboxOp` 对自动补全仅固定休眠 80 ms 后解析一次。
- **修复**：抽离 `_waitForComboboxOption`，对自动补全与组合框统一执行有界轮询（最长 1500 ms、间隔 50 ms），遇非 `pending` 错误立即终止，超时仍禁止提交。
- **验证**：`cargo test -p orbit-agent --test sdk_bugs`（9 passed）。

---

<a id="native-2026-12-13"></a>
## 2026-12-13 浏览器功能复核

以远端 `main` 的 `d7b3085`（v0.3.9）为准。以下行号对应原提交，可用 `git show d7b3085:app/src/browser.rs` 等命令查看。BUG-041 至 BUG-049 按触发原因合并登记。

- **验证环境** 在独立源码副本上先构建原版，再为测试临时接入 GPUI 按键派发、窗口操作和只读状态采样。通过 `OrbitAppRunner` 启动真实 macOS GPUI + CEF 实例，每次使用独立临时 HOME、本地测试页和私有套接字。涉及菜单和确认框的操作调用相应处理函数，未逐一用鼠标点按。
- **会话验证** 使用浏览器写出的 `session.json` 和 `ui-preferences.json` 启动新实例，只把会话的 `clean_exit` 设为真以模拟正常退出。未手工构造标签顺序或分屏关系。
- **BUG-032 追加验证** 进入概览后网页隐藏。分别触发切换空间、确认删除当前空间，待切换动画结束后，两个用例均读到 `spaces_overview=true` 且目标网页的 CEF 隐藏标志为假。退出概览后页面正常显示。已验证状态矛盾，未做像素比对。

<a id="bug-041"></a>
## BUG-041　右键关闭、批量清除等操作跳过网页离开确认，未保存的输入丢失

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/browser/page_requests.rs`、`app/src/browser/leaving.rs`、`app/src/browser/page_events.rs`
- **根因**：右键菜单/悬停移除直接调 `remove_tab`，批量清除和删空间直接拆页面，绕过了 `beforeunload` 离开确认。
- **修复**：新增 `CloseKind::{Close, Remove}` 与 `remove_tab_asking` 接入悬停移除与右键菜单；在 `leaving.rs` 抽离 `start_leaving_for_pages` 与 `BatchLeave` / `ask_batch_pages_to_leave` 接入 `clear_unpinned` 与 `delete_space`（若处于空间概览则先关闭概览以显示离开提示）。
- **验证**：`cargo test -p orbit-browser -- close_kind` / `leaving` 及全量检查。

---

<a id="bug-042"></a>
## BUG-042　普通网页与空白新标签分屏后，浏览器空闲时仍逐帧尝试加载

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser/split.rs`
- **根因**：分屏接受了无 `webview` 的空白新标签 `orbit://newtab`，`sync_split` 每帧判定缺视图并重复调用 `load_tab` + `cx.notify()`。
- **修复**：新增 `is_unloaded_ntp_tab` / `should_load_split_tab` 拦截全部新分屏入口（`split_with`、`toggle_split`、`set_layout_kind`、`add_to_split`、拖拽分屏、Agent 分屏），并在 `sync_split` 内对已存在的未加载新标签短路跳过。
- **验证**：`cargo test -p orbit-browser -- unloaded_ntp_tab` 及全量检查。

---

<a id="bug-043"></a>
## BUG-043　删除只含收藏的空间时提示没有标签，删除后也无法通过 ⌘⇧T 恢复

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`
- **根因**：`confirm_delete_space` 仅统计 `space.tabs.len()`，`delete_space_now` 清理 `removed.favorites` 时未写入 `push_closed`。
- **修复**：抽离 `delete_space_confirm_detail(tabs, favorites)` 同时列出标签与收藏数量及 `⌘⇧T` 恢复提示；在 `delete_space_now` 销毁收藏前同样调用 `self.push_closed(...)`。
- **验证**：`cargo test -p orbit-browser -- delete_space_confirm_detail` 及全量检查。

---

<a id="bug-044"></a>
## BUG-044　同一网址固定两次后，恢复会话丢失分屏并选错活动标签

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/session.rs`、`app/src/browser/session.rs`
- **根因**：`TabRef::Pin`/`Favorite` 仅保存网址，同网址出现两次时保存与恢复都命中第一条，导致左右窗格合并为同一 ID 被分屏忽略且活动页选错。
- **修复**：新增向后兼容的 `TabRef::PinAt(String, usize)` 与 `TabRef::FavoriteAt(String, usize)`（序号 0 仍序列化为 `Pin`/`Favorite` 兼容旧会话）；`browser/session.rs` 新增 `pin_tab_ref`/`favorite_tab_ref`/`find_restored_in_space` 按同空间同网址出现序号保存与还原。
- **验证**：`cargo test -p orbit-browser -- session split`（54 passed）及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-045"></a>
## BUG-045　新标签页共用搜索草稿和快捷方式编辑框，切空间仍会带过去

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/browser/ntp.rs`
- **根因**：每个窗口仅维护一份 `NtpState`，导致不同标签与空间的搜索词、下拉框、弹窗和抽屉互相串用。
- **修复**：将瞬态 UI 状态迁入按 `tab_id` 索引的 `NtpState::drafts: HashMap<u64, NtpTabDraft>`（保留偏好共享），暴露 `has_focused_field` 供 `in_a_field` 检查，并在导航离开、卸载、关闭、清除和删空间时调用 `remove_tab` 释放旧草稿。
- **验证**：`cargo test -p orbit-browser -- ntp` 及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-046"></a>
## BUG-046　在新标签页的搜索框里按 ⌘Z，会重新打开刚关闭的网页

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/text_input.rs`
- **根因**：`TextInput` 未处理 `Undo`/`Redo` 动作且 `in_a_field` 未覆盖 NTP 输入框，导致 `⌘Z` 冒泡到 `BrowserWindow::undo_close`。
- **修复**：为 `TextInput` 补齐 `undo_stack`/`redo_stack` 并绑定 `Undo`/`Redo`（栈空时也消费事件防止冒泡），同时在 `BrowserWindow::in_a_field` 中接入 `self.ntp.has_focused_field(window)`。
- **验证**：`cargo test -p orbit-browser` 及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-047"></a>
## BUG-047　固定或收藏空白新标签后，首次导航会改写固定网址

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/browser/ntp.rs`
- **根因**：`navigate_active_new_tab` 直接覆写 `tab.url`，破坏了固定项/收藏的原始返回地址与持久化来源。
- **修复**：抽离 `apply_new_tab_navigation(tab, url, is_favorite)`：固定项/收藏保留 `tab.url == "orbit://newtab"`，将目标写入 `tab.resume_url`；普通今日标签仍更新 `tab.url`；同步更新 `activate`/`Tab::title` 检查 `resume_url.is_none()`。
- **验证**：`cargo test -p orbit-browser -- new_tab`（5 passed）及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-048"></a>
## BUG-048　⌘⇧T 恢复标签后按 ⌘Z，同一次关闭会再次恢复

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/browser/session.rs`
- **根因**：`self.closed` 与 `self.undo_closed` 独立记录，两种恢复操作互不同步消费。
- **修复**：引入 `next_close_id`，以 `ClosedEntry { close_id, url, title }` 与 `ClosedTab.close_id` 共享同一关闭标识；`reopen_closed` 同步移除 `undo_closed` 中对应项并清理空批次与延迟图标，`undo_close` 同步从 `closed` 中移除已恢复批次的 ID。
- **验证**：`cargo test -p orbit-browser` 及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-049"></a>
## BUG-049　清除恰好一个后台标签后撤销，会抢走当前页焦点

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`
- **根因**：`undo_close` 用 `batch.len() == 1` 区分单关与批量清除，误把清除 1 个后台标签当成单页关闭并抢走焦点。
- **修复**：定义 `UndoBatchKind { CloseTab, ClearUnpinned }` 与 `UndoBatch { kind, tabs }`；仅当 `kind == CloseTab && tabs.len() == 1` 时聚焦恢复页，撤销 `ClearUnpinned` 无论项数均在后台恢复。
- **验证**：`cargo test -p orbit-browser` 及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-050"></a>
## BUG-050　前台启动在提前打开的窗口里 panic（`NtpPrefsStore` 尚未初始化）

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/ntp_store.rs`、`app/src/browser/ntp.rs`、`app/src/main.rs`、`scripts/smoke_test.py`
- **根因**：前台启动且没有别的实例在跑时，`launch` 先用 `open_ahead` 打开窗口，`BrowserWindow::bare` → `NtpState::new` 读取 `NtpPrefsStore` 全局状态；而 `NtpPrefsStore::init` 要到之后的 `finish_launch` 才执行，于是 panic `no state of type NtpPrefsStoreHandle exists`。smoke/verify 都带 `ORBIT_DEV_BACKGROUND=1` 启动，跳过了 `open_ahead`，所以没测出来。
- **修复**：去掉启动时的 `NtpPrefsStore::init`，改为 `NtpPrefsStore::get_or_init`：第一个需要它的窗口从 profile 读文件创建，之后都复用同一个实例，不再依赖启动顺序。smoke 新增最后一项 `foreground-launch`：不带 `ORBIT_DEV_BACKGROUND` 重启，断言日志里出现 `startup: windows opened ahead` 且没有 panic。
- **验证**：`just fmt-check && just clippy && just test`；`just smoke --only foreground-launch,crash-restore,quit-and-session-restore`（3 ok）；撤回修复后 `foreground-launch` 失败（exit 1）；全新 `HOME` 前台启动 20 秒存活、无 panic。

---

<a id="bug-051"></a>
## BUG-051　侧边栏顶栏出现两个一模一样的“收起侧边栏”图标，且布局切换按钮缺少悬停提示

- **状态**：`已修复`；修复日期 2026-12-13；涉及 `app/src/browser.rs`、`app/src/browser/top_tabs.rs`、`app/src/browser/pages.rs`
- **根因**：`render_titlebar` 同时放了 `sidebar` 与复用了相同图标且无 tooltip 的 `switch-to-top-tabs`，顶部标签栏右上角也挂了 `switch-to-sidebar`。
- **修复**：移除 `switch-to-top-tabs` 与 `switch-to-sidebar` 按钮，删除 `render_layout_switch_button` 与 `toggle_tab_bar_layout`，布局切换统一收敛至「设置 → 外观」；新增 `apply_tab_bar_layout_change` 并在 `pages.rs::change_setting`（`tab_bar_layout` / `reset_appearance`）切至 `Top` 时清理 `peeking`、`peek_task`、`sidebar_drag`。
- **验证**：`cargo test -p orbit-browser` 及全量检查；完整排查记录见 `git show 4e28be3:docs/bugs.md`。

---

<a id="bug-052"></a>
## BUG-052　清除标签等待确认时退出，未参与清除的页面会跳过离开确认

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/browser/leaving.rs`
- **根因**：`ask_pages_to_leave` 在已有检查进行时直接把退出请求追加到同一 `waiters`，未区分 `clear_unpinned`/`delete_space` 启动的子集检查与整窗退出检查，导致未参与子集的活动页跳过 `beforeunload`。
- **修复**：在 `Leaving` 中新增 `LeaveScope { Window, Subset }`、`active_pages: Vec<(u64, EntityId)>` 和 `cancel_epoch`；退出请求遇到运行中的 `Subset` 时先等待子集结束，若子集通过且未被取消，再经 `ask_pages_to_leave_excluding` 补问所有未包含的页面；`stop_asking_pages_to_leave` 递增 `cancel_epoch` 并中止两阶段检查。
- **验证**：`cargo test -p orbit-browser -- leaving` 及全量门禁。

---

<a id="bug-053"></a>
## BUG-053　删除空间等待确认时移入的标签会被一并关闭，未询问其中的草稿

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/browser.rs`
- **根因**：`delete_space` 仅询问发起时的页面，`delete_space_now` 按空间 ID 删除全部当前成员，等待期间移入或重载的新页面未经确认即被关闭。
- **修复**：提取 `space_live_pages` 与 `unapproved_page_keys` 并新增 `delete_space_after_asking(id, approved, ...)`；确认返回后重新核对所有未批准的 `(tab_id, entity_id)` 活页，有新增或更换实例则继续补问，全部批准后才执行 `delete_space_now`。
- **验证**：`unapproved_page_keys_filters_only_already_approved_pairs` 及全量门禁。

---

<a id="bug-054"></a>
## BUG-054　清除后台标签时点了离开，触发提示的页面却留下并抢走焦点

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/browser.rs`
- **根因**：`watch_page_requests` 为显示 `beforeunload` 提示会激活候选页，`clear_unpinned_now` 却再次用 `self.shows_tab(id)` 跳过该候选，导致点了“离开”仍被保留且抢走焦点。
- **修复**：`clear_unpinned` 记录发起时的 `origin_active`；`clear_unpinned_now` 不再以当前 `shows_tab(id)` 排除原候选，并在移除活动候选前清理分屏/`recent`/`last_active`/NTP 草稿，完成后经 `resolve_clear_unpinned_focus` 恢复至原活动页（或首个剩余标签）。
- **验证**：`resolve_clear_unpinned_focus_restores_origin_or_falls_back` 及全量门禁。

---

<a id="bug-055"></a>
## BUG-055　固定的新标签访问网页并休眠后，分屏仍把它当空白页

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/browser/split.rs`
- **根因**：固定新标签保留 `tab.url = "orbit://newtab"`，休眠时实际网址存入 `tab.resume_url`；`is_unloaded_ntp_tab` 只检查 `tab.url`，误将可唤醒的已访问固定页当成空白页拒绝分屏。
- **修复**：`is_unloaded_ntp_tab` 改为优先检查 `tab.resume_url.as_deref().unwrap_or(&tab.url)`，同时保留空白新标签页的分屏保护。
- **验证**：`unloaded_ntp_tab_is_detected_and_skipped_by_split_sync_loader` 及全量门禁。

---

<a id="bug-056"></a>
## BUG-056　两个没有标签的空间仍会共用新标签页搜索草稿

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/browser/ntp.rs`、`app/src/browser.rs`
- **根因**：`NtpState::active_key` 把所有 `active = None` 映射为同一个键 `0`，导致多个空空间共用一份 `NtpTabDraft` 与输入控件。
- **修复**：引入 `NtpDraftKey { Tab(u64), EmptySpace(u64) }`（含 `id_suffix` 隔离元素 ID）和 `remove_space`，按 `space.id` 隔离空空间草稿，并在 `delete_space_now` 删除空间时释放。
- **验证**：`ntp_draft_table_isolates_tabs_and_remove_tab_clears_state` 及全量门禁。

---

<a id="bug-057"></a>
## BUG-057　中文输入提交后撤销，会把未提交的拼音写回搜索框

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/text_input.rs`
- **根因**：组字过程中直接写入拼音，提交时以含拼音的 `content` 压入撤销栈，`unmark_text` 结束组字又未压栈，导致撤销把未提交拼音写回正文。
- **修复**：在 `TextInput` 中增加 `composition_undo: Option<UndoSnapshot>`，首次进入组字时保存组字前原文与选区，在 `replace_text_in_range` / `unmark_text` / 空标记结束时原子提交（未变化则不入栈），并在 `undo` / `redo` / `set_text` / `accept_completion` 时清理。
- **验证**：`text_input` 四项 IME 回归单测及全量门禁。

---

<a id="bug-058"></a>
## BUG-058　切到别的 App 或台前调度后台一段时间后切回，当前网页彻底卡死无响应，需刷新或重进

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `xtask/src/info_plist.rs`、`crates/gpui-cef/src/platform/cef/{mod,native,pump,shared}.rs`、`app/src/browser.rs`
- **根因**：① 主应用缺少 macOS App Nap 防护，后台/台前调度期间 `CFRunLoopTimer` 泵受压制；② 窗口激活及解除遮挡时未唤醒并重同步内嵌 CEF 视图，导致 Chromium 回收 GPU mailbox 后无法恢复帧同步；③ 窗口模式 `set_hidden(false)` 先发 `Page.setWebLifecycleState("active")` 而 `[NSView setHidden:NO]` 被延迟到下一帧 pump，且未检查 `execute_dev_tools_method` 返回值。
- **修复**：在 `Info.plist` 写入 `NSAppSleepDisabled: true` 并在 `Runtime::start` 调用 `NSProcessInfo` `beginActivityWithOptions` 保持非 App Nap 活动；新增 `Webview::wake_from_background` 与 `check_occlusion_recovery`（在窗口激活与遮挡恢复时立即 `pump::schedule(0.)`、刷新原生视图、`notify_screen_info_changed`、`invalidate` 并恢复 `active`）；修正窗口模式 `set_hidden(false)` 为先 `[NSView setHidden:NO]` 再发 `"active"`（并在隐藏时取消待解冻）及校验 `execute_dev_tools_method != 0`。
- **验证**：`cargo test -p xtask -- info_plist`（8 passed）、`cargo test -p gpui-cef`（193 passed）及全量门禁；完整排查记录见 `git show b2cca65:docs/bugs.md`。

---

<a id="bug-059"></a>
## BUG-059　阅读模式（`sedna://reader`）仅截取文章尾部部分段落，丢失前半段正文、配图、小标题及站点/作者信息

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `crates/orbit-core/src/reader.js`、`crates/orbit-core/src/reader.rs`
- **根因**：`findArticle()` 缺少 `<article>`/`<main>`/`[role="main"]` 语义加权、只向上传播 3 层且忽略中文标点；`SIBLING_SHARE` 丢弃无 `<p>` 的配图/小标题块和短导语块；`blocks()` 未先处理 `<figure>`/`<picture>` 导致有图注时吞掉图片；`site`/`byline` 缺少 JSON-LD / `article:author` / `hostname` 等回退。
- **修复**：增加语义容器加权与 6 层祖先传播、支持 `[,，、]` 标点计分、`data-component`/`data-testid` 噪声判定及 `semanticAncestor`/`mergeSiblings` 多块合并；显式提取 `<figure>`/`<picture>`（支持 `currentSrc`/`src`/`data-src`/`srcset`/`<source srcset>` 与 `<figcaption>`）；补齐 `site` 与 `byline` 回退，并新增 BBC 风格组件化文章、中文长文和标准单容器三组端到端回归测试。
- **验证**：`cargo test -p orbit-core -- reader`（13 passed）及全量门禁；完整排查记录见 `git show b2cca65:docs/bugs.md`。

---

<a id="bug-060"></a>
## BUG-060　台前调度开启且窗口铺满屏幕宽度时，smoke「Fullscreen fills the screen」偶发失败

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `app/src/browser/tabs.rs`、`crates/gpui-cef/src/platform/cef/mod.rs`、`scripts/smoke_test.py`、`scripts/test_smoke_fullscreen.py`
- **根因**：新建 windowed 标签页未传入准确的 `initial_bounds`（且 `Webview::new` 未立即应用），首帧布局前可能短暂铺满窗口；同时 `check_fullscreen` 在台前调度窗口排布尚未稳定时直接采样 `before` 尺寸。
- **修复**：新增 `initial_page_bounds_for` 与 `BrowserWindow::initial_page_bounds` 并在 `build_webview` 传入，`Webview::new` 创建后立即对非空 `initial_bounds` 调用 `set_frame`；在 `scripts/smoke_test.py` 新增 `wait_for_chrome_inset_viewport` 等待窗口 chrome 缩进并连续两次稳定后再采样 `before`（保留全部全屏与退出恢复断言）。
- **验证**：`cargo test -p orbit-browser -- initial_page_bounds`（3 passed）、`python3 -m unittest discover -s scripts -p 'test_*.py'`（119 passed）及连续 smoke 回归；完整排查记录见 `git show b2cca65:docs/bugs.md`。

---

<a id="bug-061"></a>
## BUG-061　关闭 App Nap 的活动标志用错，Sedna 运行期间阻止 Mac 空闲睡眠；后台闲置时 CEF pump 仍常驻全速唤醒

- **状态**：`已修复`；修复日期 2026-12-14；涉及 `crates/gpui-cef/src/platform/cef/{mod,pump}.rs`；由 BUG-058 的修复（`dc53676`）引入
- **根因**：① `disable_app_nap` 传给 `beginActivityWithOptions:` 的 `0x00FFFFFF` 实为 `NSActivityUserInitiated`（含 `NSActivityIdleSystemSleepDisabled = 1 << 20`），系统因此一直持有 `PreventUserIdleSystemSleep`；② CEF 即使闲置也约每 250ms 从非主线程请求一次立即执行（`on_schedule_message_pump_work(0)`），而 `slow_down_when_idle` 规定「1 秒内有过请求就保持全速」，pump 在前后台都从未进入空闲，App Nap 关闭后后台也一直 60Hz。
- **修复**：按 `NSProcessInfo.h` 用具名常量算出 `NSActivityUserInitiatedAllowingIdleSystemSleep`（`0x00EFFFFF`）；macOS 上应用所有窗口都不可见（`-[NSApplication occlusionState]` 无 Visible 位）时，跳过「1 秒内保持全速」并把兜底 tick 放宽到 `BACKGROUND_IDLE_INTERVAL = 1s`；`REQUESTED` 记录尚未执行的最早请求（每个 tick 开始时清掉已到期的），降频不晚于它，`schedule` 在 macOS 上允许的最长延迟同步放宽到 1s。前台行为不变。
- **验证**：`just fmt-check && just clippy && just test` 通过（新增 `app_nap_activity_allows_idle_system_sleep`、`idle_tick_slows_to_a_second_only_off_screen`、`slow_idle_tick_still_comes_when_a_request_is_due`、`requests_may_ask_as_far_out_as_the_slowest_idle_tick`）；`just smoke` 24 ok。应用隐藏时与修复前 0.4.0 对比（lldb 断点计数 `pump::driver::on_tick`、`top` 平均 11 次 5 秒采样）：tick 约 26 → 4 次/秒，上下文切换 48.5 → 20.4 次/秒，CPU 0.69% → 0.22%，能耗分 1.06 → 0.22，`pmset -g assertions` 不再出现 `PreventUserIdleSystemSleep`。BUG-058 回归：隐藏 72 秒后恢复，页面 rAF 立即触发、100ms `setInterval` 期间未停；隐藏状态下 CDP `Runtime.evaluate` 往返 p50 1.1ms / p95 1.7ms。完整排查记录见 `git show cee1f82:docs/bugs.md`。

---

<a id="bug-062"></a>
## BUG-062　等待离开确认时在另一页输入，退出或批量关闭会跳过该页确认

- **状态** `已修复` · P1 · 2026-12-14 · `crates/orbit-browser-core/src/leaving.rs`、`app/src/browser/{leaving,tabs,spaces}.rs`、`app/src/main.rs`、`crates/gpui-cef/src/platform/cef/{mod,page}.rs`、`crates/orbit-helper/src/page_scripts/drafts.js`
- **根因** 离开检查只覆盖当时存在的页面。已答复的页面再次编辑时，CEF 可能直接同意第二次关闭，不再触发网页的 `beforeunload`。
- **修复** 按标签、网页实例与编辑版本记录每轮检查。退出时重新枚举所有窗口，删除空间和清除后台标签在执行前重新核对目标。新页面走常规检查，检查后又编辑的页面通过原离开提示条重新征求同意。渲染器只通知编辑发生，不传输输入内容。
- **验证** `recheck_new_loaded_and_edited_pages_without_repeating_unchanged_prompts` 和隔离开发包验证。覆盖退出、清除、删除空间、等待时新开页面、同意后重新编辑、取消和确认离开。
- **提交** `d6826f8`。完整复现和对照记录见 `git show 8d9f1dc:docs/bugs.md`。

---

<a id="bug-063"></a>
## BUG-063　多行单选列表选第一项后休眠，唤醒时选择丢失

- **状态** `已修复` · P1 · 2026-12-14 · `crates/orbit-browser-core/src/idle.rs`、`app/src/browser/idle.rs`
- **根因** 无显式默认项的多行单选列表以未选择状态开始，旧逻辑把首个可用选项当作默认值。
- **修复** 仅在单行下拉框中推断首个可用项。多行列表以 `-1` 表示无默认选择，保留显式默认值。
- **验证** `has_work_in_it_detects_modified_select_elements`、`tab-sleep-policy` 及普通内存警告模拟。第一项、第二项都保留，未操作的列表可休眠。
- **提交** `d6826f8`。完整复现和对照记录见 `git show 8d9f1dc:docs/bugs.md`。

---

<a id="bug-064"></a>
## BUG-064　富文本编辑器失焦后，内存警告可让标签休眠并丢失草稿

- **状态** `已修复` · P1 · 2026-12-14 · `crates/orbit-browser-core/src/idle.rs`、`app/src/browser/idle.rs`、`crates/orbit-helper/src/page_scripts/drafts.js`
- **根因** 富文本保护依赖焦点。点到其他控件后，页面内尚未提交的文字无法阻止休眠。
- **修复** 在编辑器首次接收真实输入时于本地记录初始内容。休眠检查同时核对仍在页面中的编辑器，内容复原或编辑器移除后可以解除保护。
- **验证** `tab-sleep-policy` 及普通内存警告模拟。点击按钮使编辑器失焦后保留草稿，未修改和已移除的编辑器均不阻止休眠。
- **提交** `d6826f8`。完整复现和对照记录见 `git show 8d9f1dc:docs/bugs.md`。

---

<a id="bug-065"></a>
## BUG-065　未操作的滑块和颜色选择器会阻止标签在内存警告时休眠

- **状态** `已修复` · P2 · 2026-12-14 · `crates/orbit-browser-core/src/idle.rs`、`app/src/browser/idle.rs`
- **根因** `range` 和 `color` 的实际初值经 Chromium 规范化，直接和 HTML 的 `defaultValue` 比较会把缺省值当成用户修改。
- **修复** 用未挂载的原生输入控件还原初始属性和类型，让浏览器计算初值，覆盖上下限、步长与颜色值。
- **验证** `tab-sleep-policy` 覆盖未修改、修改和重置。普通内存警告模拟中，未操作的滑块和颜色页都能正常卸载。
- **提交** `d6826f8`。完整复现和对照记录见 `git show 8d9f1dc:docs/bugs.md`。

---

<a id="bug-067"></a>
## BUG-067　取消整次退出后，已同意离开的标签再次编辑，下一次关闭会直接丢失草稿

- **状态** `已修复` · P1 · 2026-12-15 · `app/src/browser/{page_requests,page_events}.rs`、`crates/gpui-cef/src/platform/cef/{handlers,mod,shared}.rs`
- **根因** 整次退出或批量关闭被取消后，CEF 仍可能沿用先前的关闭同意，跳过下一次 `beforeunload`。页面未弹窗、自动同意时也会发生。
- **修复** 批量操作单独记录用户的同意，并取消该页在 CEF 中的预关闭。若 CEF 已自动同意，后续编辑使旧答复失效。再次关闭时由浏览器补问，新主文档提交后清除状态。
- **验证** 回归覆盖离开后取消、自动同意后编辑、反复取消、全员同意、切换文档与 BUG-062。单测见 `batch_acceptance_keeps_the_document_open_until_all_pages_agree`、`edits_only_invalidate_a_close_acknowledged_in_this_document`。
- **提交** `3c2652b`。完整复现与对照记录见 `git show 56a7e23:docs/bugs.md`。

---

<a id="bug-068"></a>
## BUG-068　文本框每次输入都同步默认值时，休眠会丢失尚未保存的文字

- **状态** `已修复` · P1 · 2026-12-15 · `crates/orbit-browser-core/src/idle.rs`、`crates/orbit-helper/src/page_scripts/drafts.js`
- **根因** 输入处理程序同步更新 `defaultValue` 后，当前值与默认值相等，未保存草稿被当成未修改内容。
- **修复** 渲染器按控件保留真实编辑前的文本，检查时比较原值。内容还原、表单重置或控件移除后可解除保护。文本留在当前文档中。
- **验证** `tab-sleep-policy` 和隔离开发包复验。覆盖同步默认值的文本框与多行文本框、普通输入、删除文字、重置和移除控件。
- **提交** `cf41648`。完整复现与对照记录见 `git show 56a7e23:docs/bugs.md`。

---

<a id="bug-069"></a>
## BUG-069　选择后被网页临时禁用的列表会在休眠后丢失选择

- **状态** `已修复` · P1 · 2026-12-15 · `crates/orbit-browser-core/src/idle.rs`、`crates/orbit-helper/src/page_scripts/drafts.js`
- **根因** 网页在选择后禁用列表，旧逻辑跳过了该控件的选择比较。
- **修复** 对收到过真实输入的列表继续比较当前选择和默认项，未编辑过的禁用列表仍可休眠。
- **验证** `tab-sleep-policy` 和隔离开发包复验。覆盖选择后禁用的单选、多选、恢复默认项及初始禁用的列表。
- **提交** `cf41648`。完整复现与对照记录见 `git show 56a7e23:docs/bugs.md`。

---

<a id="bug-070"></a>
## BUG-070　输入到一半的数字和日期被当成空字段，休眠后内容消失

- **状态** `已修复` · P2 · 2026-12-15 · `crates/orbit-browser-core/src/idle.rs`
- **根因** 数字或日期未填完时，控件仍显示输入字符，但其 `value` 已是空字符串。
- **修复** 先检查原生 `validity.badInput`，再比较默认值。保留未完成的输入，真正空白的字段可正常休眠。
- **验证** `tab-sleep-policy` 和隔离开发包复验。覆盖 `123e`、完整数字、只填部分年份、未输入和清空。
- **提交** `cf41648`。完整复现与对照记录见 `git show 56a7e23:docs/bugs.md`。

---

<a id="bug-071"></a>
## BUG-071　未编辑的日期时间和邮箱控件会阻止标签休眠

- **状态** `已修复` · P2 · 2026-12-15 · `crates/orbit-browser-core/src/idle.rs`
- **根因** 日期时间省略零秒、邮箱去除首尾空白后，实际值与原始 HTML 属性的字符串不同。
- **修复** 用脱离文档的原生输入控件还原规范化初值，再与当前值比较。保留文件和多行文本的独立判断。
- **验证** `tab-sleep-policy` 和隔离开发包复验。覆盖日期时间、邮箱、网址、换行、真实改值与还原，并复验 BUG-065 的滑块和颜色选择器。
- **提交** `cf41648`。完整复现与对照记录见 `git show 56a7e23:docs/bugs.md`。

---

<a id="bug-072"></a>
## BUG-072　验证空跑、无可比指标或没有有效热切换时仍可能通过

- **状态** `已修复` · P1 · 2026-12-15 · `scripts/agent_harness_pkg/{verify,bench,stats}.py`、`scripts/{smoke_test,perf_space}.py`
- **根因** 只检查是否存在失败项，遗漏了零执行和零比较。报告与基线同路径时，写入会覆盖待比较的数据。新建 Space 后，偏好设置先于动画完成写入，首条测量可能收到准备阶段的中断事件。
- **修复** 启动前校验筛选条件，运行后检查有效样本与可比指标。读完基线再写新报告。等目标 Space 的切换事件完成，再分组统计热切换、唤醒和中断。
- **验证** [命令与比较测试](../scripts/test_harness_results.py)和[切换统计测试](../scripts/test_perf_space.py)。真机用不同指标集交叉比较，两种命令均返回 1。同路径复验也返回 1。全部中断的 24 条记录判失败，另一次运行单列准备阶段 1 次和有效热切换 24 次。
- **提交** `fd11981`。

---

<a id="bug-073"></a>
## BUG-073　页面查找框（FindBar）按 Enter 触发 TextInput 换行 panic 导致浏览器崩溃

- **状态** `已修复` · P0 · 2026-12-16 · `app/src/text_input.rs`、`app/src/browser/{find_bar,folders,sidebar}.rs`
- **根因** `TextInput` 仅支持单行渲染，调用 GPUI `shape_line` 时若包含 `\n` 或 `\r` 会直接 panic；此前仅 `paste()` 过滤了换行，`set_text`、`replace_text_in_range`、`replace_and_mark_text_in_range` 与 `prepaint` 均未防御，且 `find_bar`、`folders`、`sidebar` 的 `on_key_down` 未在提交/取消键上调用 `cx.stop_propagation()`，导致模拟 IME 或回车输入（`key_char: Some("\n")`）穿透写入 `TextInput`。
- **修复** 在 `TextInput` 新增 `strip_line_breaks` 统一剥离 `set_text`、`replace_text_in_range`（空选区且非组合态下收到纯换行直接早退）、`replace_and_mark_text_in_range` 和 `TextElement::prepaint` 中的 `\n`/`\r` 并夹紧偏移范围（保留 `paste()` 用空格连接多行文本的行为）；同时在 `on_find_key`、`on_folder_edit_key` 和 `render_sidebar_filter_bar` 的提交/取消分支补充 `cx.stop_propagation()`。
- **验证** `cargo test -p orbit-browser --lib text_input` 与 `cargo test -p orbit-browser --lib find_bar` 均通过（新增 `strip_line_breaks_removes_cr_and_lf_without_allocating_clean_text`）。

---

<a id="bug-066"></a>
## BUG-066　同标签跨站跳转到无 favicon 站点时残留上一站图标，未恢复默认地球图标

- **状态** `已修复` · P2 · 2026-12-15 · `crates/gpui-cef/src/platform/cef/{shared,mod}.rs`、`app/src/browser.rs`、`app/src/browser/{tabs,engines,profiles,agent,links}.rs`
- **根因** `BrowserWindow::watch_webview` 仅在 `webview.favicon()` 为 `Some` 时写入 `tab.favicon`，忽略 `None`；同时 `Shared::set_url` 跨源跳转未清空旧图、未作废旧下载票据，`set_favicon` 也缺少 `note_activity()`。
- **修复** 在 `Shared` 新增 `favicon_version` 与 `favicon_origin_key`（支持 `http`/`https` 与 IPv6），跨源 `set_url` 时递增 `favicon_request`、清空 `favicon` 并递增 `favicon_version`；`set_favicon` 同步递增 `favicon_version` 与 `note_activity()`。`Tab` 记录 `favicon_version`（解绑或挂新 `Webview` 时归零），`watch_webview` 通过 `sync_tab_favicon` 仅在版本推进时更新或清空并延迟释放旧图。
- **验证** 新增 `favicon_origin_key_normalizes_http_https_and_ipv6`、`cross_origin_set_url_clears_favicon_and_invalidates_stale_ticket`、`sync_tab_favicon_preserves_cached_icon_at_version_zero` 与 `sync_tab_favicon_updates_and_clears_when_version_advances`。

---

<a id="bug-074"></a>
## BUG-074　侧边栏筛选后点“清除”会关闭筛选结果之外的标签

- **状态** `已修复` · P1 · 2026-12-16 · `app/src/browser/{sidebar,tabs}.rs`
- **根因** `clear_unpinned` 从整个空间收集未固定且未显示的标签，未结合当前侧边栏筛选词过滤。
- **修复** 抽出 `tab_matches_query` 与 `clearable_today_tab_ids`，仅收集未固定、未显示且自身匹配当前筛选词的标签（不因分屏伙伴命中而误删）。
- **验证** 新增 `tab_matches_query_is_case_insensitive_and_trimmed` 与 `clearable_tab_ids_excludes_shown_pinned_and_unmatched_tabs`。

---

<a id="bug-075"></a>
## BUG-075　后台新开或撤销清除后，分屏仍提示“请先打开另一个标签页”

- **状态** `已修复` · P2 · 2026-12-16 · `app/src/browser/split.rs`
- **根因** `toggle_split` 只在 `recent` 中查找候选标签，后台新开或撤销恢复后尚未激活过的标签不在 `recent` 中。
- **修复** 抽出 `pick_split_partner`，优先匹配 `recent`，无候选时回退到当前空间内其他可分屏标签（按 `last_used` 与标签顺序取最新可用项）。
- **验证** 新增 `pick_split_partner_falls_back_to_space_tabs_when_recent_has_none`。

---

<a id="bug-076"></a>
## BUG-076　顶部标签栏或侧栏分屏组选择“重命名”后没有编辑框

- **状态** `已修复` · P2 · 2026-12-16 · `app/src/browser/{rename,top_tabs,split}.rs`
- **根因** `top_tabs.rs` 与 `split.rs::render_split_half` 直接渲染静态标题文本，未复用 `rename.rs` 的编辑态渲染；顶部固定标签也缺少编辑态展宽与双击重命名入口。
- **修复** 在 `rename.rs` 抽出 `render_editable_label` 与 `render_single_tab_label` 并阻止 `#tab-name` 左键/点击冒泡；在 `top_tabs.rs`（含固定标签展宽）与 `split.rs::render_split_half` 接入 `render_single_tab_label` 和双击重命名。
- **验证** 新增 `top_pinned_tab_widens_while_renaming` 及既有 `rename::tests`。

---

<a id="bug-077"></a>
## BUG-077　仅有两个分屏标签时“清除”仍可点，点击后没有反馈

- **状态** `已修复` · P3 · 2026-12-16 · `app/src/browser/{sidebar,tabs}.rs`
- **根因** `render_space_tabs` 以 `today.iter().any(|tab| Some(tab.id) != self.active)` 判断 `can_clear`，把同屏显示的分屏伙伴算作可清除对象。
- **修复** `render_today_divider(can_clear, cx)` 改用 `!self.clearable_today_tab_ids(cx).is_empty()`，与 `clear_unpinned` 保持完全一致。
- **验证** 见 `clearable_tab_ids_excludes_shown_pinned_and_unmatched_tabs`。

---

<a id="bug-078"></a>
## BUG-078　侧栏筛选只匹配分屏组的主标签，搜另一页时整组消失

- **状态** `已修复` · P2 · 2026-12-16 · `app/src/browser/{sidebar,tabs}.rs`
- **根因** `render_space_tabs` 仅用主标签的名称和网址匹配筛选词，分屏伙伴标签没有独立行而被整体过滤。
- **修复** 固定与 Today 列表均按“自身或 `row_partner` 任一命中”决定分屏行是否显示。
- **验证** 见 `tab_matches_query_is_case_insensitive_and_trimmed`。

---

<a id="bug-079"></a>
## BUG-079　⌘⇧T 重新打开具名标签时丢失自定义名称和原位置

- **状态** `已修复` · P2 · 2026-12-16 · `app/src/browser/{closed_tabs,tabs,spaces}.rs`
- **根因** `reopen_closed` 丢弃了 `ClosedTab` 载荷，仅用 `entry.url` 末尾新建标签；`push_closed` 也传入 `tab.title` 而非 `tab.label`。
- **修复** 抽出 `restore_closed_tab` 共用于 `undo_close` 与 `reopen_closed`，当前空间仍有完整记录时原位恢复自定义名称、图标、固定状态、文件夹与索引；`push_closed` 改用 `tab.label(cx)`。
- **验证** 新增 `reopen_returns_full_closed_tab_for_matching_space_and_consumes_undo`。

---

<a id="bug-080"></a>
## BUG-080　中文菜单中两个“取消固定”分别保留和关闭标签

- **状态** `已修复` · P1 · 2026-12-16 · `app/src/browser/menus.rs`
- **根因** `tab-menu-pin` 与 `tab-menu-remove` 在固定标签页上使用了相同的中文文案“取消固定”。
- **修复** 抽出 `pinned_remove_label` 与 `pin_toggle_label`，移除项在中文下改为“取消固定并关闭标签页”（英文保持 `Remove Pin`），与 `Unpin` / “取消固定”明确区分。
- **验证** 新增 `pinned_tab_pin_and_remove_labels_differ_in_zh_and_en`。

---

<a id="bug-081"></a>
## BUG-081　Esc 无法关闭标签右键菜单，切换标签后旧菜单仍在

- **状态** `已修复` · P2 · 2026-12-16 · `app/src/browser/{menus,tabs,find_bar,spaces,space_preview,sidebar,top_tabs,split}.rs`、`app/src/browser.rs`
- **根因** `#tab-menu` 未获取焦点也未处理 `escape`；窗口级按键与切换标签、打开地址栏/查找栏/空间概览或切空间时未清理上下文菜单。
- **修复** 新增 `tab_menu_focus` 与 `dismiss_context_menus()`，`open_tab_menu` 聚焦菜单并在 `#tab-menu` 及非概览根视图兜底处理 `escape`（关闭菜单并恢复网页焦点）；在切标签、开命令栏/查找栏、切空间、开概览及关/移标签时调用 `dismiss_context_menus()`。
- **验证** `just fmt-check && just clippy && just test` 全量通过。

---

<a id="bug-082"></a>
## BUG-082　Rust 客户端用 within 断言时把可见子控件判为消失

- **状态** `已修复` · P1 · 2026-12-16 · `crates/gpui-pilot/src/{protocol,client}.rs`
- **根因** `protocol::find` 的 `within` 分支仅读取暴露后的 `ref` 字段，对原始帧（`key`）无法建立祖先-子孙映射；同时 `Session::{expect,wait_for}` 直接把未暴露的 `self.frame` 传给 `matches`。
- **修复** 在 `protocol.rs` 提取 `node_id`（优先 `ref`，回退 `key`）用于 `within` 的 `by_ref` 映射与 `seen` 过滤；在 `client.rs` 的 `expect` 与 `wait_for` 中统一使用同一份 `expose(...)` 帧执行 `matches` 与 `find`。
- **验证** `protocol::tests::matches_within_works_on_raw_and_exposed_three_level_frames` 与 `expect_and_wait_for_within_three_levels_before_and_after_removal`（覆盖 3 级节点及移除前后 `count=1`/`count=0`/`visible`/`hidden`）。

---

<a id="bug-083"></a>
## BUG-083　gpui-pilot MCP 重连会覆盖本轮已保存的步骤和报告

- **状态** `已修复` · P1 · 2026-12-16 · `crates/gpui-pilot/src/client.rs`
- **根因** `LazySession` 在断连时直接丢弃整个 `Session`（`self.session = None`），重连后重建 `Session` 导致 `trace`/`notes`/截图编号归零并覆盖 `steps.json`、`report.md` 与 `001.png`；`Session::request` 还静默忽略了 `self.save()` 错误。
- **修复** 拆分持久化评审状态与底层传输，新增 `Session::replace_client` 仅重置连接态并递增 `revision`；`LazySession` 改用 `needs_reconnect` 标志保留 `Session`（重连失败也不清空既有状态）；`Session::request` 捕获 `self.save()` 错误并回传 `save_error` 与 `ok: false`。
- **验证** `mcp_reconnect_preserves_steps_report_and_screenshots_and_surfaces_save_error`（覆盖 `ui_note` → 截图 → 断连 → 重连 → 截图编号连续不覆盖、零重放与只读保存报错）。

---

<a id="bug-084"></a>
## BUG-084　gpui-pilot 等待超过指定超时时间后仍可成功

- **状态** `已修复` · P2 · 2026-12-16 · `crates/gpui-pilot/src/client.rs`
- **根因** `poll_until` 内部调用 `observe(..., Duration::from_secs(5))` 且底层 `UnixStream` 读超时固定 30s，既可能超额阻塞，又未在 `f()?` 返回 `Some` 后校验是否已过 `deadline`。
- **修复** 新增 `SocketClient::call_with_timeout` / `call_ui_with_timeout`（动态设置并在返回前恢复 30s 默认读超时；超时标记 `transport_failed = true` 且跳过失败截图）；将 `poll_until` 重构为 `poll_until_deadline`，将剩余预算传入 `observe_until` 并在返回前二次校验 `Instant::now() > deadline`。
- **验证** `wait_for_and_expect_reject_late_success_and_unresponsive_server_timeout`（覆盖 200ms 延迟 vs `timeout=0.03` 拒绝、按时成功及无响应服务端快速超时）。

---

<a id="bug-085"></a>
## BUG-085　Rust 客户端丢失文档承诺的 disconnected 错误码

- **状态** `已修复` · P2 · 2026-12-16 · `crates/gpui-pilot/src/{client,mcp}.rs`
- **根因** `Session::request` 与 `LazySession::request` 构造错误 JSON 时仅写入 `ok` 与 `error`，遗漏了 `err.code`（包括 `disconnected` 与 `bad_request`）。
- **修复** 在 `client.rs` 提取 `error_map(err: &PilotError)` 统一输出 `ok: false`、`code` 与 `error`，并应用于 `Session::request` 和 `LazySession::request` 的所有连接、握手与执行错误路径。
- **验证** `disconnected_code_preserved_across_connect_hello_and_mid_call`（覆盖建连失败、`hello` 断连及请求中途断连下的 `code == "disconnected"` 与零动作重放）。

---

<a id="bug-086"></a>
## BUG-086　导出 gpui-pilot 到非空目录会覆盖已有项目文件并删除 target

- **状态** `已修复` · P1 · 2026-12-16 · `scripts/export_gpui_pilot.sh`
- **根因** 导出脚本直接向 `$TARGET_DIR` 拷贝并执行 `rm -rf "$TARGET_DIR/target"`，未校验目标路径是否已包含文件或为符号链接/普通文件。
- **修复** 导出前拒绝符号链接、非目录文件及非空目录；改在 `mktemp -d` 临时目录中完成拷贝、清理 `target`、改写 `Cargo.toml` 与 `git init`，全部成功后再发布到 `$TARGET_DIR`。
- **验证** `scripts/test_ui_review.py` 中 `test_export_rejects_nonempty_dir_symlink_and_file_without_overwrite`。

---

<a id="bug-087"></a>
## BUG-087　导出说明的本地 GPUI 覆盖方式无法在缺少 Zed Git 缓存时离线生成锁文件

- **状态** `已修复` · P2 · 2026-12-16 · `scripts/export_gpui_pilot.sh`、`docs/ui-review.zh-CN.md`、`crates/gpui-pilot/README.md`
- **根因** 导出后的 `Cargo.toml` 固定写入 Zed Git 依赖，在无网络或缺少本地 Zed Git 缓存时 `cargo generate-lockfile --offline` 会因无法解析可选 Git 依赖而失败。
- **修复** 为 `scripts/export_gpui_pilot.sh` 新增 `--gpui-path <path>` 参数，校验 `<path>/Cargo.toml` 后直接写入本地 `path` 依赖；同步更新脚本提示、`docs/ui-review.zh-CN.md` 与 `crates/gpui-pilot/README.md`。
- **验证** `scripts/test_ui_review.py` 中 `test_export_with_gpui_path_supports_offline_lockfile`（使用 `--gpui-path vendor/zed/crates/gpui` 导出并离线执行 `cargo generate-lockfile --offline` 通过）。

---

<a id="bug-088"></a>
## BUG-088　超长或含换行网页标题双击重命名后未编辑失焦被误锁为自定义名称，导致侧栏标题不再随页面更新

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/{rename,menus}.rs`
- **根因** `name_from` 仅对输入做截断和 `trim` 后与未处理的原始 `page_title` 比较，且 `TextInput::set_text` 预填时会替换换行符；同时重命名框未记录初始文本，导致误双击后原样失焦也触发写入 `tab.name`。
- **修复** 在 `MenuAndEditState::tab_edit` 记录初始文本，未改动时失焦直接返回；新增共享 `normalize_tab_name` 对 `typed` 与 `page_title` 做一致的去换行、`trim` 与 `MAX_NAME` 截断后再比对。
- **验证** `cargo test -p orbit-browser -- rename` 覆盖超长中英文标题、换行/空白标题与未编辑失焦场景；提交 `69ce653`。完整排查记录见 `git show 40c8156:docs/bugs.md`。

---

<a id="bug-089"></a>
## BUG-089　侧边栏收起后悬停滑出（hover-peek）时，顶部侧边栏按钮与红绿灯及右侧顶栏水平/垂直错位且跨状态跳动

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/{toolbar,sidebar}.rs`、`app/src/browser.rs`
- **根因** 非全屏收起态下红绿灯随主岛外边距偏移至 `(20, 21)`，顶栏切换按钮位于 `(83, 29)`；而悬停滑出侧边栏仍按固定展开态 `(0, 0)` 摆位，按钮落在 `(76, 22)`，形成 `(-7pt, -7pt)` 错位并紧贴绿灯。
- **修复** 新增 `SidebarLayout::Peeking` 与 `sidebar_titlebar_geometry` 几何计算，在非全屏收起/悬停态为侧边栏顶部栏补齐 `MAIN_ISLAND_INSET + 1` 的顶部和左侧偏移，与收起态顶栏按钮坐标完全重合且不扰动展开/全屏/顶栏布局。
- **验证** `sidebar_toggle_five_state_geometry` 验证五态窗口坐标及与红绿灯间距；提交 `258eaa6`。完整排查记录见 `git show 736ecca:docs/bugs.md`。

---

<a id="bug-090"></a>
## BUG-090　从“设置及更多”打开页面查找或新建标签页，键盘焦点留在原处

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/hub.rs`
- **根因** `BrowserHub::render` 后续重绘调用 `browser.read(cx)`，覆盖了 GPUI `current_window_by_entity[browser_id]`，导致 `open_hub` 的 `subscribe_in` 回调收到弹窗窗口而非主窗口，`close_overlay` 被延迟且激活和聚焦落到垂死的弹窗上。
- **修复** `open_hub` 捕获主窗口句柄 `main_window = window.window_handle()`，改用 `cx.subscribe` 在先同步 `close_hub(cx)` 后通过 `main_window.update` 激活主窗口并派发所有 `HubAction` 与 `Dismissed` 焦点恢复。
- **验证** `cargo test -p orbit-browser -- hub` 及全量静态门禁通过；提交 `1bc6ca7`。

---

<a id="bug-091"></a>
## BUG-091　侧栏空间切换条会裁掉当前空间，滚动也无法找回选中标记

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/spaces.rs`、`app/src/browser.rs`
- **根因** `#sidebar-space-switcher` 的圆点条使用 `.overflow_hidden()` 且无 `ScrollHandle`，默认 `224px` 侧栏宽度仅容下 6 个空间圆点，第 7 个及之后被裁切。
- **修复** 在 `SpaceMotion` 新增 `space_switcher_scroll: ScrollHandle`，将空间圆点容器改为 `.overflow_x_scroll().track_scroll(...)` 并附左右溢出渐变提示，在切换和删除空间时调用 `scroll_to_item(self.current)`。
- **验证** `space_switcher_scroll_overflow_and_index` 验证溢出判定与索引范围；提交 `258eaa6`。

---

<a id="bug-092"></a>
## BUG-092　空间较多时标签右键菜单超出窗口，“关闭标签页”被裁掉

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/menus.rs`
- **根因** `render_tab_menu` 将全部空间移动目标直接平铺进 `#tab-menu` 且无高度上限和滚动容器，10 个空间在 `720×480` 最小窗口高度下会把末尾“关闭标签页”挤出视口。
- **修复** 按视口可用高度限制 `#tab-menu` 最大高度，将“移至空间”列表包入 `.id("tab-menu-move-list").min_h_0().overflow_y_scroll()`，顶部操作与底部关闭/取消固定项保持 `.flex_shrink_0()`。
- **验证** `menus.rs` 单测覆盖 `720×480` 视口与 10+ 空间的普通/分屏/固定标签菜单高度约束；提交 `69ce653`。

---

<a id="bug-093"></a>
## BUG-093　删除中间的空间再快速新建，会生成同名同色的移动目标

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/{spaces_overview,space_dialog,menus}.rs`
- **根因** `create_quick_space` 与 `space_dialog_opening(false)` 仅按 `spaces.len() + 1` 生成默认名称和主题索引，删除中间空间后索引回退导致与末尾已有空间撞名撞色；`menus.rs` 仅显示色点与名称，同名时无法分辨。
- **修复** 提取 `next_default_space_name` 与 `next_unused_space_theme` 避开现有名称和主题并在两处新建入口复用；同时在 `menus.rs` 移动目标中为重复名称附加可辨识后缀。
- **验证** `spaces_overview.rs` 与 `menus.rs` 单测覆盖删中间再新建编号/配色去重与同名消歧；提交 `69ce653`。

---

<a id="bug-094"></a>
## BUG-094　历史记录把内置页面的扩展 ID 当作站点名显示

- **状态** `已修复` · P3 · 2026-12-17 · `app/src/extensions/history.js`、`app/src/extensions.rs`
- **根因** `history.js` 直接用 `new URL(url).host` 渲染来源，对内置扩展页暴露 32 位扩展 ID，且未过滤 `host.html`、`probe.html` 等后台宿主页。
- **修复** 在 `history.js` 按 `PAGES` 映射内置页展示为 `sedna://<name>` 并过滤后台宿主页与 `probe.html`，基于原始批次回推分页游标并保留原 `item.url` 供删除和去重；在 `extensions.rs` 增加 `history_builtin_page_map_matches_pages` 同步校验单测。
- **验证** `cargo test -p orbit-browser -- extensions` 通过；提交 `1bc6ca7`。

---

<a id="bug-095"></a>
## BUG-095　顶部标签栏溢出后，切到首尾或恢复标签不会滚到选中项

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/{top_tabs,tabs,spaces}.rs`、`app/src/browser.rs`
- **根因** `"top-tab-strip-scroll"` 未绑定 `ScrollHandle`，激活、快捷键切页、恢复标签或切空间后不会将当前活动标签滚入视口。
- **修复** 在 `BrowserWindow` 增加 `top_tabs_scroll: ScrollHandle` 与 `scroll_active_top_tab: Cell<bool>`，在 `activate` 与 `enter_space` 置位后于 `render_top_tab_strip` 通过 `top_tab_scroll_child_index` 精确计算含固定标签与分隔线后的子索引并单次调用 `scroll_to_item`，不阻断手动横滚。
- **验证** `top_tab_scroll_child_index_accounts_for_pinned_and_dividers` 单测通过；提交 `258eaa6`。

---

<a id="bug-096"></a>
## BUG-096　新标签页的自定义面板在最小窗口被横向裁掉，关闭按钮不可见

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/ntp.rs`
- **根因** NTP 主栏和滚动区缺少 `.min_w_0()`，最小宽 `608px` 与 `272px` 抽屉并排超出 `720px` 最小窗口宽度并被外层 `overflow_hidden` 裁掉右侧关闭按钮。
- **修复** 为主栏与滚动容器补 `.min_w_0()` / `.min_h_0()`，新增 `ntp_drawer_uses_overlay` 在窄视口下将自定义抽屉改为右侧覆盖层（`.occlude()`）并支持内部竖向滚动。
- **验证** `cargo test -p orbit-browser -- ntp` 通过；提交 `444752a`。

---

<a id="bug-097"></a>
## BUG-097　短窗口的新标签页字标被裁切，向上滚动也无法完整显示

- **状态** `已修复` · P3 · 2026-12-17 · `app/src/browser/ntp.rs`
- **根因** `ntp-scroll-body` 同时设置了 `.overflow_y_scroll()` 与 `.justify_center()`，内容超过 `480px` 窗口视口高度时顶部 Sedna 字标被压到负坐标，向上滚动无法找回。
- **修复** 移除 `.justify_center()`，在滚动容器内改用上下 `flex_1().min_h(...)` 弹性占位包裹内容栈，空间充足时居中、溢出时从顶部 `16px` 正常起排。
- **验证** `cargo test -p orbit-browser -- ntp` 通过；提交 `444752a`。

---

<a id="bug-098"></a>
## BUG-098　使用 Bing 时可选中 Google 标志，实际仍显示 Sedna 且无说明

- **状态** `已修复` · P3 · 2026-12-17 · `app/src/browser/ntp.rs`
- **根因** 面板按保存的 `prefs.logo` 高亮且始终允许点击 Google 选项，而实际绘制按 `effective_ntp_logo` 回退到 Sedna，界面缺少可用状态与说明。
- **修复** 新增 `ntp_logo_ui_state` 按实际生效标志高亮（保留磁盘偏好），非 Google 引擎时禁用 Google 标志按钮并展示明确说明文案。
- **验证** `ntp.rs` 单测验证 Bing 与 Google 引擎下的 UI 状态与回退逻辑；提交 `444752a`。

---

<a id="bug-099"></a>
## BUG-099　新标签页点“自定义”收起面板时会误打开下面的最近网页

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/ntp.rs`
- **根因** 右下角绝对定位的“自定义”按钮缺少 `.occlude()`，抽屉展开导致主栏变窄后按钮正好盖在“继续浏览”历史行上，鼠标悬停与点击穿透到底层行触发跳转。
- **修复** 为 `render_ntp_customize_pill` 增加 `.occlude()` 并确保事件阻止冒泡，隔绝底层命中。
- **验证** `cargo test -p orbit-browser -- ntp` 通过；提交 `444752a`。

---

<a id="bug-100"></a>
## BUG-100　默认设置下侧栏“筛选标签页与历史记录”找不到刚关闭的网页

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/sidebar.rs`
- **根因** 默认开启 Agent（`agents=true`）时，`render_task_history_slot` 只在无任务且关闭 Agent 时才回退渲染 `render_recent_records`；筛选模式下即使无任务也直接返回 `None` 或仅显示任务，跳过了刚关闭标签与网页历史。
- **修复** 筛选状态下（`!query.is_empty()`）无论 `agents_enabled` 开关如何，均合并展示匹配的 Agent 任务与匹配网页最近/历史记录（保持隐私隔离与 URL 去重），并扩大筛选时的历史/归档拉取上限。
- **验证** `app/src/browser/sidebar.rs` 新增筛选合并、隐私隔离与去重单测；提交 `ec06d62`。

---

<a id="bug-101"></a>
## BUG-101　切换空间后沿用上一空间的侧栏筛选词，当前标签没有可见项或空结果提示

- **状态** `已修复` · P2 · 2026-12-17 · `app/src/browser/{spaces,sidebar}.rs`
- **根因** 侧栏筛选状态保存在窗口级 `SidebarState`，`enter_space` 切空间时未清理筛选条件；且 `render_space_tabs` 在筛选无匹配标签时直接显示空白，缺少零结果提示与清除入口。
- **修复** 在 `enter_space` 切换到另一空间时调用 `reset_sidebar_filter` 清空筛选并恢复合理焦点；在 `render_space_tabs` 零结果时渲染 `#sidebar-filter-empty` 提示与 `#sidebar-filter-empty-clear` 一键清除按钮。
- **验证** `app/src/browser/sidebar.rs` 单测覆盖切空间清理与空结果判定；提交 `ec06d62`。

---

<a id="bug-102"></a>
## BUG-102　侧栏筛选有文字时，语义按钮名为“关闭筛选”但点击只清空文字

- **状态** `已修复` · P3 · 2026-12-17 · `app/src/browser/sidebar.rs`
- **根因** `#sidebar-filter-clear` 点击逻辑按 `has_text` 区分清空文字与关闭筛选，但 `.aria_label` 始终硬编码为“关闭筛选”。
- **修复** 提取 `sidebar_filter_clear_label(has_text)`，有文字时返回“清空筛选条件” / `Clear filter`，无文字时返回“关闭筛选” / `Close filter`。
- **验证** `app/src/browser/sidebar.rs` 单测验证两种状态下的语义标签；提交 `ec06d62`。

---

<a id="bug-103"></a>
## BUG-103　Pilot 等待超时后错用迟到的回复，已执行的操作报失败，窗口列表返回快照

- **状态** `已修复` · P1 · 2026-12-17 · `crates/gpui-pilot/src/client.rs`
- **根因** `SocketClient::call_with_timeout` 仅按行读取下一条响应，既未核对响应 `id`，也未在超时或残帧后作废连接；后续 `windows()` 或 `observe` 会误读前一次请求的迟到回复，且 `windows()` 未校验结果结构而透传快照字段。
- **修复** 为 `SocketClient` 增加 `poisoned` 状态：在写失败、读超时、EOF、残帧、JSON 错或 `id` 不匹配时立即毒化连接并报 `disconnected`；`PilotSession` 置 `transport_failed`、作废旧 `frame`、跳过脏连接失败取证（保留 `trace`），并严格校验 `windows()` 与 `observe_until()` 返回结构。
- **验证** `crates/gpui-pilot/src/client.rs` 新增 5 组 `UnixListener` mock 单测并通过 `cargo test -p gpui-pilot`（19 unit + 9 integration）；提交 `6e8bbf6`。后续 `669e3e0` 将回归场景迁到 `client/wire.rs` 和 `tests/wire_faults.rs`，断开时直接丢弃连接。真实隔离实例 `20261217-144358-907051` 第 43–50 步三次强制超时后分别获取窗口列表，均无快照串入。

---

<a id="bug-104"></a>
## BUG-104　Pilot 后台实例页内查找更新匹配序号，正文未滚到屏外命中位置

- **状态** `已修复` · P2 · 2026-12-17 · `crates/gpui-cef/src/platform/cef/{mod,page}.rs`
- **根因** 上游 CEF 158（Chromium 8127）`CefBrowserHost::Find` 传给 `StartFinding` 的 `scroll_to_match` 为 `false`，且 `Webview::find` 总是传 `find_next=1`、`on_find_result` 忽略了 `selection_rect`，导致仅更新匹配数/序号而页面停在 `scrollY = 0`。
- **修复** 在 `PageState` 追踪 `last_find_query` 与 `last_find_scrolled`，区分首次查找与步进；在 `on_find_result` 对有效屏外最终命中通过 `find_scroll_into_view_js`（按缩放换算视口 DIP 矩形，优先 `window.scrollBy` 并兼容 SPA 内部滚动容器）将命中项居中滚入视口并标记重绘。
- **验证** `cargo test -p gpui-cef` 204 项单测通过（覆盖首次/步进、`should_scroll_find_match` 去重、视口内不滚动、屏外居中与缩放计算）；提交 `5b6e330`。
- **实机复验** `20261217-144137-774873` 第 12–17 步，选中第 1 和第 3 处后截图确认高亮在视口内。首次输入尚无活动匹配的情况单独见 [BUG-106](#bug-106)。

---

<a id="bug-105"></a>
## BUG-105　Pilot 把整数坐标与等值的小数坐标判为不同

- **状态** `已修复` · P2 · 2026-12-17 · `crates/gpui-pilot/src/protocol.rs`
- **根因** `8396e74:crates/gpui-pilot/src/protocol.rs:287` 按 JSON 存储类型比较几何值。窗口实际为 `[0.0,0.0,800.0,560.0]`，目标 `[0,0,800,560]` 在相同尺寸下仍超时。见 `20261217-143740-751292` 第 54–55 步和 `055.png`。
- **修复** `equal_value` 只在整数可安全表示时跨数值类型比较，保留子像素差异和大整数标识的精度。提交 `669e3e0`。
- **验证** `geometry_accepts_integral_coordinates_but_preserves_subpixels_and_large_ids`、三种布局与渲染配置的 `just ui-review --check`，以及 `20261217-144358-907051` 第 35–36 步真实分屏窗口。

---

<a id="bug-106"></a>
## BUG-106　首次页内查找结束后显示 0/N，需要额外按 Enter 才定位第一处

- **状态** `已修复` · P2 · 2026-12-17 · `crates/gpui-cef/src/platform/cef/{mod,page}.rs`
- **根因** `5b6e330` 将 `Webview::find` 的第 4 个参数 `find_next` 在新词首次查找时设为 `0`（`false`）。在 CEF 158（Chromium 8127）中该参数对应 `FindTabHelper::StartFinding(..., find_match = findNext)`，传 `0` 仅统计匹配总数而不激活任何命中项，导致首次查找返回 `0/N` 且跳过 `on_find_result` 的屏外居中滚动。
- **修复** `Webview::find` 始终向 `host.find` 传入 `1`（`find_match = true`），同时继续通过 `PageState::begin_find` 重置 `last_find_scrolled` 以便每次新词查找与步进都能触发首处激活与屏外滚动。
- **验证** `cargo test -p gpui-cef`（205 unit + 1 doc-test 全过）、`just ui-review --check`（49/49 assertions）以及真实 OSR 实例 5 场景实机验证通过：首搜 `"Kansai International Airport"` 直接 `3/1` 并滚动到 `scrollY=3028.0`；`Enter` 步进 `3/2`（`scrollY=8046.0`）；`Shift+Enter` 回退 `3/1`（`scrollY=3028.0`）；换词 `"Osaka Castle"` 直接 `2/1`（`scrollY=4337.0`）；无匹配词返回 `0/0`。

---

<a id="bug-107"></a>
## BUG-107　侧栏“最近记录”与原生新标签页（`orbit://newtab`）按钮缺少 `.aria_label(...)`，语义树中 `name` 全为空

- **状态**：`已修复`（`4cd7ef9`）；修复日期 2026-12-18；涉及 `app/src/browser/sidebar.rs`、`app/src/browser/ntp.rs`
- **根因**：`render_recent_records`、`render_task_history` 与 `ntp.rs` 内 13 处 `Role::Button` 控件未设置 `.aria_label(...)`，GPUI AccessKit 节点不会从子文本 `div` 自动聚合标签，导致语义树 `name` 为 `""`。
- **修复**：为 `recent-record-{idx}`、`task-history-item-{idx}` 及 `ntp.rs` 全部交互按钮补齐 `.aria_label(...)` 与 `ntp_theme_label`/`shortcut_action_label` 辅助函数。
- **验证**：`cargo test -p orbit-browser --bin orbit-browser -- sidebar ntp`（含 `ntp_aria_label_helpers_return_non_empty_labels`）及真机 OSR 实测通过（`recent-record-0` 返回 `"Example Domain"` 且可按名点击打开；`orbit://newtab` 6 个原生 `ntp-*` 按钮均返回非空中文语义名）。
- **完整排查记录**：`git show bf42bff:docs/bugs.md`

---

<a id="bug-108"></a>
## BUG-108　`gpui-pilot` 的 `ui.scroll` 无法滚动 OSR 网页正文视口

- **状态**：`已修复`（`4cd7ef9`）；修复日期 2026-12-18；涉及 `crates/gpui-cef/src/platform/cef/mod.rs`
- **根因**：OSR `Webview::render` 根 `div()` 未赋予唯一 `ElementId` 与 `Role::Document`，`snapshot().nodes` 中无网页视口可命中节点（`window` 的 `hit: false`），导致 `ui.scroll` 报 `bad_request: Control has no exposed hit target`。
- **修复**：在 `Webview::render` 根 `div()` 上添加 `ElementId::NamedInteger("page-viewport".into(), cx.entity_id().as_u64())`、`.role(gpui::Role::Document)` 与 `.aria_label("Web page")`，挂载 `on_scroll_wheel` 暴露命中区域。
- **验证**：`just ui-review --check` 及真机 OSR 实测通过（`find({"role": "Document"})` 命中 `hit: true`，`ui.scroll({"role": "Document"}, 0, -400)` 返回 `ok: true` 且 `page_scroll_offset[1]` 滚至 `800.0`）。
- **完整排查记录**：`git show bf42bff:docs/bugs.md`

---

<a id="bug-109"></a>
## BUG-109　OSR 模式下按 `pagedown` / `pageup` / `home` / `end` 无法滚动网页

- **状态**：`已修复`（`4cd7ef9`）；修复日期 2026-12-18；涉及 `crates/gpui-cef/src/platform/cef/input.rs`
- **根因**：`key_down_event` 与 `key_up_event` 直接用 `first_utf16(&keystroke.key)` 填充 `unmodified_character`，把 `"pagedown"`/`"pageup"`/`"home"`/`"end"` 等命名非打印键的首字母 ASCII（`'p'`/`'h'`/`'e'`）传给了 CEF。
- **修复**：新增 `named_key_char` 映射 macOS AppKit/Chromium 功能键 UTF-16 码位（`0xF72C`/`0xF72D`/`0xF729`/`0xF72B` 等），并通过 `build_key_event` 仅对单字符键回退 `first_utf16`，其余非打印命名键返回 `0`。
- **验证**：`cargo test -p gpui-cef`（206 unit + 1 doc-test 全过，含 `navigation_keys_use_function_key_codepoints_instead_of_first_letter`）及真机 OSR `quotes.toscrape.com` 实测通过（`pagedown`→`1564.0`、`end`→`2203.0`、`pageup`→`639.0`、`home`→`0.0`）。
- **完整排查记录**：`git show bf42bff:docs/bugs.md`

---

<a id="bug-110"></a>
## BUG-110　窄窗口（`480×600`）展开侧栏时地址栏被压窄至约 `40px`，网址不可见且站点设置图标溢出叠压右边框

- **状态**：`已修复`（`4cd7ef9`）；修复日期 2026-12-18；涉及 `app/src/browser/toolbar.rs`
- **根因**：`render_address_bar` 中的 `#address` 未设置 `.overflow_hidden()` 且无窄宽退让策略，在 `480×600` 展开侧栏时固定内边距与 `#site-info` 溢出并叠压右边框。
- **修复**：为 `#address` 增加 `.overflow_hidden()`，并新增 `show_site_info_in_address(width: f32) -> bool` 在实测宽度 `< 140.` 时隐藏 `#site-info`、收紧左右内边距与间距。
- **验证**：`cargo test -p orbit-browser --bin orbit-browser -- toolbar`（含 `site_info_hides_only_at_measured_narrow_address_widths`）及真机 `480×600` 实测截图确认无重叠裁切。
- **完整排查记录**：`git show bf42bff:docs/bugs.md`

---

<a id="bug-111"></a>
## BUG-111　侧栏底部 `+` 按钮（`sidebar-space-add`）图标/ID 与语义标签（“空间概览”）及点击行为不一致

- **状态**：`已修复`（`4cd7ef9`）；修复日期 2026-12-18；涉及 `app/src/browser/spaces.rs`
- **根因**：`sidebar-space-add` 渲染 `+` 号图标，但 `.aria_label` 错标为 `空间概览` / `Spaces Overview` 且点击调用 `toggle_spaces_overview`。
- **修复**：将 `sidebar-space-add` 的 `.aria_label` 改为 `t("新建空间", "New Space")`，点击改为调用 `this.open_space_dialog(false, true, window, cx)`。
- **验证**：真机双语（中/英）实测通过：`sidebar-space-add` 语义名分别为 `"新建空间"` / `"New Space"`，点击后进入 `layer: "space_dialog"`。
- **完整排查记录**：`git show bf42bff:docs/bugs.md`

---

<a id="bug-112"></a>
## BUG-112　Pilot 钉选窗口在连接存活期间关闭时静默回退到主窗口，未返回文档承诺的 `selection_required: true`

- **状态**：`已修复`（`4cd7ef9`）；修复日期 2026-12-18；涉及 `crates/gpui-pilot/src/client.rs`、`crates/gpui-pilot/tests/wire_faults.rs`、`crates/gpui-pilot/README.md`、`docs/ui-review.zh-CN.md`
- **根因**：`Session::windows` 未核对已钉选的 `selected_window` 是否仍在列表中，且 `Session::observe_until` 仅在断线时设置 `selection_required`，外部关闭钉选窗口时未触发强制重选。
- **修复**：在 `Session::windows` 与 `Session::observe_until` 发现已钉选窗口从 `list_windows` 消失时立即清空 `selected_window`/`frame` 并置位 `selection_required = true`（保留动作自身关闭窗口时返回 `window_closed` 的契约），同步更新 README 与中文文档。
- **验证**：`cargo test -p gpui-pilot --no-default-features`（44 passed，含新增 `external_pinned_window_close_requires_explicit_reselection_via_windows` 与 `observe_externally_closed_pinned_window_sets_selection_required`）及 `python3 -m unittest scripts/test_ui_review.py`（16 passed）。
- **完整排查记录**：`git show bf42bff:docs/bugs.md`

---

<a id="bug-113"></a>
## BUG-113　Pilot 等待静止界面变化时，临近截止仍发起读取导致断连

- **状态** `已修复` · P2 · 2026-12-18 · `crates/gpui-pilot/src/client/observe.rs`
- **根因** 在 `0f4e658` 上，`snapshot(since)` 休眠前检查剩余预算，醒来后直接发起下一次读取。隔离 Sedna OSR 空白页上设置 600 ms 等待，每次只读回复最少经过 60 ms 才转发。已有 4 次有效采样，仍在只剩 11–18 ms 时发起第 5 次读取，导致连接被作废。运行 `20261218-171516-754366` 的限速组 4/4 断连，直接转发组 0/4 断连。
- **修复** 预留至少 20 ms 或本轮最长读取耗时的两倍，休眠后重新检查。预算不足就返回最近一次完整采样和可继续使用的版本。真实传输失败仍作废连接，避免 [BUG-103](#bug-103) 的迟到回复污染下次操作。
- **验证** 新增 `tests/wire_faults.rs::slow_idle_watch_keeps_connection_and_returns_reusable_revision`，复核无变化、复用版本和后续变化。实机 `20261218-173357-628574/latency.jsonl` 复跑同一延迟序列，两组均 4/4 正常。另一次直连 `20261218-173403-215123/idle.jsonl` 的 12 次等待全部正常。受控延迟用于复现，不能据此估计日常发生率。

---

<a id="bug-114"></a>
## BUG-114　安静模式下 Agent 操控指示（灵动岛、发光框、光标）和 Esc 接管波及同 Space 其他标签页

- **状态** `已修复` · P2 · 2026-12-19 · `app/src/browser/{agent,agent_island}.rs`
- **根因** 在 `agents_quiet: true` 下，用户自有标签页上的输入屏蔽已通过 `should_guard_agent_input_decision`（`agent_on_shown_tab` 与 `active_is_user_tab`）放开，但 `render_agent_page_frame`、`render_agent_cursor`、`sync_takeover_overlay`、`move_takeover_cursor`、`island_mode_for_browser` 和 `agent_key` 的普通 `Esc` 停止分支仍按 Space 级 `active_space_agent()` / `agent_is_working()` 判断，导致发光框、虚拟光标/原生光标浮层、灵动岛与 `Esc` 接管外溢到同 Space 的其他用户标签页。
- **修复** 在 `app/src/browser/agent.rs` 新增与 `should_guard_agent_input_decision` 严格对齐的纯函数 `should_show_agent_page_chrome(on_shown_tab, is_agent_window, agents_quiet, active_is_user_tab)` 与 `should_show_agent_island(..., urgent_prompt)` 及对应的 `BrowserWindow` 判定方法；将发光框、光标渲染、`sync_takeover_overlay`、`move_takeover_cursor` 及普通 `Esc` 停止快捷方式收口至 `should_show_agent_chrome_on_active_tab()`（避免非 Agent 用户页闪烁原生浮层，同时确保受屏蔽的副 Agent 标签页仍保留发光框、灵动岛与 `Esc` 恢复路径，并保留 `pending_approval` 的 `Esc` 拒绝审批）；在 `app/src/browser/agent_island.rs` 的 `island_mode_for_browser` 改用 `should_show_agent_island_on_active_tab(agent)`（仅在 `pending_approval` 或 `needs_user` 等紧急提示时跨标签页保留）。
- **验证** `should_show_agent_page_chrome` / `should_show_agent_island` 单元测试覆盖 `on_shown_tab`、`is_agent_window`、`agents_quiet`、`active_is_user_tab`、`urgent_prompt` 全组合及与输入屏蔽的一致性；提交 `e2662f9` 及后续评审修正提交。注：本次为用户直接报告并确认立即修复，未额外启动 `gpui-pilot` 实机复现。

---

<a id="bug-116"></a>
## BUG-116　Agent Space / Session / Task 生命周期错配

- **状态** `已修复` · P1 · 2026-12-21 · `crates/orbit-agent/assets/SKILL.md`, `crates/orbit-agent/src/script/{session_host.rs,sdk.d.ts}`, `crates/orbit-agent/src/{bin/orbit.rs,tools.rs,mcp.rs}`, `app/src/agent/{mod.rs,tools/tabs.rs,tools/tasks.rs,tools/workspace.rs}`, `app/src/browser/{spaces.rs,agent.rs}`（注：`BUG-115` 由并行分支 `docs/bug-115` 占用）
- **根因** (1) `session_host.rs` 的 15 分钟空闲 TTL 与 Space/Task 绑定解耦，重连后不恢复原 `space_id`/`task_id`；(2) `release({ keep: "all" })` 无条件从 `Agents.tasks` 删除 `task_id`，且 `task_list`/`task_claim` 检查 `has_controlled_space` 而非 `has_space`；(3) `tabs.rs` 中 `plain` 排除 `space_arg`/`task_id` 导致同 URL 重复开标签；(4) `Space::should_persist()` 与断连清理未保护 `keep_warm: true` 的 TaskSpace；(5) `watch`/`skill poll` 缺失 `--space`/`--task-id`/`--session` 且 `watch` 硬编码 `new_tab: true`；(6) `SKILL.md`、MCP instructions、`sdk.d.ts` 与 `tools.rs` 遗漏 `task_id`/`orbit.task` 并误述 `script(session)` 隔离 Space。实机复现（A–D）：同 `--session` `release({ keep: "all" })` 后新建 Space（`1797829945214` → `1797829973025`），`set_warm: true` 断连被销毁（`1797830006038` → `1797830021119`），`release({ keep: "all" })` 清空 `task_id`（`1797830036236` → `1797830066379`），`open("about:blank", { task_id | space })` 堆积 3 个标签（`t69` → `t70` → `t71`）。
- **修复** 后端移除 `tabs.rs` `plain` 对 `space`/`task_id` 的排除；`workspace.rs` 在 `!matches!(keep, Keep::None)` 时保留 `PersistentTask` 为 `Detached` 并记录 `Agent.last_delivered_space_id`（`spaces` 响应可选返回）；`tasks.rs` 的 `task_list`/`task_claim` 改为 `has_space` 且 `agent_reclaim_task_space` 支持回收已释放的持久 Space；`Space::should_persist()` 与断连清理保护 `keep_warm: true`。CLI/Session 在 `session_host.rs` 新增 `0600` `.binding.json`（空闲 TTL 退出保留，`close`/`reset` 删除）并在重连时按 `task claim` / `switch_space` 自动重附着，运行后按 `current` → `last_delivered_space_id` → 存活 `prev.space_id` 同步；为 `run`/`watch`/`skill poll` 增加 `--space`/`--task-id`（env `SEDNA_SPACE`/`SEDNA_TASK_ID`）及 `watch`/`skill poll` 的 `--session`，移除 `watch` 硬编码 `new_tab: true`，封装 `ScriptBinding`。文档/Prompt 更新 `SKILL.md`、MCP `SLIM_INSTRUCTIONS`/`SHARED_INSTRUCTIONS`、`sdk.d.ts`（补齐 `task_id` 与 `orbit.task`）、`tools.rs`（澄清 `script.session` 仅隔离 QuickJS 运行时）及 `docs_tools.rs` 契约校验，并同步本地 `~/.gemini/config/skills/sedna-browser/SKILL.md`。
- **验证** `just fmt-check && just clippy && just test` 全量通过（exit 0）：`orbit-browser` `551 passed`、`orbit-agent` lib `208 passed` / bin `14 passed` / `cli_dx` `8 passed` / `docs_tools` `6 passed`、`test_*.py` `152 passed`。

---

<a id="bug-117"></a>
## BUG-117　活跃 `--session` 连接在 `release({ keep })` / `detach` 后跳过 `.binding.json` 自动重附着

- **状态** `已修复` · P1 · 2026-12-21 · `crates/orbit-agent/src/script/session_host.rs`（注：`BUG-115` 由并行分支 `docs/bug-115` 占用）
- **根因** `BUG-116` 修复后，`session_host.rs` 仅在 `freshly_connected == true`（新建或空闲断连重连）时调用 `restore_persisted_binding`。若具名会话在 15 分钟空闲 TTL 内连续运行，上一轮脚本调用 `release({ keep: [...] })` 或 `task("detach")` 已使后端清空该连接的 `agent.space_id`，下一轮复用同一活跃连接时未重新附着 `.binding.json` 中的 `task_id`/`space_id`，导致再次 `open()` 时新建 Space。实机审计复现（`agent-audit.jsonl`）：`devin-win` 在同一活跃连接 `conn=1`（14:57–15:14，间隔 3–5 分钟）连续新建 6 个 `Devin Windows SWE-2.1` Space（`1797836257794`–`1797837289790`）；16:07 空闲超时重连 `conn=2` 后则触发 `switch_space("1797837289790")` 正常复用。
- **修复** 在 `serve_session_with_ready` / `handle_connection` 中增加 `workspace_attached: AtomicBool` 跟踪当前活跃连接是否仍附着于具体 Space；让 `sync_binding_after_run` 返回 `current.is_some()`（`release`/`detach` 后为 `false`）；当 `!freshly_connected` 且未传显式 `--space`/`--task-id`、且 `!workspace_attached` 时，在运行脚本前自动调用 `restore_persisted_binding` 重新附着回已保存的 `task_id`/`space_id`（`reset: true` 会先删除 `.binding.json`，不触发重附着；仍处于附着状态时不重复发 `switch_space`）。
- **验证** `just fmt-check && just clippy && cargo test -p orbit-agent` 全量通过（exit 0）：`orbit-agent` lib `209 passed`（含新增 `active_connection_reattaches_after_keep_release_without_reconnecting`）、bin `14 passed`、`cli_dx` `8 passed`、`docs_tools` `6 passed`、`prompt_examples` `2 passed`、`sdk_bugs` `9 passed`、`sdk_changes` `5 passed`、`sdk_structure` `10 passed`。
