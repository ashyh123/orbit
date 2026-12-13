// The Settings page. The browser owns the settings and checks every change;
// this shows what it sends back. Clearing data is the exception, since only an
// extension page can ask Chromium for it.
const element = (id) => document.getElementById(id);
const CHOICE_LABELS = {
  today_archive_hours: (hours) => (hours < 48
    ? orbit.t(`${hours} 小时`, `${hours} hours`)
    : orbit.t(`${hours / 24} 天`, `${hours / 24} days`)),
  tab_sleep_minutes: (minutes) => (minutes < 120
    ? orbit.t(`${minutes} 分钟`, `${minutes} minutes`)
    : orbit.t(`${minutes / 60} 小时`, `${minutes / 60} hours`)),
  space_sleep_minutes: (minutes) => (minutes < 60
    ? orbit.t(`${minutes} 分钟`, `${minutes} minutes`)
    : orbit.t(`${minutes / 60} 小时`, `${minutes / 60} hour`)),
};
let current;
let lastPayload;

const I18N = {
  title: ['设置', 'Settings'],
  tabGeneral: ['常规', 'General'],
  tabAppearance: ['外观', 'Appearance'],
  tabSearch: ['搜索', 'Search'],
  tabTabs: ['标签页', 'Tabs'],
  tabLinks: ['链接', 'Links'],
  tabPrivacy: ['隐私', 'Privacy'],
  tabAgents: ['智能体', 'Agents'],
  tabImport: ['导入', 'Import'],
  tabData: ['数据', 'Data'],
  tabExperimental: ['实验性功能', 'Experimental'],
  uiLanguage: ['界面语言', 'Interface language'],
  uiLanguageNote: ['立即生效，无需重启。', 'Takes effect immediately, no restart needed.'],
  tabBarLayout: ['标签栏位置', 'Tab bar layout'],
  tabBarLayoutNote: ['选择使用左侧垂直侧边栏或顶部水平标签栏。两种布局都会保留右上角的扩展图标与菜单。', 'Choose between the vertical sidebar and the horizontal top tab bar. Extensions and toolbar menus stay in the top right in both layouts.'],
  defaultBrowser: ['默认浏览器', 'Default browser'],
  makeDefault: ['设为默认', 'Make Default'],
  openAtLogin: ['登录时打开 {{short_name}}', 'Open {{short_name}} when you log in'],
  openAtLoginNote: ['也可以在“系统设置 › 登录项”中更改。', 'You can also change this in System Settings, under Login Items.'],
  downloadsDir: ['下载文件夹', 'Downloads folder'],
  downloadsDirNote: ['。重启后生效。', '. Takes effect after a restart.'],
  change: ['更改', 'Change'],
  passwords: ['密码', 'Passwords'],
  passwordsNote: ['管理你保存的登录凭据（查看、修改、删除或导入）。每个配置文件相互独立：此处将打开当前前置空间的密码列表。', 'The sign-ins you chose to save, to look at, change, delete or import. Each profile keeps its own: this opens the list of the Space in front.'],
  open: ['打开', 'Open'],
  languages: ['网页语言', 'Languages'],
  languagesNote: ['用于网站显示与拼写检查，按优先级排列，例如 zh-CN, en-US。重启后生效。', 'For websites and spell check, in order, like en-US, sv-SE. Takes effect after a restart.'],
  translating: ['网页翻译', 'Translating pages'],
  translatingNote: ['{{short_name}} 未内置翻译功能。推荐使用“沉浸式翻译”翻译整页；Google 翻译扩展仅支持划词翻译。', "{{short_name}} has no translator of its own. Immersive Translate does whole pages. Google Translate's extension only does selected text."],
  getImmersive: ['获取沉浸式翻译', 'Get Immersive Translate'],
  appIconTitle: ['应用图标', 'App icon'],
  appIconNote: ['{{short_name}} 运行期间在程序坞中显示所选图标；“访达”中以及退出后的程序坞仍显示第一个图标。', 'On the Dock while {{short_name}} is open. Finder, and the Dock once you quit, show the first one.'],
  appearanceTabBarTitle: ['标签栏位置', 'Tab bar layout'],
  tabBarSidebar: ['侧边栏', 'Sidebar'],
  tabBarSidebarNote: ['左侧竖排标签与空间', 'Vertical tabs and spaces on the left'],
  tabBarTop: ['顶部标签栏', 'Top tabs'],
  tabBarTopNote: ['通用横向标签条，延续圆角主岛', 'Clean horizontal tab strip above the rounded island'],
  appearanceMaterialTitle: ['窗口材质', 'Window material'],
  materialSolid: ['默认实色', 'Solid'],
  materialSolidNote: ['纯净不透明，对比清晰稳定', 'Clean opaque surface with crisp contrast'],
  materialGlass: ['毛玻璃', 'Frosted Glass'],
  materialGlassNote: ['半透明磨砂，透出桌面壁纸光影', 'Translucent frosted surface that lets wallpaper shine through'],
  appearanceTintTitle: ['氛围色调', 'Color tint'],
  appearanceTintNote: ['为侧边栏与窗口框架染上柔和色调，保留内容区纯净阅读感。', 'Tints the sidebar and window frame while keeping web content clean.'],
  appearanceReset: ['恢复默认', 'Reset'],
  tintStrengthLabel: ['氛围浓度', 'Tint strength'],
  strengthSoft: ['极淡 20%', 'Soft 20%'],
  strengthBalanced: ['适中 45%', 'Balanced 45%'],
  strengthRich: ['浓郁 75%', 'Rich 75%'],
  searchEngine: ['搜索引擎', 'Search engine'],
  customEngine: ['自定义引擎', 'Custom engine'],
  customEngineNote: ['输入搜索网址，并用 %s 代替搜索词。', 'Its address, with %s where the search goes.'],
  customNamePh: ['名称', 'Name'],
  customNameAria: ['自定义引擎名称', 'Custom engine name'],
  save: ['保存', 'Save'],
  suggestions: ['搜索建议', 'Search suggestions'],
  suggestionsNote: ['将命令栏中输入的内容发送至搜索引擎以获取建议。网址与关键词搜索不会被发送。', 'Sends what you type in the command bar to your search engine. Addresses and keyword searches are never sent.'],
  keywords: ['关键词搜索', 'Keyword searches'],
  keywordsNote: ['输入关键词、空格及搜索内容即可直达，例如“gh rust”将在 GitHub 搜索。', 'Type the keyword, a space, then what to look for: "gh rust" searches GitHub.'],
  kwWordAria: ['关键词', 'Keyword'],
  kwNameAria: ['关键词搜索名称', 'Keyword search name'],
  kwTemplateAria: ['关键词搜索网址', 'Keyword search address'],
  add: ['添加', 'Add'],
  todayArchive: ['自动归档“今日”标签页', 'Archive Today tabs after'],
  tabSleep: ['闲置标签页休眠时间', 'Put idle tabs to sleep after'],
  spaceSleep: ['闲置智能体空间休眠时间', "Put an agent's Space to sleep after"],
  spaceSleepNote: ['智能体的空间在你离开且智能体不再工作后，其中的标签页将在该时间后休眠。你自己的空间不会整体休眠。正在播放音频、通话中、有未提交输入或来自开启通知网站的标签页会保持唤醒。', "Once you have left an agent's Space and its agent is no longer at work, its tabs sleep after this long. Your own Spaces never sleep as a whole. Tabs playing sound, in a call, with typed text or from sites that notify stay awake."],
  pip: ['画中画', 'Picture in Picture'],
  pipNote: ['离开正在播放视频的标签页时自动悬浮播放，切回标签页时自动恢复。', 'A video you are watching floats above your other windows when you leave its tab, and goes back in when you return.'],
  pipAria: ['离开标签页时启用画中画', 'Picture in Picture when leaving a tab'],
  routeInApp: ['自动路由页内新标签页链接', 'Auto-route in-app new-tab links'],
  routeInAppNote: ['在网页中点击并在新标签页打开的链接，也会自动路由到匹配的空间。', 'Links clicked inside a page that open in a new tab also route to their matching Space.'],
  routes: ['指定网站的打开空间', 'Spaces for sites'],
  routesNote: ['来自“邮件”、Slack 等其他应用的链接默认在当前空间打开。添加于此的网站将在指定空间打开：例如 github.com 匹配整个 GitHub，github.com/acme 仅匹配该路径。', 'A link from Mail, Slack or anywhere else opens in the space you are in. A site listed here opens in its own space instead: github.com takes all of GitHub, github.com/acme only what is under it.'],
  routeSiteAria: ['网站', 'Site'],
  routeSpaceAria: ['空间', 'Space'],
  privacyScope: ['以下两个开关仅作用于主配置。拥有独立配置的空间会保留各自的 Cookie 规则，且不发送“请勿跟踪”请求。', 'The two switches below only reach the Main profile. A Space with its own profile keeps its own cookie rules and sends no Do Not Track.'],
  block3p: ['阻止第三方 Cookie', 'Block third-party cookies'],
  block3pNote: ['开启后可能导致部分网站登录或嵌入式服务无法正常使用。', 'Some sign-ins and embedded services stop working with this on.'],
  dnt: ['发送“请勿跟踪”请求', 'Send Do Not Track'],
  dntNote: ['向网站请求不要跟踪你的浏览行为，但网站可自行决定是否遵守。', 'Asks websites not to track you. They are free to ignore it.'],
  adblock: ['拦截广告与跟踪器', 'Block ads and trackers'],
  adblockNote: ['在 Chromium IO 线程中过滤已知广告与跟踪器请求。始终跳过 localhost、扩展与内置页面，并可按空间单独开关。', "Filters known ad and tracker requests on Chromium's IO thread. Always bypasses localhost, extensions, and internal pages; can be toggled per Space."],
  adblockAllowlist: ['已在以下网站暂停拦截', 'Paused on these sites'],
  usageCounts: ['发送匿名用量统计', 'Send anonymous usage counts'],
  usageCountsNote: ['安装时发送一次，此后每天至多一次：仅包含 {{short_name}} 与 macOS 版本号以及处理器类型。不保留 ID 或 IP 地址，不包含任何访问记录。崩溃报告始终单独征求同意。', "Once when installed and at most once a day: only {{short_name}}'s and macOS's versions and the kind of processor. No ID, no IP address kept, nothing about the sites you visit. Crash reports are always asked about separately. "],
  usageDetails: ['查看发送内容详情', "Exactly what's sent"],
  phishing: ['钓鱼与恶意软件防护', 'Phishing and malware'],
  phishingNote: ['{{short_name}} 不使用 Google 安全浏览检查网页（需专用 API 密钥），因此不会弹出危险网站警告。uBlock Origin Lite 可拦截许多已知恶意网站，在“系统设置”中配置 Quad9 等过滤型 DNS 也有助于防护。', '{{short_name}} does not check pages against Google Safe Browsing: that needs an API key it does not have, so nothing warns you about a dangerous site. uBlock Origin Lite blocks many known bad sites. A filtering DNS such as Quad9, set in System Settings, helps too.'],
  getUblock: ['获取 uBlock Origin Lite', 'Get uBlock Origin Lite'],
  sitePermissions: ['网站权限', 'Site permissions'],
  agentsIntro: ['智能体指你在本机运行的 AI 工具（如 Claude Code）。{{short_name}} 本身不含任何 AI，也不会向任何地方上传数据；智能体读取的内容仅发送至你所用的智能体工具。智能体可在 {{short_name}} 窗口中新建空间（或在现有空间中工作）进行浏览，你可以随时查看其操作并接管。如需彻底停用，请在“实验性功能”中关闭。', 'An agent is an AI tool you run on this Mac, such as Claude Code. {{short_name}} has no AI of its own and sends nothing anywhere: what an agent reads goes wherever that agent sends it. An agent creates a space in your {{short_name}} window (or works in your existing spaces) and browses there. You can see what it does and take over at any time. To stop agents altogether, turn them off under Experimental.'],
  connectAgent: ['连接智能体', 'Connect an agent'],
  agentKindAria: ['连接方式', 'In which form'],
  agentOptConfig: ['MCP 配置', 'MCP config'],
  copy: ['复制', 'Copy'],
  cliTool: ['命令行工具', 'Command-line tool'],
  agentsQuiet: ['在后台静默运行智能体', 'Run agents silently in the background'],
  agentsQuietNote: ['智能体工作时绝不切换你当前所在的空间或标签页，也不会将窗口前置。当智能体需要你介入时，Sedna 会高亮工具栏指示器并允许其向你发送通知。', 'Never switch your active space or tab, or bring windows in front while an agent works. When an agent needs you, Sedna highlights the toolbar indicator and lets the agent notify you.'],
  agentSecurityMode: ['安全模式', 'Security mode'],
  agentSecurityModeNote: ['控制智能体可访问的页面范围及敏感操作前的确认策略。', 'Controls which pages agents can access and when confirmation is required for sensitive actions.'],
  agentModeBalanced: ['标准防护', 'Balanced'],
  agentModeStrict: ['严格限制', 'Strict'],
  agentModeUnrestricted: ['完全开放（默认）', 'Unrestricted (Default)'],
  agentAdvancedSecurity: ['高级安全规则', 'Advanced Security Rules'],
  agentAllowPrivateWindows: ['允许智能体访问隐私窗口', 'Allow agents to access private windows'],
  agentBlockedDomains: ['禁止访问的敏感域名（逗号分隔）', 'Blocked sensitive domains (comma-separated)'],
  agentConfirmDomains: ['需确认的敏感域名（逗号分隔）', 'Domains requiring confirmation (comma-separated)'],
  agentSpacesTitle: ['智能体可使用的空间', 'Spaces agents can use'],
  agentSpacesNote: ['默认情况下，智能体会在你的主配置（保持你当前的登录状态）中打开页面，除非其主动请求独立或临时会话，或切换到 Agents 空间。启用“智能体”期间，所有空间均对智能体开放。', 'By default, agents open in your Main profile—signed in as you are—unless an agent requests an isolated or ephemeral session or switches to the Agents space. While Agents is enabled, all of your Spaces are open to agents.'],
  importSourceTitle: ['来源浏览器', 'Source browsers'],
  rescan: ['重新扫描', 'Rescan'],
  pickFolder: ['选择文件夹…', 'Choose Folder…'],
  importScanning: ['正在查找此 Mac 上的浏览器…', 'Looking for browsers on this Mac…'],
  importSafariIntro: ['Safari 浏览器会保护其数据隐私，请先从 Safari 导出 .zip 文件：', 'Safari keeps its data private. Export a .zip from Safari first:'],
  importSafariS1a: ['打开 ', 'Open '],
  importSafariS1b: ['文件', 'File'],
  importSafariS1c: ['将浏览数据导出到文件…', 'Export Browsing Data to File…'],
  importSafariS2a: ['保存生成的 ', 'Save the '],
  importSafariS2b: [' 文件，然后在下方选择', ' file, then choose it below'],
  importSafariChoose: ['选择 .zip 文件…', 'Choose .zip File…'],
  whatToImport: ['导入内容', 'What to import'],
  keychainBadge: ['钥匙串', 'Keychain'],
  importCookies: ['登录状态（Cookie）', 'Login sessions (Cookies)'],
  importCookiesNote: ['无需重新登录即可保持网站登录状态。macOS 会为每个来源浏览器请求一次钥匙串密码；数据仅在本地解密，绝不上传。', 'Stay signed in on websites immediately without restarting. macOS asks for your Keychain password once per source browser; decrypted locally and never uploaded.'],
  importCookiesAria: ['导入登录状态与 Cookie', 'Import login sessions and cookies'],
  importBookmarks: ['书签与固定标签页', 'Bookmarks & Pinned Tabs'],
  importBookmarksNote: ['将作为折叠文件夹导入（或导入为 Arc 空间与个人收藏），自动跳过 Sedna 中已有的重复项。', 'Added as collapsed folders (or Arc Spaces & Favorites). Duplicates already in Sedna are skipped.'],
  importBookmarksAria: ['导入书签', 'Import bookmarks'],
  importHistory: ['浏览历史记录', 'Browsing history'],
  importHistoryNote: ['导入后即可在命令栏（⌘L）中直接搜索。', 'Searchable right away in the Command Bar (⌘L).'],
  importHistoryAria: ['导入浏览历史记录', 'Import browsing history'],
  importExtensions: ['扩展', 'Extensions'],
  importExtensionsNote: ['自动安装对应的 Chrome 应用商店（MV3）扩展。', 'Installs matching Chrome Web Store (MV3) extensions.'],
  importExtensionsAria: ['导入扩展', 'Import extensions'],
  importPasswordsNote: ['请从原浏览器将密码导出为 CSV 文件，再在 Sedna 的密码管理器中导入。', "Export passwords as CSV from your other browser and import them in Sedna's Passwords manager."],
  openPasswords: ['打开密码管理…', 'Open Passwords…'],
  importDestTitle: ['导入到 Sedna 中的位置', 'Destination in Sedna'],
  importPlacement: ['将导入的数据放入', 'Put imported data in'],
  importPlacementNote: ['Arc 空间会保留其原有布局，其他浏览器将遵循此选择。', 'Arc spaces keep their own layout. Other browsers follow this choice.'],
  openImportedSpace: ['打开已导入的空间', 'Open Imported Space'],
  importRunBtn: ['导入数据', 'Import Data'],
  clearTitle: ['清除浏览数据', 'Clear browsing data'],
  clearFrom: ['时间范围', 'From'],
  range1h: ['过去 1 小时', 'The last hour'],
  range24h: ['过去 24 小时', 'The last day'],
  range7d: ['过去 7 天', 'The last week'],
  range4w: ['过去 4 周', 'The last four weeks'],
  rangeAll: ['全部时间', 'All time'],
  clearHistory: ['历史记录', 'History'],
  clearHistoryNote: ['同时清除从 Arc 导入的历史及下载列表；本次启动前的下载记录仅在选择“全部时间”时清除。', 'Also what came from Arc, and the Downloads list. Downloads from before this launch only go with All time.'],
  clearHistoryAria: ['清除历史记录', 'Clear history'],
  clearCookiesAria: ['清除 Cookie', 'Clear cookies'],
  clearSiteData: ['网站数据', 'Site data'],
  clearSiteDataNote: ['本地存储、数据库与 Service Worker。', 'Local storage, databases and service workers.'],
  clearSiteDataAria: ['清除网站数据', 'Clear site data'],
  clearCache: ['缓存', 'Cache'],
  clearCacheAria: ['清除缓存', 'Clear cache'],
  clearNote: ['清除 Cookie 会使你退出各网站登录。此操作仅清除主配置：拥有独立配置的空间会保留其数据。', 'Clearing cookies signs you out of websites. This clears the Main profile only: Spaces with their own profile keep their data.'],
  clearBtn: ['清除数据', 'Clear Data'],
  moveMacTitle: ['迁移至另一台 Mac', 'Move to another Mac'],
  moveMacItem: ['空间、固定标签页与设置', 'Spaces, pins and settings'],
  moveMacNote: ['导出为文件。导入时将合并到当前数据中；密码、Cookie 与历史记录不会随文件迁移。', 'As a file. Importing adds to what is here. Passwords, cookies and history do not come along.'],
  importBtn: ['导入', 'Import'],
  exportBtn: ['导出', 'Export'],
  expNote: ['这些功能已可正常使用，但未来仍可能调整或出现异常。欢迎向我们反馈问题。', 'These work, but may change or break. Tell us what you find.'],
  agentsEnable: ['允许智能体使用 {{short_name}}', 'Let agents use {{short_name}}'],
  agentsEnableNote: ['允许你在本机运行的 AI 工具（如 Claude Code）在 {{short_name}} 的空间中浏览网页。开启后可在“智能体”标签页中进行配置。', 'AI tools you run on this Mac, such as Claude Code, can browse in spaces inside {{short_name}}. Set them up under Agents once this is on.'],
};

