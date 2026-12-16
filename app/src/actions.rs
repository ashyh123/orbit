//! Every command the browser has, its keyboard shortcut, and where it sits in
//! the menu bar.
//!
//! The shortcuts follow Arc's, plus the Chrome and macOS ones people expect.
//! gpui matches key bindings before the focused element sees the key, so these
//! work while a web page has focus and never reach the page.

use gpui::{actions, Action, App, KeyBinding, Menu, MenuItem, OsAction};

actions!(
    orbit_browser,
    [
        // Tabs
        NewTab,
        CloseTab,
        ReopenClosedTab,
        // The History menu's Recently Closed, most recent first.
        ReopenClosed1,
        ReopenClosed2,
        ReopenClosed3,
        ReopenClosed4,
        ReopenClosed5,
        ReopenClosed6,
        ReopenClosed7,
        ReopenClosed8,
        ReopenClosed9,
        ReopenClosed10,
        TogglePin,
        ClearUnpinnedTabs,
        DuplicateTab,
        MuteAllTabs,
        UnmuteAllTabs,
        NextTab,
        PreviousTab,
        RecentTab,
        ActivateTab1,
        ActivateTab2,
        ActivateTab3,
        ActivateTab4,
        ActivateTab5,
        ActivateTab6,
        ActivateTab7,
        ActivateTab8,
        ActivateLastTab,
        CopyUrl,
        CopyUrlAsMarkdown,
        CopyPageAsMarkdown,
        PinContextForAgent,
        PasteAndGo,
        ViewSource,
        // Spaces
        NewSpace,
        EditSpace,
        DeleteSpace,
        NextSpace,
        PreviousSpace,
        ActivateSpace1,
        ActivateSpace2,
        ActivateSpace3,
        ActivateSpace4,
        ActivateSpace5,
        ActivateSpace6,
        ActivateSpace7,
        ActivateSpace8,
        ActivateSpace9,
        // Page
        FocusAddressBar,
        Back,
        Forward,
        Reload,
        HardReload,
        StopLoading,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        Find,
        FindNext,
        FindPrevious,
        ToggleHintMode,
        DevTools,
        Print,
        SaveAsPdf,
        ReaderMode,
        PictureInPicture,
        ToggleAgentPip,
        ToggleLittleLinks,
        // Orbit's own pages
        ShowAbout,
        ShowSettings,
        ShowImport,
        ShowHistory,
        ShowDownloads,
        ShowAgentActivity,
        ShowPasswords,
        ShowSiteInfo,
        ManageExtensions,
        ShowExtensions,
        LoadUnpackedExtension,
        InstallUblockLite,
        // Editing, routed to the address bar, the find bar, or the page
        Undo,
        Redo,
        Cut,
        Copy,
        Paste,
        SelectAll,
        // Window and app
        ToggleSidebar,
        ToggleSplitView,
        NewWindow,
        NewPrivateWindow,
        CloseWindow,
        ToggleFullscreen,
        Minimize,
        ZoomWindow,
        BringAllToFront,
        Hide,
        HideOthers,
        MakeDefaultBrowser,
        Quit,
        // Help
        SendFeedback,
        ShowKnownIssues,
        ShowWebsite,
        ShowPrivacyPolicy,
    ]
);