const MAX_NAME = 64;
const MAX_TEMPLATE = 2048;
const MAX_SITE = 512;
const MAX_LANGUAGES = 8;

const set = (key, value) => orbit.send('set', { key, value });
let pendingClear = [];

const showError = (text) => {
  const messageEl = element('error');
  messageEl.hidden = !text;
  messageEl.textContent = text ?? '';
};

const isSearchTemplate = (raw) => {
  const template = raw.trim();
  if (!template || template.length > MAX_TEMPLATE || /\s/.test(template)) return false;
  const rest = template.startsWith('https://')
    ? template.slice(8)
    : template.startsWith('http://')
      ? template.slice(7)
      : null;
  if (!rest || rest.startsWith('%s')) return false;
  const host = rest.split(/[/?#]/)[0];
  return Boolean(host) && template.includes('%s');
};

const isLanguageTag = (tag) => /^[A-Za-z]{2,3}(?:-[A-Za-z0-9]{1,8})*$/.test(tag);

const isValidRouteSite = (raw) => {
  const typed = raw.trim();
  if (!typed || typed.length > MAX_SITE || /\s/.test(typed)) return false;
  const schemeIdx = typed.indexOf('://');
  let address = typed;
  if (schemeIdx !== -1) {
    const scheme = typed.slice(0, schemeIdx);
    if (!/^[a-z0-9+.-]+$/i.test(scheme) || !/^https?$/i.test(scheme)) return false;
  } else {
    address = `https://${typed}`;
  }
  const afterScheme = address.slice(address.indexOf('://') + 3);
  const endIdx = afterScheme.search(/[/?#\\]/);
  const authority = endIdx === -1 ? afterScheme : afterScheme.slice(0, endIdx);
  const after = endIdx === -1 ? '' : afterScheme.slice(endIdx);
  if (!authority || authority.includes('@')) return false;
  const colonIdx = authority.indexOf(':');
  const rawHost = colonIdx === -1 ? authority : authority.slice(0, colonIdx);
  const port = colonIdx === -1 ? '' : authority.slice(colonIdx + 1);
  if (colonIdx !== -1 && !/^\d*$/.test(port)) return false;
  const host = rawHost.toLowerCase().replace(/^www\./, '');
  if (!host || !/^[a-z0-9.-]+$/.test(host) || host.startsWith('.') || host.endsWith('.')) {
    return false;
  }
  const path = after.split(/[?#]/)[0];
  if (path.includes('\\') || path.toLowerCase().includes('%2e')) return false;
  return !path.split('/').some((part) => part === '.' || part === '..');
};

const option = (value, label) => {
  const choice = orbit.node('option', '', label);
  choice.value = value;
  return choice;
};

// Leaves a field alone while it is being typed in.
const fill = (field, value) => {
  if (document.activeElement !== field) field.value = value;
};

const showEngines = (settings, engines, preserveInputs = false) => {
  const custom = settings.custom_engine_template;
  const names = engines.map(({ id, name }) => option(id, name));
  if (custom) names.push(option('custom', settings.custom_engine_name || orbit.t('自定义', 'Custom')));
  element('engine').replaceChildren(...names);
  element('engine').value = settings.search_engine;
  if (!preserveInputs) {
    fill(element('custom-name'), settings.custom_engine_name);
    fill(element('custom-template'), custom);
  }
};

const showKeywords = ({ keywords }) => {
  element('keywords').replaceChildren(...keywords.map((keyword, index) => {
    const row = orbit.node('p', 'note', `${keyword.keyword}: ${keyword.name} `);
    const remove = orbit.node('button', '', orbit.t('移除', 'Remove'));
    remove.onclick = () => set('keywords', keywords.filter((_, other) => other !== index));
    row.append(remove);
    return row;
  }));
};

const showAdblockAllowlist = ({ adblock_allowlist: allowlist = [] }) => {
  element('adblock-allowlist-row').hidden = allowlist.length === 0;
  element('adblock-allowlist').replaceChildren(...allowlist.map((host) => {
    const row = orbit.node('p', 'note', `${host} `);
    const remove = orbit.node('button', '', orbit.t('移除', 'Remove'));
    remove.onclick = () => set('adblock_allowlist', allowlist.filter((other) => other !== host));
    row.append(remove);
    return row;
  }));
};

// Links from other apps: which site opens in which space.
const showRoutes = ({ link_routes: routes }, spaces) => {
  const untitled = orbit.t('未命名空间', 'Untitled');
  const names = new Map(spaces.map(({ id, name }) => [id, name || untitled]));
  element('routes').replaceChildren(...routes.map((route, index) => {
    const space = names.get(route.space) ?? orbit.t('已删除的空间', 'a space that is gone');
    const row = orbit.node('p', 'note', `${route.site}: ${space} `);
    const remove = orbit.node('button', '', orbit.t('移除', 'Remove'));
    remove.onclick = () => set('link_routes', routes.filter((_, other) => other !== index));
    row.append(remove);
    return row;
  }));
  const select = element('route-space');
  const chosen = select.value;
  select.replaceChildren(...spaces.map(({ id }) => option(id, names.get(id))));
  if (names.has(Number(chosen))) select.value = chosen;
};

const showChoices = (settings, choices) => {
  for (const select of document.querySelectorAll('[data-choice]')) {
    const key = select.dataset.choice;
    const list = [option('', orbit.t('从不', 'Never'))];
    for (const value of choices[key]) list.push(option(value, CHOICE_LABELS[key](value)));
    select.replaceChildren(...list);
    select.value = settings[key] ?? '';
  }
};

const showUiLanguages = (settings, choices) => {
  const list = choices?.uiLanguages?.length
    ? choices.uiLanguages
    : [{ id: 'zh-CN', name: '简体中文' }, { id: 'en', name: 'English' }];
  const select = element('ui-language');
  select.replaceChildren(...list.map(({ id, name }) => option(id, name)));
  select.value = settings.ui_language || orbit.lang();
};

const showTabBarLayout = (settings) => {
  const select = element('tab-bar-layout');
  select.replaceChildren(
    option('sidebar', orbit.t('侧边栏', 'Sidebar')),
    option('top', orbit.t('顶部标签栏', 'Top tab bar')),
  );
  select.value = settings.tab_bar_layout || 'sidebar';
};

// The app's icon: one button for each, the chosen one marked.
const showIcons = ({ app_icon: chosen }, icons) => {
  element('app-icons').replaceChildren(...icons.map(({ id, name, file }) => {
    const button = orbit.node('button');
    button.setAttribute('role', 'radio');
    button.setAttribute('aria-checked', String(id === chosen));
    const picture = orbit.node('img');
    picture.src = file;
    picture.alt = '';
    button.append(picture, orbit.node('span', '', name));
    button.onclick = () => set('app_icon', id);
    return button;
  }));
};

const DEFAULT_BACKGROUND_TINTS = [
  {
    id: 'graphite',
    name_zh: '炭灰',
    name_en: 'Graphite',
    swatch_dark: '#26282e',
    swatch_light: '#e5e7eb',
    tip_zh: '中性零色偏，最百搭',
    tip_en: 'Neutral & versatile',
  },
  {
    id: 'espresso',
    name_zh: '暖棕',
    name_en: 'Espresso',
    swatch_dark: '#3b2c22',
    swatch_light: '#efe6de',
    tip_zh: '搭配暖色桌面壁纸最柔和',
    tip_en: 'Pairs well with warm wallpapers',
  },
  {
    id: 'indigo',
    name_zh: '暮靛',
    name_en: 'Indigo',
    swatch_dark: '#242c47',
    swatch_light: '#e2e7f7',
    tip_zh: '冷静专注，适合开发与阅读',
    tip_en: 'Calm focus for coding & reading',
  },
  {
    id: 'forest',
    name_zh: '深苔',
    name_en: 'Forest',
    swatch_dark: '#1f3328',
    swatch_light: '#e1efe6',
    tip_zh: '低疲劳自然绿，柔和护眼',
    tip_en: 'Soft natural green, easy on eyes',
  },
  {
    id: 'violet',
    name_zh: '柔紫',
    name_en: 'Violet',
    swatch_dark: '#312445',
    swatch_light: '#ece4f7',
    tip_zh: '轻氛围感，适合创意工作区',
    tip_en: 'Subtle creative atmosphere',
  },
  {
    id: 'rose',
    name_zh: '微玫',
    name_en: 'Rose',
    swatch_dark: '#422430',
    swatch_light: '#f6e4ea',
    tip_zh: '温和暖粉，提亮沉闷桌面',
    tip_en: 'Gentle warm rose accent',
  },
];

const appearanceGuidanceText = (material, tint, strength) => {
  if (tint === 'graphite' || strength === 0) {
    return orbit.t(
      '当前为中性炭灰，切换任意推荐色板后可调节氛围浓度',
      'Neutral Graphite active — pick any color preset below to add a subtle mood tint.',
    );
  }
  if (material === 'glass') {
    return orbit.t(
      '毛玻璃模式下建议 20%–45%，既能染上温柔氛围又不遮挡桌面壁纸透色',
      '20%–45% works best for Frosted Glass so your desktop wallpaper still shines through.',
    );
  }
  return orbit.t(
    '实色模式下建议 45%–75%，能更清晰地区分侧边栏与主内容区',
    '45%–75% works best for Solid mode to subtly separate the sidebar from the main island.',
  );
};

const showAppearance = (settings, choices) => {
  const tabBarLayout = settings?.tab_bar_layout === 'top' ? 'top' : 'sidebar';
  for (const card of document.querySelectorAll('.material-card[data-tab-bar-layout]')) {
    card.setAttribute('aria-checked', String(card.dataset.tabBarLayout === tabBarLayout));
  }
  const material = settings?.background_material === 'glass' ? 'glass' : 'solid';
  const tint = settings?.background_tint || 'graphite';
  const rawStrength = settings?.background_tint_strength;
  const strength = Number.isFinite(rawStrength)
    ? Math.max(0, Math.min(100, Math.round(rawStrength)))
    : 45;

  for (const card of document.querySelectorAll('.material-card[data-material]')) {
    card.setAttribute('aria-checked', String(card.dataset.material === material));
  }

  const presets = choices?.background_tints?.length
    ? choices.background_tints
    : DEFAULT_BACKGROUND_TINTS;
  element('tint-presets').replaceChildren(...presets.map((preset) => {
    const button = orbit.node('button', 'tint-card');
    button.type = 'button';
    button.dataset.tint = preset.id;
    button.setAttribute('role', 'radio');
    button.setAttribute('aria-checked', String(preset.id === tint));
    const swatch = orbit.node('span', 'tint-swatch');
    swatch.setAttribute('aria-hidden', 'true');
    swatch.style.setProperty('--swatch-light', preset.swatch_light);
    swatch.style.setProperty('--swatch-dark', preset.swatch_dark);
    const meta = orbit.node('span', 'tint-meta');
    meta.append(
      orbit.node('span', 'tint-name', orbit.t(preset.name_zh, preset.name_en)),
      orbit.node('span', 'tint-tip', orbit.t(preset.tip_zh, preset.tip_en)),
    );
    button.append(swatch, meta);
    button.onclick = () => set('background_tint', preset.id);
    return button;
  }));

  const slider = element('tint-strength');
  fill(slider, String(strength));
  if (document.activeElement !== slider) {
    element('tint-strength-value').textContent = `${strength}%`;
  }
  for (const chip of document.querySelectorAll('.strength-chip[data-strength]')) {
    chip.setAttribute('aria-pressed', String(Number(chip.dataset.strength) === strength));
  }
  element('tint-guidance').textContent = appearanceGuidanceText(material, tint, strength);
};

const showSites = (sites) => {
  element('sites-section').hidden = sites.length === 0;
  element('sites').replaceChildren(...sites.map(({ host, kind, permission, allowed }) => {
    const row = orbit.node('div', 'row');
    const about = orbit.node('div', '', host);
    const statusText = allowed ? orbit.t('已允许', 'allowed') : orbit.t('已阻止', 'blocked');
    about.append(orbit.node('p', 'note', `${permission}: ${statusText}`));
    const forget = orbit.node('button', '', orbit.t('清除记录', 'Forget'));
    forget.onclick = () => orbit.send('site-forget', { host, kind });
    row.append(about, forget);
    return row;
  }));
};

// Agents: how to connect one, and which spaces they may use.
// How to tell an agent of it, given where `orbit` is. It is the same program
// for all of them, an MCP server run with the one word `mcp`. The config is
// the form nearly every agent reads; two have a command that writes it.
const AGENT_SETUPS = {
  config: {
    how: () => orbit.t(
      '通用格式：Cursor、Claude Desktop、VS Code、Windsurf 等大多数智能体均在 MCP 设置或配置文件中使用此格式。若已有其他服务器，请将 sedna 并列加入。',
      'The standard form: Cursor, Claude Desktop, VS Code, Windsurf and most other agents take this in their MCP settings or config file. If there are servers there already, add sedna beside them.'
    ),
    text: (tool) => `{
  "mcpServers": {
    "sedna": {
      "command": ${JSON.stringify(tool)},
      "args": ["mcp"]
    }
  }
}`,
  },
  claude: {
    how: () => orbit.t('在“终端”中运行一次以下命令。', 'Run this once in Terminal.'),
    text: (tool) => `claude mcp add sedna -- "${tool}" mcp`,
  },
  codex: {
    how: () => orbit.t('在“终端”中运行一次以下命令。', 'Run this once in Terminal.'),
    text: (tool) => `codex mcp add sedna -- "${tool}" mcp`,
  },
};
let agentTool;
const showAgentSetup = () => {
  const setup = AGENT_SETUPS[element('agent-kind').value] ?? AGENT_SETUPS.config;
  element('agent-how').textContent = setup.how();
  element('agent-command').textContent = agentTool ? setup.text(agentTool) : '';
};
const renderAgentSpaces = (spaces) => {
  element('agent-spaces').replaceChildren(...spaces.map(({ name }) => {
    const row = orbit.node('div', 'row');
    row.append(
      orbit.node('div', '', name || orbit.t('未命名空间', 'Untitled')),
      orbit.node('span', 'note', orbit.t('已允许', 'Allowed')),
    );
    return row;
  }));
};
// The Agents tab is there only while Agents is enabled.
const showAgents = ({ agents: on }, spaces, tool, cli) => {
  agentTool = tool;
  showAgentSetup();
  showTabButton('agents', on);
  element('agent-setup').hidden = !tool;
  const cliStatus = element('agent-cli-status');
  const cliAction = element('agent-cli-action');
  if (cli?.installed) {
    const pathNote = cli.inPath
      ? orbit.t('（已在 PATH 中）', ' (in PATH)')
      : orbit.t('（所在目录不在 PATH 中）', ' (directory not in PATH)');
    cliStatus.textContent = orbit.t(`已安装于 ${cli.linkPath}${pathNote}`, `Installed at ${cli.linkPath}${pathNote}`);
    cliAction.textContent = orbit.t('卸载', 'Uninstall');
    cliAction.onclick = () => orbit.send('agent-cli-uninstall');
  } else {
    cliStatus.textContent = cli?.linkPath
      ? orbit.t(`未安装（将链接至 ${cli.linkPath}）`, `Not installed (will link ${cli.linkPath})`)
      : orbit.t('未在 PATH 中安装。', 'Not installed in PATH.');
    cliAction.textContent = orbit.t('安装命令行工具', 'Install CLI');
    cliAction.onclick = () => orbit.send('agent-cli-install');
  }
  renderAgentSpaces(spaces);
};

const renderSettings = (message) => {
  const { settings, choices, defaultBrowser, openAtLogin, savesPasswords, usageCounts, error, sites, spaces, agentSpaces, agentTool: tool, agentCli } = message;
  showError(error);
  if (!error && pendingClear.length) {
    for (const id of pendingClear) element(id).value = '';
  }
  pendingClear = [];
  if (!settings) return;
  current = settings;
  showUiLanguages(settings, choices);
  showTabBarLayout(settings);
  showEngines(settings, choices.engines, Boolean(error));
  showKeywords(settings);
  showAdblockAllowlist(settings);
  showRoutes(settings, spaces ?? []);
  updateImportSpaces(spaces ?? []);
  showChoices(settings, choices);
  showAppearance(settings, choices);
  showIcons(settings, choices.app_icons);
  showSites(sites ?? []);
  showAgents(settings, agentSpaces ?? [], tool, agentCli);
  for (const toggle of document.querySelectorAll('[data-setting]')) {
    toggle.checked = settings[toggle.dataset.setting];
  }
  element('agent-security-mode').value = settings.agent_security_mode || 'unrestricted';
  fill(element('agent-blocked-domains'), (settings.agent_blocked_domains ?? []).join(', '));
  fill(element('agent-confirm-domains'), (settings.agent_confirm_domains ?? []).join(', '));
  if (!error) fill(element('languages'), settings.languages.join(', '));
  element('downloads-dir').textContent = settings.downloads_dir ?? '~/Downloads';
  element('default-note').textContent = defaultBrowser
    ? orbit.t('{{short_name}} 已设为默认浏览器。', '{{short_name}} is your default browser.')
    : orbit.t('来自其他应用的链接目前会在其他浏览器中打开。', 'Links from other apps open somewhere else.');
  element('default-browser').disabled = defaultBrowser;
  element('passwords-row').hidden = !savesPasswords;
  element('import-passwords-hint').hidden = !savesPasswords;
  // Only an official release can send them; elsewhere there is nothing to turn on.
  element('usage-row').hidden = !usageCounts;
  // Asked of macOS each time, since System Settings can change it too.
  element('open-at-login').checked = openAtLogin;
};

orbit.listen((message) => {
  if (message.openTab) {
    wantedTab = null;
    showTab(message.openTab);
    return;
  }
  if (message.import) {
    handleImportMessage(message.import);
    return;
  }
  if (message.safari) {
    handleSafariMessage(message.safari);
    return;
  }
  // Word of the spaces alone: one was added, renamed or removed.
  if (!message.settings && message.spaces) {
    const nextAgentSpaces = message.agentSpaces ?? message.spaces;
    if (lastPayload) {
      lastPayload.spaces = message.spaces;
      lastPayload.agentSpaces = nextAgentSpaces;
    }
    if (current) showRoutes(current, message.spaces);
    updateImportSpaces(message.spaces);
    renderAgentSpaces(nextAgentSpaces);
    return;
  }
  lastPayload = message;
  renderSettings(message);
});

for (const toggle of document.querySelectorAll('[data-setting]')) {
  toggle.onchange = () => set(toggle.dataset.setting, toggle.checked);
}
for (const select of document.querySelectorAll('[data-choice]')) {
  select.onchange = () => set(select.dataset.choice, select.value ? Number(select.value) : null);
}
element('ui-language').onchange = () => {
  const value = element('ui-language').value;
  set('ui_language', value);
  orbit.setLang(value);
  if (!lastPayload && current) showAppearance(current, undefined);
};

for (const card of document.querySelectorAll('.material-card[data-tab-bar-layout]')) {
  card.onclick = () => set('tab_bar_layout', card.dataset.tabBarLayout);
}
for (const card of document.querySelectorAll('.material-card[data-material]')) {
  card.onclick = () => set('background_material', card.dataset.material);
}
for (const chip of document.querySelectorAll('.strength-chip[data-strength]')) {
  chip.onclick = () => set('background_tint_strength', Number(chip.dataset.strength));
}
let tintStrengthTimer = null;
const sendTintStrength = (val) => {
  clearTimeout(tintStrengthTimer);
  tintStrengthTimer = setTimeout(() => {
    set('background_tint_strength', Number(val));
  }, 60);
};
element('tint-strength').oninput = (event) => {
  const val = Number(event.target.value);
  element('tint-strength-value').textContent = `${val}%`;
  for (const chip of document.querySelectorAll('.strength-chip[data-strength]')) {
    chip.setAttribute('aria-pressed', String(Number(chip.dataset.strength) === val));
  }
  const material = current?.background_material === 'glass' ? 'glass' : 'solid';
  const tint = current?.background_tint || 'graphite';
  element('tint-guidance').textContent = appearanceGuidanceText(material, tint, val);
  sendTintStrength(val);
};
element('tint-strength').onchange = (event) => {
  clearTimeout(tintStrengthTimer);
  set('background_tint_strength', Number(event.target.value));
};
element('appearance-reset').onclick = () => set('reset_appearance', true);
element('tab-bar-layout').onchange = () => set('tab_bar_layout', element('tab-bar-layout').value);
element('engine').onchange = () => set('search_engine', element('engine').value);
element('custom-save').onclick = () => {
  const name = element('custom-name').value.trim();
  const template = element('custom-template').value.trim();
  if (!name || name.length > MAX_NAME || !isSearchTemplate(template)) {
    showError(orbit.t(
      '请填写名称，并输入包含 %s 的 http(s):// 搜索网址。',
      'Enter a name and an http(s):// search address with %s in it.',
    ));
    return;
  }
  showError('');
  set('custom_engine', { name, template });
};
element('keyword-add').onclick = () => {
  if (!current) return;
  const keyword = element('keyword-word').value.trim();
  const name = element('keyword-name').value.trim();
  const template = element('keyword-template').value.trim();
  if (
    !keyword ||
    keyword.length > MAX_NAME ||
    /\s/.test(keyword) ||
    !name ||
    name.length > MAX_NAME ||
    !isSearchTemplate(template)
  ) {
    showError(orbit.t(
      '关键词须为单个词，名称不能为空，且搜索网址须以 http(s):// 开头并包含 %s。',
      'A keyword is one word, needs a name, and its address needs http(s):// with %s in it.',
    ));
    return;
  }
  showError('');
  pendingClear = ['keyword-word', 'keyword-name', 'keyword-template'];
  set('keywords', [...current.keywords, { keyword, name, template }]);
};
element('route-add').onclick = () => {
  if (!current) return;
  const site = element('route-site').value.trim();
  const spaceRaw = element('route-space').value;
  const space = Number(spaceRaw);
  if (!isValidRouteSite(site) || !spaceRaw || !Number.isFinite(space)) {
    showError(orbit.t(
      '网站格式应为类似 github.com 或 github.com/acme 的地址。',
      'A site is an address like github.com or github.com/acme.',
    ));
    return;
  }
  showError('');
  pendingClear = ['route-site'];
  set('link_routes', [...current.link_routes, { site, space }]);
};
element('languages').onchange = () => {
  const tags = element('languages').value.split(',').map((tag) => tag.trim()).filter(Boolean);
  if (tags.length > MAX_LANGUAGES || !tags.every(isLanguageTag)) {
    showError(orbit.t(
      '网页语言应为逗号分隔的语言代码，例如 zh-CN, en-US。',
      'Languages are tags like en-US, separated by commas.',
    ));
    return;
  }
  showError('');
  set('languages', tags);
};
element('open-at-login').onchange = () => {
  orbit.send('open-at-login', { on: element('open-at-login').checked });
};
element('agent-kind').onchange = showAgentSetup;
element('agent-security-mode').onchange = () => {
  set('agent_security_mode', element('agent-security-mode').value);
};
for (const [id, key] of [
  ['agent-blocked-domains', 'agent_blocked_domains'],
  ['agent-confirm-domains', 'agent_confirm_domains'],
]) {
  element(id).onchange = () => {
    const domains = element(id).value
      .split(/[,\n]/)
      .map((item) => item.trim().toLowerCase())
      .filter(Boolean);
    set(key, domains);
  };
}
element('agent-copy').onclick = async () => {
  await navigator.clipboard.writeText(element('agent-command').textContent);
  element('agent-copy').textContent = orbit.t('已复制', 'Copied');
  setTimeout(() => { element('agent-copy').textContent = orbit.t('复制', 'Copy'); }, 1500);
};
element('default-browser').onclick = () => orbit.send('default-browser');
element('downloads-pick').onclick = () => orbit.send('pick-downloads');
element('passwords').onclick = () => orbit.send('passwords');
element('export').onclick = () => orbit.send('export');
element('import').onclick = () => orbit.send('import');

const whatToClear = () => {
  const on = (name) => document.querySelector(`[data-clear="${name}"]`).checked;
  const site = on('site');
  return {
    history: on('history'),
    downloads: on('history'),
    cookies: on('cookies'),
    cache: on('cache'),
    cacheStorage: site,
    fileSystems: site,
    indexedDB: site,
    localStorage: site,
    serviceWorkers: site,
    webSQL: site,
  };
};

const bindClearConfirm = () => {
  const btn = element('clear');
  if (btn.classList.contains('armed')) return;
  orbit.confirmed(btn, orbit.t('确定清除？', 'Really clear?'), async () => {
    const hours = Number(element('clear-range').value);
    const since = hours ? Date.now() - hours * 3600000 : 0;
    const note = element('clear-note');
    try {
      await chrome.browsingData.remove({ since }, whatToClear());
      note.textContent = orbit.t('已从主配置中清除。', 'Cleared from the Main profile.');
      if (whatToClear().history) orbit.send('history-cleared', { hours });
      orbit.send('history-changed');
    } catch (error) {
      note.textContent = orbit.t(`清除失败：${error.message}`, `Could not clear: ${error.message}`);
    }
  });
};
bindClearConfirm();

// ---------------------------------------------------------------------------
// Import from another browser (Settings › Import tab)
// ---------------------------------------------------------------------------
const IMPORT_PRIORITY = ['arc', 'chrome', 'ego-lite', 'safari', 'dia', 'brave', 'edge', 'firefox', 'zen', 'custom'];
let importScanned = false;
let importRunning = false;
let importSources = [];
let importSelected = new Set();
let importCustomDirs = [];
let importShowMore = false;
let importSafariOpen = false;
let importCreatedSpaceId = null;

const importPlural = (n, zhUnit, one, many) => orbit.t(`${n} ${zhUnit}`, `${n} ${n === 1 ? one : many}`);
const isPngDataUrl = (icon) => typeof icon === 'string' && icon.startsWith('data:image/png;base64,');

const describeSource = (source) => {
  const parts = [];
  if (source.spaces > 0) parts.push(importPlural(source.spaces, '个空间', 'space', 'spaces'));
  if (source.bookmarks > 0) parts.push(importPlural(source.bookmarks, '条书签', 'bookmark', 'bookmarks'));
  if (source.history) parts.push(orbit.t('历史记录', 'history'));
  if (source.cookies) parts.push('Cookie');
  if (source.extensions > 0) parts.push(importPlural(source.extensions, '个扩展', 'ext', 'ext'));
  return parts.join(' · ') || orbit.t('未发现数据', 'No data found');
};

const updateImportSpaces = (spaces) => {
  const select = element('import-placement');
  if (!select) return;
  const previous = select.value;
  const options = [
    option('current', orbit.t('当前空间', 'Current Space')),
    option('new-space', orbit.t('为每个配置新建空间（独立登录状态）', 'New Space per profile (isolated sign-ins)')),
  ];
  const untitled = orbit.t('未命名空间', 'Untitled');
  for (const { id, name } of spaces) {
    options.push(option(`space:${id}`, orbit.t(`现有空间：${name || untitled}`, `Existing Space: ${name || untitled}`)));
  }
  select.replaceChildren(...options);
  if ([...select.options].some((o) => o.value === previous)) {
    select.value = previous;
  }
};

const updateImportButton = () => {
  const anyType = ['cookies', 'bookmarks', 'history', 'extensions']
    .some((k) => element(`import-opt-${k}`).checked);
  const count = importSelected.size;
  element('import-run-btn').disabled = importRunning || count === 0 || !anyType;
  element('import-selection-note').textContent = count > 0
    ? orbit.t(
        `已选择 ${count} 个配置。原浏览器数据不会被修改。`,
        `${importPlural(count, '个配置', 'profile', 'profiles')} selected. Your original browser is never modified.`,
      )
    : orbit.t('原浏览器数据不会被修改。', 'Your original browser is never modified.');
};

const renderImportSources = () => {
  element('import-scanning').hidden = true;
  const byKey = new Map();
  for (const source of importSources) {
    const key = source.key ?? source.browser;
    if (!byKey.has(key)) {
      byKey.set(key, {
        key,
        name: key === 'chrome' ? 'Google Chrome' : source.browser,
        icon: source.icon,
        guided: Boolean(source.guided),
        profiles: [],
      });
    }
    byKey.get(key).profiles.push(source);
  }
  const order = (b) => {
    const idx = IMPORT_PRIORITY.indexOf(b.key);
    return idx === -1 ? IMPORT_PRIORITY.length : idx;
  };
  const groups = [...byKey.values()].sort((a, b) => order(a) - order(b));
  const primary = groups.filter((g) => IMPORT_PRIORITY.includes(g.key));
  const extra = groups.filter((g) => !IMPORT_PRIORITY.includes(g.key));
  const visible = importShowMore ? [...primary, ...extra] : (primary.length ? primary : groups);

  const container = element('import-sources');
  if (visible.length === 0) {
    container.replaceChildren(orbit.node('div', 'row', orbit.t('未在此 Mac 上找到其他浏览器。', 'No other browsers were found on this Mac.')));
    element('import-more-row').hidden = true;
    updateImportButton();
    return;
  }

  const nodes = visible.map((group) => {
    const wrap = orbit.node('div', 'import-browser-group');
    const head = orbit.node('div', 'import-browser-head');
    if (isPngDataUrl(group.icon)) {
      const img = orbit.node('img', 'import-browser-icon');
      img.src = group.icon;
      img.alt = '';
      head.append(img);
    } else {
      head.append(orbit.node('span', 'import-browser-initial', group.name.slice(0, 1)));
    }
    head.append(orbit.node('span', 'import-browser-name', group.name));
    if (group.guided) {
      const btn = orbit.node('button', '', importSafariOpen ? orbit.t('收起引导', 'Hide Guide') : orbit.t('导入 .zip…', 'Import .zip…'));
      btn.type = 'button';
      btn.onclick = () => {
        importSafariOpen = !importSafariOpen;
        element('import-safari-guide').hidden = !importSafariOpen;
        renderImportSources();
      };
      head.append(btn);
      wrap.append(head);
      return wrap;
    }
    if (group.profiles.some((p) => p.permissionDenied)) {
      head.append(orbit.node('span', 'badge', orbit.t('需要权限', 'Permission needed')));
      const btn = orbit.node('button', '', orbit.t('打开隐私设置…', 'Open Privacy Settings…'));
      btn.type = 'button';
      btn.onclick = () => orbit.send('import-open-privacy');
      head.append(btn);
      wrap.append(head);
      const hint = orbit.node('div', 'import-profile-list');
      hint.append(orbit.node('p', 'note', orbit.t('macOS 阻止了读取该浏览器的数据。请在“系统设置”中为 Sedna 授予“完全磁盘访问权限”，然后点击“重新扫描”。', "macOS blocked reading this browser's data. Grant Full Disk Access to Sedna in System Settings, then click Rescan.")));
      wrap.append(hint);
      return wrap;
    }
    head.append(orbit.node('span', 'import-browser-meta', importPlural(group.profiles.length, '个配置', 'profile', 'profiles')));
    wrap.append(head);

    const list = orbit.node('div', 'import-profile-list');
    for (const source of group.profiles) {
      const row = orbit.node('label', 'import-profile-row');
      const box = orbit.node('input');
      box.type = 'checkbox';
      box.checked = importSelected.has(source.id);
      box.disabled = importRunning;
      box.onchange = () => {
        if (box.checked) importSelected.add(source.id);
        else importSelected.delete(source.id);
        updateImportButton();
      };
      row.append(
        box,
        orbit.node('span', 'import-profile-title', source.profile),
        orbit.node('span', 'import-profile-desc', describeSource(source)),
      );
      list.append(row);
    }
    wrap.append(list);
    return wrap;
  });

  container.replaceChildren(...nodes);
  const moreRow = element('import-more-row');
  if (extra.length > 0 && primary.length > 0) {
    moreRow.hidden = false;
    element('import-more-toggle').textContent = importShowMore
      ? orbit.t('收起其他浏览器', 'Show fewer browsers')
      : orbit.t(
          `显示另外 ${extra.length} 款浏览器（${extra.map((g) => g.name).join('、')}）`,
          `Show ${extra.length} more ${extra.length === 1 ? 'browser' : 'browsers'} (${extra.map((g) => g.name).join(', ')})`,
        );
  } else {
    moreRow.hidden = true;
  }
  updateImportButton();
};

const renderImportSteps = (steps) => {
  const icons = { done: '✓', running: '◌', warning: '⚠', error: '✕', pending: '·' };
  element('import-steps').replaceChildren(...steps.map((step) => {
    const row = orbit.node('div', 'import-step-row');
    row.dataset.state = step.state || 'pending';
    row.append(
      orbit.node('span', 'import-step-mark', icons[step.state] ?? '·'),
      orbit.node('span', 'import-step-label', step.label),
      orbit.node('span', 'import-step-detail', step.detail ?? ''),
    );
    return row;
  }));
};

const handleImportMessage = (state) => {
  if (state.sources) {
    importSources = state.sources;
    const valid = new Set(importSources.map((s) => s.id));
    importSelected = new Set([...importSelected].filter((id) => valid.has(id)));
    renderImportSources();
    return;
  }
  if (state.customSources) {
    if (state.customDir && !importCustomDirs.includes(state.customDir)) {
      importCustomDirs.push(state.customDir);
    }
    const existing = new Set(importSources.map((s) => s.id));
    for (const s of state.customSources) {
      if (!existing.has(s.id)) {
        importSources.push(s);
        importSelected.add(s.id);
      }
    }
    renderImportSources();
    return;
  }
  const card = element('import-progress-card');
  card.hidden = false;
  if (state.running) {
    importRunning = true;
    element('import-error').hidden = true;
    element('import-summary').hidden = true;
    element('import-warnings').hidden = true;
    element('import-done-actions').hidden = true;
    if (Array.isArray(state.steps)) renderImportSteps(state.steps);
    renderImportSources();
    return;
  }
  importRunning = false;
  renderImportSources();
  if (state.error) {
    const err = element('import-error');
    err.hidden = false;
    err.textContent = orbit.t(`导入失败：${state.error}`, `Import failed: ${state.error}`);
    return;
  }
  if (state.done) {
    const d = state.done;
    const parts = [];
    if (d.cookies) parts.push(importPlural(d.cookies, '条 Cookie', 'cookie', 'cookies'));
    if (d.spaces) parts.push(importPlural(d.spaces, '个空间', 'space', 'spaces'));
    if (d.bookmarks) parts.push(importPlural(d.bookmarks, '条书签', 'bookmark', 'bookmarks'));
    if (d.history) parts.push(importPlural(d.history, '条历史记录', 'history visit', 'history visits'));
    if (d.extensions) parts.push(importPlural(d.extensions, '个扩展', 'extension', 'extensions'));
    const summary = element('import-summary');
    summary.hidden = false;
    summary.textContent = parts.length
      ? orbit.t(`已导入 ${parts.join('、')}。`, `Imported ${parts.join(', ')}.`)
      : orbit.t('没有可导入的新内容。', 'Nothing new was imported.');
    const warnings = d.warnings ?? [];
    element('import-warnings').hidden = warnings.length === 0;
    element('import-warnings').replaceChildren(...warnings.map((w) => orbit.node('li', '', w)));
    importCreatedSpaceId = d.createdSpaceId ?? null;
    element('import-done-actions').hidden = !importCreatedSpaceId;
    element('import-open-space').hidden = !importCreatedSpaceId;
  }
};

const handleSafariMessage = (state) => {
  const statusEl = element('import-safari-status');
  const btn = element('import-safari-choose');
  btn.disabled = Boolean(state.running);
  if (state.running) {
    statusEl.textContent = state.step ?? orbit.t('正在导入 Safari 导出文件…', 'Importing Safari export…');
    return;
  }
  if (state.error) {
    statusEl.textContent = orbit.t(`导入失败：${state.error}`, `Failed: ${state.error}`);
    return;
  }
  if (state.done) {
    const parts = [];
    if (state.done.bookmarks) parts.push(importPlural(state.done.bookmarks, '条书签', 'bookmark', 'bookmarks'));
    if (state.done.history) parts.push(importPlural(state.done.history, '条历史记录', 'history visit', 'history visits'));
    statusEl.textContent = parts.length
      ? orbit.t(`已导入 ${parts.join('、')}。`, `Imported ${parts.join(', ')}.`)
      : orbit.t('该文件中没有新内容。', 'Nothing new in that file.');
    const warnings = state.done.warnings ?? [];
    element('import-safari-warnings').hidden = warnings.length === 0;
    element('import-safari-warnings').replaceChildren(...warnings.map((w) => orbit.node('li', '', w)));
  }
};

const scanImportSources = () => {
  importScanned = true;
  element('import-scanning').hidden = false;
  orbit.send('import-scan');
};

element('import-rescan').onclick = () => scanImportSources();
element('import-pick-folder').onclick = () => orbit.send('import-pick-folder');
element('import-more-toggle').onclick = () => {
  importShowMore = !importShowMore;
  renderImportSources();
};
element('import-safari-choose').onclick = () => orbit.send('import-safari');
element('import-open-passwords').onclick = () => orbit.send('passwords');
element('import-open-space').onclick = () => {
  if (importCreatedSpaceId) orbit.send('import-open-space', { spaceId: importCreatedSpaceId });
};
for (const key of ['cookies', 'bookmarks', 'history', 'extensions']) {
  element(`import-opt-${key}`).onchange = updateImportButton;
}
element('import-run-btn').onclick = () => {
  if (importRunning || importSelected.size === 0) return;
  importRunning = true;
  updateImportButton();
  orbit.send('import-run', {
    sources: [...importSelected],
    customDirs: importCustomDirs,
    cookies: element('import-opt-cookies').checked,
    bookmarks: element('import-opt-bookmarks').checked,
    history: element('import-opt-history').checked,
    extensions: element('import-opt-extensions').checked,
    placement: element('import-placement').value,
  });
};

// The tabs across the top: one pane shows at a time, and the address keeps
// which, so a reload comes back to it. A tab that is hidden, such as Agents
// while agents are off, can't be the one.
const tabs = [...document.querySelectorAll('.tabs [data-tab]')];
const shownTabs = () => tabs.filter((tab) => !tab.hidden);
// The tab the address asked for, while it is still hidden: the settings
// that show it are on their way.
let wantedTab = location.hash.slice(1);
const showTab = (name, remember = true) => {
  const tab = shownTabs().find((each) => each.dataset.tab === name) ?? tabs[0];
  for (const each of tabs) {
    const chosen = each === tab;
    each.setAttribute('aria-selected', String(chosen));
    each.tabIndex = chosen ? 0 : -1;
    element(`pane-${each.dataset.tab}`).hidden = !chosen;
  }
  document.querySelector('.panes').scrollTop = 0;
  if (remember) history.replaceState(null, '', `#${tab.dataset.tab}`);
  if (tab.dataset.tab === 'import' && !importScanned) scanImportSources();
};
// Shows or hides a tab's button. The Agents tab, hidden while it is showing,
// gives way to Experimental, where its switch is. The address's tab is
// shown once, when the first settings come.
function showTabButton(name, shown) {
  const tab = element(`tab-${name}`);
  const wasShown = !tab.hidden;
  tab.hidden = !shown;
  if (shown && wantedTab === name) {
    showTab(name, false);
  } else if (!shown && wasShown && tab.getAttribute('aria-selected') === 'true') {
    showTab('experimental');
  }
  wantedTab = null;
}
tabs.forEach((tab) => {
  tab.onclick = () => {
    wantedTab = null;
    showTab(tab.dataset.tab);
  };
  tab.onkeydown = (event) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
    if (!step) return;
    const shown = shownTabs();
    const next = shown[(shown.indexOf(tab) + step + shown.length) % shown.length];
    wantedTab = null;
    showTab(next.dataset.tab);
    next.focus();
  };
});
showTab(wantedTab, false);

orbit.onLang(() => {
  orbit.applyI18n(I18N);
  bindClearConfirm();
  if (lastPayload) renderSettings(lastPayload);
  if (importSources.length) renderImportSources();
  else updateImportButton();
});

orbit.send('load');