/// Defines the key bindings and the list of their keystrokes from one table.
macro_rules! shortcuts {
    ($($(#[$comment:meta])* ($keys:literal, $action:expr)),* $(,)?) => {
        pub fn bind_keys(cx: &mut App) {
            cx.bind_keys([$($(#[$comment])* KeyBinding::new($keys, $action, None)),*]);
        }

        /// Every shortcut's keystroke, in gpui binding syntax.
        const ALL_SHORTCUTS: &[&str] = &[$($(#[$comment])* $keys),*];
    };
}

shortcuts![
    // Arc: everyday use
    ("secondary-t", NewTab),
    ("secondary-n", NewWindow),
    ("secondary-shift-n", NewPrivateWindow),
    ("secondary-w", CloseTab),
    ("secondary-shift-w", CloseWindow),
    ("secondary-shift-t", ReopenClosedTab),
    ("secondary-d", TogglePin),
    ("secondary-shift-c", CopyUrl),
    ("secondary-shift-alt-c", CopyUrlAsMarkdown),
    ("secondary-shift-m", CopyPageAsMarkdown),
    ("secondary-l", FocusAddressBar),
    ("secondary-s", ToggleSidebar),
    ("ctrl-shift-s", ToggleSplitView),
    ("secondary-shift-k", ClearUnpinnedTabs),
    // Arc: quick navigation
    ("secondary-1", ActivateTab1),
    ("secondary-2", ActivateTab2),
    ("secondary-3", ActivateTab3),
    ("secondary-4", ActivateTab4),
    ("secondary-5", ActivateTab5),
    ("secondary-6", ActivateTab6),
    ("secondary-7", ActivateTab7),
    ("secondary-8", ActivateTab8),
    ("secondary-9", ActivateLastTab),
    ("ctrl-tab", RecentTab),
    #[cfg(target_os = "macos")]
    ("cmd-alt-down", NextTab),
    #[cfg(target_os = "macos")]
    ("cmd-alt-up", PreviousTab),
    #[cfg(not(target_os = "macos"))]
    ("ctrl-pagedown", NextTab),
    #[cfg(not(target_os = "macos"))]
    ("ctrl-pageup", PreviousTab),
    // Arc: spaces
    #[cfg(target_os = "macos")]
    ("ctrl-1", ActivateSpace1),
    #[cfg(target_os = "macos")]
    ("ctrl-2", ActivateSpace2),
    #[cfg(target_os = "macos")]
    ("ctrl-3", ActivateSpace3),
    #[cfg(target_os = "macos")]
    ("ctrl-4", ActivateSpace4),
    #[cfg(target_os = "macos")]
    ("ctrl-5", ActivateSpace5),
    #[cfg(target_os = "macos")]
    ("ctrl-6", ActivateSpace6),
    #[cfg(target_os = "macos")]
    ("ctrl-7", ActivateSpace7),
    #[cfg(target_os = "macos")]
    ("ctrl-8", ActivateSpace8),
    #[cfg(target_os = "macos")]
    ("ctrl-9", ActivateSpace9),
    #[cfg(not(target_os = "macos"))]
    ("alt-1", ActivateSpace1),
    #[cfg(not(target_os = "macos"))]
    ("alt-2", ActivateSpace2),
    #[cfg(not(target_os = "macos"))]
    ("alt-3", ActivateSpace3),
    #[cfg(not(target_os = "macos"))]
    ("alt-4", ActivateSpace4),
    #[cfg(not(target_os = "macos"))]
    ("alt-5", ActivateSpace5),
    #[cfg(not(target_os = "macos"))]
    ("alt-6", ActivateSpace6),
    #[cfg(not(target_os = "macos"))]
    ("alt-7", ActivateSpace7),
    #[cfg(not(target_os = "macos"))]
    ("alt-8", ActivateSpace8),
    #[cfg(not(target_os = "macos"))]
    ("alt-9", ActivateSpace9),
    #[cfg(target_os = "macos")]
    ("cmd-alt-right", NextSpace),
    #[cfg(target_os = "macos")]
    ("cmd-alt-left", PreviousSpace),
    #[cfg(not(target_os = "macos"))]
    ("ctrl-alt-right", NextSpace),
    #[cfg(not(target_os = "macos"))]
    ("ctrl-alt-left", PreviousSpace),
    // Chrome's tab cycling, which Arc also honors
    #[cfg(target_os = "macos")]
    ("cmd-}", NextTab),
    #[cfg(target_os = "macos")]
    ("cmd-{", PreviousTab),
    #[cfg(target_os = "macos")]
    ("cmd-[", Back),
    #[cfg(target_os = "macos")]
    ("cmd-]", Forward),
    #[cfg(not(target_os = "macos"))]
    ("alt-left", Back),
    #[cfg(not(target_os = "macos"))]
    ("alt-right", Forward),
    // Arc: other
    ("secondary-r", Reload),
    ("secondary-shift-r", HardReload),
    ("secondary-.", StopLoading),
    ("secondary-=", ZoomIn),
    ("secondary-+", ZoomIn),
    ("secondary--", ZoomOut),
    ("secondary-0", ZoomReset),
    ("secondary-f", Find),
    ("secondary-g", FindNext),
    ("secondary-shift-g", FindPrevious),
    ("secondary-shift-f", ToggleHintMode),
    #[cfg(target_os = "macos")]
    ("cmd-alt-i", DevTools),
    #[cfg(not(target_os = "macos"))]
    ("secondary-shift-i", DevTools),
    ("secondary-u", ViewSource),
    ("secondary-p", Print),
    ("secondary-y", ShowHistory),
    ("secondary-shift-j", ShowDownloads),
    ("secondary-,", ShowSettings),
    // Editing
    ("secondary-z", Undo),
    ("secondary-shift-z", Redo),
    ("secondary-x", Cut),
    ("secondary-c", Copy),
    ("secondary-v", Paste),
    ("secondary-a", SelectAll),
    // Window / app
    #[cfg(target_os = "macos")]
    ("ctrl-cmd-f", ToggleFullscreen),
    #[cfg(not(target_os = "macos"))]
    ("f11", ToggleFullscreen),
    #[cfg(target_os = "macos")]
    ("cmd-m", Minimize),
    #[cfg(target_os = "macos")]
    ("cmd-h", Hide),
    #[cfg(target_os = "macos")]
    ("cmd-alt-h", HideOthers),
    #[cfg(target_os = "macos")]
    ("cmd-q", Quit),
    #[cfg(not(target_os = "macos"))]
    ("secondary-q", Quit),
];

/// Keys that belong to whatever has the keyboard, the page included.
const EDITING_SHORTCUTS: &[&str] = &[
    "secondary-z",
    "secondary-shift-z",
    "secondary-x",
    "secondary-c",
    "secondary-v",
    "secondary-a",
];

/// The shortcuts the browser runs while a web page has the keyboard. In
/// windowed mode keys go straight to the page's own view, so these are handed
/// over (see `WebviewOptions::reserved_shortcuts`): tab, window and app keys
/// before the page sees them, the rest only when the page leaves them
/// unhandled. Editing keys are left for the page.
pub fn browser_shortcuts() -> Vec<String> {
    ALL_SHORTCUTS
        .iter()
        .filter(|keys| !EDITING_SHORTCUTS.contains(keys))
        .map(|keys| keys.to_string())
        .collect()
}

/// Something the command bar can run.
pub struct Command {
    /// Canonical English ID, and what `page.js` may ask for by name.
    pub name: &'static str,
    /// Simplified Chinese label shown when `UiLanguage::ZhCn` is active.
    pub label_zh: &'static str,
    /// Other words for it, for finding it by.
    pub also: &'static str,
    pub icon: &'static str,
    pub action: fn() -> Box<dyn Action>,
}

impl Command {
    /// Display label for the active UI language.
    pub fn label(&self) -> &'static str {
        if crate::i18n::is_zh() {
            self.label_zh
        } else {
            self.name
        }
    }
}

/// Defines the command bar's commands from one table.
macro_rules! commands {
    ($(($name:expr, $label_zh:expr, $also:literal, $icon:literal, $action:expr)),* $(,)?) => {
        pub const COMMANDS: &[Command] = &[$(Command {
            name: $name,
            label_zh: $label_zh,
            also: $also,
            icon: $icon,
            action: || Box::new($action),
        }),*];
    };
}

commands![
    (
        "Install uBlock Origin Lite",
        "安装 uBlock Origin Lite",
        "ublock block ads adblock",
        "puzzle",
        InstallUblockLite
    ),
    ("Close Tab", "关闭标签页", "", "x", CloseTab),
    ("Close Window", "关闭窗口", "window", "x", CloseWindow),
    (
        "Reopen Closed Tab",
        "重新打开关闭的标签页",
        "undo",
        "refresh",
        ReopenClosedTab
    ),
    ("Pin Tab", "固定标签页", "unpin", "pin", TogglePin),
    (
        "Clear Today",
        "清除今日标签页",
        "unpinned tabs",
        "trash",
        ClearUnpinnedTabs
    ),
    (
        "Duplicate Tab",
        "复制标签页",
        "copy clone",
        "copy",
        DuplicateTab
    ),
    (
        "Mute All Tabs",
        "静音所有标签页",
        "sound silence quiet",
        "volume-3",
        MuteAllTabs
    ),
    (
        "Unmute All Tabs",
        "取消静音所有标签页",
        "sound",
        "volume",
        UnmuteAllTabs
    ),
    ("Copy URL", "复制网址", "address link", "code", CopyUrl),
    (
        "Copy URL as Markdown",
        "将网址复制为 Markdown",
        "address link",
        "code",
        CopyUrlAsMarkdown
    ),
    (
        "Copy Page as Markdown",
        "将页面复制为 Markdown",
        "markdown article text copy",
        "copy",
        CopyPageAsMarkdown
    ),
    (
        "Pin Page for Agents (MCP)",
        "为 Agent 固定页面 (MCP)",
        "agent context pin resource mcp",
        "pin",
        PinContextForAgent
    ),
    (
        "Paste and Go",
        "粘贴并前往",
        "clipboard open",
        "clipboard",
        PasteAndGo
    ),
    ("Reload", "重新加载", "refresh", "refresh", Reload),
    (
        "Hard Reload",
        "强制重新加载",
        "refresh cache",
        "refresh",
        HardReload
    ),
    ("Back", "后退", "", "arrow-left", Back),
    ("Forward", "前进", "", "arrow-right", Forward),
    ("Find in Page", "在页面中查找", "search", "search", Find),
    (
        "Keyboard Hints",
        "键盘提示",
        "vimium hint mode click links",
        "pointer",
        ToggleHintMode
    ),
    ("Reader Mode", "阅读模式", "article", "book", ReaderMode),
    (
        "Picture in Picture",
        "画中画",
        "pip float video",
        "device-tv",
        PictureInPicture
    ),
    (
        "Toggle Agent PiP Monitor",
        "切换 Agent 画中画监视器",
        "agent pip floating monitor",
        "device-tv",
        ToggleAgentPip
    ),
    (
        "Developer Tools",
        "开发者工具",
        "inspect devtools",
        "code",
        DevTools
    ),
    ("Zoom In", "放大", "bigger", "plus", ZoomIn),
    ("Zoom Out", "缩小", "smaller", "minus", ZoomOut),
    ("Actual Size", "实际大小", "zoom reset", "search", ZoomReset),
    (
        "Toggle Sidebar",
        "切换边栏",
        "hide show",
        "layout-sidebar-left-collapse",
        ToggleSidebar
    ),
    ("New Space", "新建空间", "", "plus", NewSpace),
    (
        "Edit Space",
        "编辑空间",
        "rename theme",
        "pencil",
        EditSpace
    ),
    ("Next Space", "下一个空间", "", "arrow-right", NextSpace),
    (
        "Previous Space",
        "上一个空间",
        "",
        "arrow-left",
        PreviousSpace
    ),
    ("New Window", "新建窗口", "", "plus", NewWindow),
    (
        "New Private Window",
        "新建无痕窗口",
        "incognito",
        "eye-off",
        NewPrivateWindow
    ),
    (
        concat!(
            "Make ",
            crate::brand::short_name!(),
            " Your Default Browser"
        ),
        concat!("将 ", crate::brand::short_name!(), " 设为默认浏览器"),
        "default",
        "world",
        MakeDefaultBrowser
    ),
    (
        concat!("About ", crate::brand::short_name!()),
        concat!("关于 ", crate::brand::short_name!()),
        "version license credits",
        "world",
        ShowAbout
    ),
    (
        "Little Windows for Links from Other Apps",
        "用小窗打开其他应用的链接",
        "peek",
        "world",
        ToggleLittleLinks
    ),
    (
        "Settings",
        "设置",
        "preferences options",
        "settings",
        ShowSettings
    ),
    (
        "Import from Another Browser",
        "从其他浏览器导入",
        "chrome arc safari edge brave firefox cookies bookmarks history migrate",
        "download",
        ShowImport
    ),
    ("History", "历史记录", "visited", "history", ShowHistory),
    ("Downloads", "下载", "files", "download", ShowDownloads),
    (
        "Agent Activity",
        "Agent 活动",
        "audit log calls",
        "code",
        ShowAgentActivity
    ),
    (
        "Passwords",
        "密码",
        "saved logins sign-ins password manager",
        "key",
        ShowPasswords
    ),
    (
        "Site Info",
        "网站信息",
        "connection certificate secure permissions camera microphone location",
        "adjustments-horizontal",
        ShowSiteInfo
    ),
    (
        "Extensions",
        "扩展",
        "add-ons plugins list",
        "puzzle",
        ShowExtensions
    ),
    (
        "Manage Extensions",
        "管理扩展",
        "add-ons plugins",
        "puzzle",
        ManageExtensions
    ),
    (
        "Add Extension from Folder",
        "从文件夹添加扩展",
        "unpacked extensions",
        "puzzle",
        LoadUnpackedExtension
    ),
    (
        "Send Feedback",
        "发送反馈",
        "report problem bug help mail",
        "message-circle",
        SendFeedback
    ),
    (
        "Known Issues",
        "已知问题",
        "help problems bugs",
        "alert-triangle",
        ShowKnownIssues
    ),
    (
        concat!(crate::brand::short_name!(), " Website"),
        concat!(crate::brand::short_name!(), " 网站"),
        "help home page",
        "world",
        ShowWebsite
    ),
    (
        "Privacy Policy",
        "隐私政策",
        "help data",
        "lock",
        ShowPrivacyPolicy
    ),
];

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}')
}

/// How well a command fits what was typed, lower being better.
fn command_fit(command: &Command, query: &str) -> Option<u8> {
    let name = command.name.to_lowercase();
    let label_zh = command.label_zh.to_lowercase();
    let has_cjk = query.chars().any(is_cjk);
    let word_starts = |text: &str| text.split_whitespace().any(|word| word.starts_with(query));
    if label_zh.starts_with(query) || name.starts_with(query) {
        Some(0)
    } else if word_starts(&label_zh) || word_starts(&name) {
        Some(1)
    } else if word_starts(command.also)
        || (has_cjk && label_zh.contains(query))
        || ((name.contains(query) || label_zh.contains(query)) && query.chars().count() >= 4)
    {
        Some(2)
    } else {
        None
    }
}

/// The commands that fit what was typed, best first.
pub fn matching_commands(query: &str) -> Vec<&'static Command> {
    let query = query.trim().to_lowercase();
    if query.is_empty() || (!query.chars().any(is_cjk) && query.chars().count() < 2) {
        return Vec::new();
    }
    let mut found: Vec<_> = COMMANDS
        .iter()
        .filter_map(|command| Some((command_fit(command, &query)?, command)))
        .collect();
    found.sort_by_key(|(fit, _)| *fit);
    found.into_iter().map(|(_, command)| command).collect()
}

/// A command by its exact English or Chinese name.
pub fn command_named(name: &str) -> Option<&'static Command> {
    COMMANDS
        .iter()
        .find(|command| command.name == name || command.label_zh == name)
}

/// Whether the browser itself uses a keystroke.
pub fn is_browser_shortcut(keystroke: &gpui::Keystroke) -> bool {
    ALL_SHORTCUTS.iter().any(|keys| {
        gpui::Keystroke::parse(keys)
            .is_ok_and(|ours| ours.modifiers == keystroke.modifiers && ours.key == keystroke.key)
    })
}

/// How many closed tabs the History menu lists.
pub const RECENTLY_CLOSED: usize = 10;

/// The command that reopens a closed tab, counted from the most recent.
fn reopen_closed(index: usize) -> Option<Box<dyn Action>> {
    let builders: [fn() -> Box<dyn Action>; RECENTLY_CLOSED] = [
        || Box::new(ReopenClosed1),
        || Box::new(ReopenClosed2),
        || Box::new(ReopenClosed3),
        || Box::new(ReopenClosed4),
        || Box::new(ReopenClosed5),
        || Box::new(ReopenClosed6),
        || Box::new(ReopenClosed7),
        || Box::new(ReopenClosed8),
        || Box::new(ReopenClosed9),
        || Box::new(ReopenClosed10),
    ];
    builders.get(index).map(|f| f())
}

macro_rules! on_edit_actions {
    ($el:expr, $cx:expr, $handler:expr) => {
        $el.on_action($cx.listener(|this, _: &$crate::actions::Undo, w, cx| {
            $handler(this, gpui_cef::EditCommand::Undo, w, cx)
        }))
        .on_action($cx.listener(|this, _: &$crate::actions::Redo, w, cx| {
            $handler(this, gpui_cef::EditCommand::Redo, w, cx)
        }))
        .on_action($cx.listener(|this, _: &$crate::actions::Cut, w, cx| {
            $handler(this, gpui_cef::EditCommand::Cut, w, cx)
        }))
        .on_action($cx.listener(|this, _: &$crate::actions::Copy, w, cx| {
            $handler(this, gpui_cef::EditCommand::Copy, w, cx)
        }))
        .on_action($cx.listener(|this, _: &$crate::actions::Paste, w, cx| {
            $handler(this, gpui_cef::EditCommand::Paste, w, cx)
        }))
        .on_action($cx.listener(|this, _: &$crate::actions::SelectAll, w, cx| {
            $handler(this, gpui_cef::EditCommand::SelectAll, w, cx)
        }))
    };
}
pub(crate) use on_edit_actions;

/// Routes the six standard editing actions (`Undo`, `Redo`, `Cut`, `Copy`,
/// `Paste`, `SelectAll`) to a `Webview`. Bubble-phase `on_action` stops
/// propagation by default, so actions handled here never leak to an enclosing
/// `BrowserWindow`.
pub fn on_webview_edit_actions(
    mut el: gpui::Div,
    page: gpui::Entity<gpui_cef::Webview>,
) -> gpui::Div {
    use gpui::InteractiveElement as _;
    use gpui_cef::EditCommand;

    macro_rules! bind {
        ($action:ty, $cmd:expr) => {{
            let page = page.clone();
            el = el.on_action(move |_: &$action, _window, cx| {
                page.read(cx).edit($cmd);
            });
        }};
    }
    bind!(Undo, EditCommand::Undo);
    bind!(Redo, EditCommand::Redo);
    bind!(Cut, EditCommand::Cut);
    bind!(Copy, EditCommand::Copy);
    bind!(Paste, EditCommand::Paste);
    bind!(SelectAll, EditCommand::SelectAll);
    el
}

/// What right-clicking Orbit's icon in the Dock offers.
pub fn dock_menu() -> Vec<MenuItem> {
    use crate::i18n::t;
    vec![
        MenuItem::action(t("新建窗口", "New Window"), NewWindow),
        MenuItem::action(t("新建无痕窗口", "New Private Window"), NewPrivateWindow),
    ]
}

/// The menu bar. Each item shows its shortcut, which makes the bindings above
/// discoverable.
pub fn menus(recently_closed: &[String]) -> Vec<Menu> {
    use crate::i18n::t;
    fn menu(name: &'static str, items: Vec<MenuItem>) -> Menu {
        Menu {
            name: name.into(),
            items,
            disabled: false,
        }
    }
    let mut history = vec![
        MenuItem::action(t("后退", "Back"), Back),
        MenuItem::action(t("前进", "Forward"), Forward),
        MenuItem::separator(),
        MenuItem::action(t("显示所有历史记录", "Show All History"), ShowHistory),
    ];
    let closed: Vec<MenuItem> = recently_closed
        .iter()
        .enumerate()
        .filter_map(|(index, title)| {
            Some(MenuItem::Action {
                name: title.clone().into(),
                action: reopen_closed(index)?,
                os_action: None,
                checked: false,
                disabled: false,
            })
        })
        .collect();
    if !closed.is_empty() {
        history.push(MenuItem::separator());
        history.push(MenuItem::submenu(menu(
            t("最近关闭的标签页", "Recently Closed"),
            closed,
        )));
    }

    vec![
        menu(
            crate::brand::NAME,
            vec![
                MenuItem::action(
                    t(
                        concat!("关于 ", crate::brand::short_name!()),
                        concat!("About ", crate::brand::short_name!()),
                    ),
                    ShowAbout,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    t("检查更新…", "Check for Updates…"),
                    crate::updates::CheckForUpdates,
                ),
                MenuItem::action(
                    t(
                        concat!("将 ", crate::brand::short_name!(), " 设为默认浏览器…"),
                        concat!(
                            "Make ",
                            crate::brand::short_name!(),
                            " Your Default Browser…"
                        ),
                    ),
                    MakeDefaultBrowser,
                ),
                MenuItem::action(t("设置…", "Settings…"), ShowSettings),
                MenuItem::action(t("扩展…", "Extensions…"), ManageExtensions),
                MenuItem::separator(),
                MenuItem::action(
                    t(
                        concat!("隐藏 ", crate::brand::name!()),
                        concat!("Hide ", crate::brand::name!()),
                    ),
                    Hide,
                ),
                MenuItem::action(t("隐藏其他", "Hide Others"), HideOthers),
                MenuItem::separator(),
                MenuItem::action(
                    t(
                        concat!("退出 ", crate::brand::name!()),
                        concat!("Quit ", crate::brand::name!()),
                    ),
                    Quit,
                ),
            ],
        ),
        menu(
            t("文件", "File"),
            vec![
                MenuItem::action(t("新建标签页", "New Tab"), NewTab),
                MenuItem::action(t("新建窗口", "New Window"), NewWindow),
                MenuItem::action(t("新建无痕窗口", "New Private Window"), NewPrivateWindow),
                MenuItem::action(t("打开位置…", "Open Location…"), FocusAddressBar),
                MenuItem::separator(),
                MenuItem::action(t("关闭标签页", "Close Tab"), CloseTab),
                MenuItem::action(t("关闭窗口", "Close Window"), CloseWindow),
                MenuItem::action(
                    t("重新打开关闭的标签页", "Reopen Closed Tab"),
                    ReopenClosedTab,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    t("从其他浏览器导入…", "Import from Another Browser…"),
                    ShowImport,
                ),
                MenuItem::separator(),
                MenuItem::action(t("存储为 PDF…", "Save as PDF…"), SaveAsPdf),
                MenuItem::action(t("打印…", "Print…"), Print),
            ],
        ),
        menu(
            t("编辑", "Edit"),
            vec![
                MenuItem::os_action(t("撤销", "Undo"), Undo, OsAction::Undo),
                MenuItem::os_action(t("重做", "Redo"), Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action(t("剪切", "Cut"), Cut, OsAction::Cut),
                MenuItem::os_action(t("拷贝", "Copy"), Copy, OsAction::Copy),
                MenuItem::os_action(t("粘贴", "Paste"), Paste, OsAction::Paste),
                MenuItem::action(t("粘贴并前往", "Paste and Go"), PasteAndGo),
                MenuItem::os_action(t("全选", "Select All"), SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action(t("查找…", "Find…"), Find),
                MenuItem::action(t("查找下一个", "Find Next"), FindNext),
                MenuItem::action(t("查找上一个", "Find Previous"), FindPrevious),
            ],
        ),
        menu(
            t("显示", "View"),
            vec![
                MenuItem::action(t("切换边栏", "Toggle Sidebar"), ToggleSidebar),
                MenuItem::action(t("分屏视图", "Split View"), ToggleSplitView),
                MenuItem::action(t("显示扩展", "Show Extensions"), ShowExtensions),
                MenuItem::action(t("下载", "Downloads"), ShowDownloads),
                MenuItem::separator(),
                MenuItem::action(t("重新加载页面", "Reload Page"), Reload),
                MenuItem::action(t("强制重新加载", "Hard Reload"), HardReload),
                MenuItem::action(t("停止加载", "Stop Loading"), StopLoading),
                MenuItem::separator(),
                MenuItem::action(t("阅读模式", "Reader Mode"), ReaderMode),
                MenuItem::action(t("画中画", "Picture in Picture"), PictureInPicture),
                MenuItem::separator(),
                MenuItem::action(t("放大", "Zoom In"), ZoomIn),
                MenuItem::action(t("缩小", "Zoom Out"), ZoomOut),
                MenuItem::action(t("实际大小", "Actual Size"), ZoomReset),
                MenuItem::separator(),
                MenuItem::action(t("进入全屏幕", "Enter Full Screen"), ToggleFullscreen),
                MenuItem::separator(),
                // What is for people building pages and extensions, out of
                // the way of everyone else.
                MenuItem::submenu(menu(
                    t("开发者", "Developer"),
                    vec![
                        MenuItem::action(t("开发者工具", "Developer Tools"), DevTools),
                        MenuItem::action(t("查看页面源代码", "View Page Source"), ViewSource),
                        MenuItem::separator(),
                        MenuItem::action(
                            t("从文件夹添加扩展…", "Add Extension from Folder…"),
                            LoadUnpackedExtension,
                        ),
                    ],
                )),
            ],
        ),
        // Where a Mac's browsers have it: after View.
        menu(t("历史记录", "History"), history),
        menu(
            t("空间", "Spaces"),
            vec![
                MenuItem::action(t("新建空间", "New Space"), NewSpace),
                MenuItem::action(t("编辑空间…", "Edit Space…"), EditSpace),
                MenuItem::action(t("删除空间…", "Delete Space…"), DeleteSpace),
                MenuItem::separator(),
                MenuItem::action(t("下一个空间", "Next Space"), NextSpace),
                MenuItem::action(t("上一个空间", "Previous Space"), PreviousSpace),
            ],
        ),
        menu(
            t("标签页", "Tabs"),
            vec![
                MenuItem::action(t("固定 / 取消固定标签页", "Pin / Unpin Tab"), TogglePin),
                MenuItem::action(t("复制标签页", "Duplicate Tab"), DuplicateTab),
                MenuItem::action(t("复制网址", "Copy URL"), CopyUrl),
                MenuItem::action(
                    t("将网址复制为 Markdown", "Copy URL as Markdown"),
                    CopyUrlAsMarkdown,
                ),
                MenuItem::action(
                    t("将页面复制为 Markdown", "Copy Page as Markdown"),
                    CopyPageAsMarkdown,
                ),
                MenuItem::action(
                    t("为 Agent 固定页面 (MCP)", "Pin Page for Agents (MCP)"),
                    PinContextForAgent,
                ),
                MenuItem::separator(),
                MenuItem::action(t("下一个标签页", "Next Tab"), NextTab),
                MenuItem::action(t("上一个标签页", "Previous Tab"), PreviousTab),
                MenuItem::action(t("上次使用的标签页", "Last Used Tab"), RecentTab),
                MenuItem::separator(),
                MenuItem::action(t("静音所有标签页", "Mute All Tabs"), MuteAllTabs),
                MenuItem::action(t("取消静音所有标签页", "Unmute All Tabs"), UnmuteAllTabs),
                MenuItem::separator(),
                MenuItem::action(
                    t("清除未固定的标签页", "Clear Unpinned Tabs"),
                    ClearUnpinnedTabs,
                ),
            ],
        ),
        // gpui hands the menu called Window to AppKit, which lists the open
        // windows at the end of it.
        menu(
            t("窗口", "Window"),
            vec![
                MenuItem::action(t("最小化", "Minimize"), Minimize),
                MenuItem::action(t("缩放", "Zoom"), ZoomWindow),
                MenuItem::separator(),
                MenuItem::action(t("前置全部窗口", "Bring All to Front"), BringAllToFront),
            ],
        ),
        // Last, where a Mac app has it, and macOS adds its search to it.
        menu(
            t("帮助", "Help"),
            vec![
                MenuItem::action(t("发送反馈…", "Send Feedback…"), SendFeedback),
                MenuItem::action(t("已知问题", "Known Issues"), ShowKnownIssues),
                MenuItem::separator(),
                MenuItem::action(
                    t(
                        concat!(crate::brand::short_name!(), " 网站"),
                        concat!(crate::brand::short_name!(), " Website"),
                    ),
                    ShowWebsite,
                ),
                MenuItem::action(t("隐私政策", "Privacy Policy"), ShowPrivacyPolicy),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shortcut_is_one_gpui_can_read() {
        for keys in ALL_SHORTCUTS {
            assert!(gpui::Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn no_two_commands_share_a_shortcut() {
        let mut keys = ALL_SHORTCUTS.to_vec();
        keys.sort_unstable();
        let total = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), total);
    }

    #[test]
    fn no_two_commands_parse_to_the_same_keystroke() {
        let mut seen: Vec<(&str, gpui::Keystroke)> = Vec::new();
        for keys in ALL_SHORTCUTS {
            let parsed = gpui::Keystroke::parse(keys).unwrap_or_else(|e| panic!("{keys}: {e}"));
            if let Some((prev_keys, _)) = seen
                .iter()
                .find(|(_, prev)| prev.modifiers == parsed.modifiers && prev.key == parsed.key)
            {
                panic!("shortcut collision: {keys} and {prev_keys} both parse to {parsed:?}");
            }
            seen.push((*keys, parsed));
        }
    }

    #[test]
    fn the_browser_keeps_its_shortcuts_but_leaves_editing_to_the_page() {
        let reserved = browser_shortcuts();
        for keys in [
            "secondary-y",
            "secondary-shift-j",
            "secondary-p",
            "secondary-,",
            "secondary-u",
            "secondary-.",
        ] {
            assert!(reserved.contains(&keys.to_string()), "{keys}");
        }
        assert!(!reserved.contains(&"secondary-c".to_string()));
    }

    fn names(query: &str) -> Vec<&'static str> {
        matching_commands(query)
            .into_iter()
            .map(|command| command.name)
            .collect()
    }

    #[test]
    fn commands_are_found_by_how_their_names_start() {
        assert_eq!(names("close")[0], "Close Tab");
        assert_eq!(names("Copy u")[0], "Copy URL");
        assert_eq!(names("sett"), ["Settings"]);
    }

    #[test]
    fn a_word_in_the_name_finds_a_command() {
        assert_eq!(names("sidebar"), ["Toggle Sidebar"]);
        assert!(names("tab").contains(&"Close Tab"));
    }

    #[test]
    fn other_words_find_it_too_but_come_after_the_name() {
        assert_eq!(names("preferences"), ["Settings"]);
        let found = names("re");
        let position = |name: &str| found.iter().position(|found| *found == name).unwrap();
        assert!(position("Reload") < position("Hard Reload"));
        assert!(!found.contains(&"Forward"));
    }

    #[test]
    fn ads_lead_to_the_blocker() {
        assert_eq!(names("adblock"), ["Install uBlock Origin Lite"]);
    }

    #[test]
    fn the_old_extension_commands_are_still_there() {
        // Show Extensions joined them when the puzzle button went.
        assert_eq!(names("extensions").len(), 3);
        assert!(names("extensions").contains(&"Extensions"));
    }

    #[test]
    fn one_letter_or_nothing_finds_nothing() {
        assert!(names("").is_empty());
        assert!(names("r").is_empty());
        assert!(names("qqq").is_empty());
    }

    #[test]
    fn a_command_can_be_found_by_its_exact_name_only() {
        assert!(command_named("Settings").is_some());
        assert!(command_named("settings").is_none());
    }

    #[test]
    fn the_help_menu_comes_last_and_starts_with_feedback() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            let menus = menus(&[]);
            let help = menus.last().unwrap();
            assert_eq!(help.name.as_ref(), "Help");
            let MenuItem::Action { name, .. } = &help.items[0] else {
                panic!("the first item is not a command");
            };
            assert_eq!(name.as_ref(), "Send Feedback…");
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            let menus = menus(&[]);
            let help = menus.last().unwrap();
            assert_eq!(help.name.as_ref(), "帮助");
            let MenuItem::Action { name, .. } = &help.items[0] else {
                panic!("the first item is not a command");
            };
            assert_eq!(name.as_ref(), "发送反馈…");
        });
        assert_eq!(names("feedback"), ["Send Feedback"]);
        assert_eq!(names("bug")[0], "Send Feedback");
    }

    #[test]
    fn chinese_command_labels_and_matching_work() {
        crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
            let settings = command_named("Settings").unwrap();
            assert_eq!(settings.label(), "设置");
            assert_eq!(command_named("设置").unwrap().name, "Settings");
            assert_eq!(names("设")[0], "Settings");
            assert_eq!(names("设置"), ["Settings"]);
            assert!(names("标签").contains(&"Close Tab"));
        });
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            let settings = command_named("Settings").unwrap();
            assert_eq!(settings.label(), "Settings");
        });
    }

    #[test]
    fn close_window_shortcut_and_command_exist() {
        assert!(browser_shortcuts().contains(&"secondary-shift-w".to_string()));
        assert!(command_named("Close Window").is_some());
    }

    #[test]
    fn every_command_makes_its_action_and_no_name_is_used_twice() {
        let mut seen = std::collections::HashSet::new();
        for command in COMMANDS {
            assert!(seen.insert(command.name), "{}", command.name);
            assert!(!(command.action)().name().is_empty());
        }
    }
}
