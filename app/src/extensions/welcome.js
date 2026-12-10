// The first-run page: a few steps, each worth doing once and each one press
// away. On a first start it is all there is of the window until its last
// step is done. What the browser knows comes in through `orbit.listen`; what
// was pressed goes out through `orbit.send`, to `on_page_request` in pages.rs.
const $ = (id) => document.getElementById(id);

const I18N = {
  title: ['欢迎使用', 'Welcome'],
  back: ['返回', 'Back'],
  helloTitle1: ['快速、', 'The fast,'],
  helloTitle2: ['安静的浏览器', 'quiet browser'],
  helloLead: ['只需一分钟完成设置，所有选项稍后均可在设置中更改。', 'It takes a minute to make it yours, and everything here can be changed later in Settings.'],
  getStarted: ['开始设置', 'Get Started'],
  importTitle: ['从哪款浏览器迁移？', 'Where are you coming from?'],
  importScanning: ['正在查找此 Mac 上的其他浏览器…', 'Looking for other browsers on this Mac…'],
  importPasswords: ['密码暂无法自动导入。如需迁移，请先从旧浏览器导出为 CSV 文件，再前往“设置 › 密码”中导入。', "Passwords don't come over yet. To bring them, export them from your old browser as a CSV file and import it under Passwords in Settings."],
  importRun: ['导入', 'Import'],
  continue: ['继续', 'Continue'],
  startFresh: ['全新开始', 'Start Fresh'],
  safariTitle: ['从 Safari 浏览器导入', 'Import from Safari'],
  safariLead: ['Safari 通过导出文件迁移数据。按以下步骤操作即可导入书签与历史记录。', 'Safari hands its things over in a file. Follow these steps to bring your bookmarks and history.'],
  safariS1a: ['打开 ', 'Open '],
  safariS1b: ['Safari 浏览器', 'Safari'],
  safariS2a: ['打开 ', 'Open the '],
  safariS2b: ['文件', 'File'],
  safariS2c: [' 菜单，选择 ', ' menu and choose '],
  safariS2d: ['将浏览数据导出到文件…', 'Export Browsing Data to File…'],
  safariS3a: ['保存生成的 ', 'Save the '],
  safariS3b: [' 文件', ' file it makes'],
  safariS4: ['在此选择该文件', 'Choose that file here'],
  safariZone: ['选择 .zip 文件', 'Choose the .zip file'],
  safariChoose: ['选择文件…', 'Choose File…'],
  skip: ['跳过', 'Skip'],
  defaultTitle: ['在此打开链接', 'Open links here'],
  defaultLead: ['将 {{short_name}} 设为默认浏览器，来自“邮件”、Slack 等应用的链接都会在此打开。', 'Make {{short_name}} your default browser, so links from Mail, Slack and other apps open in it.'],
  defaultLabel: ['默认浏览器', 'Default browser'],
  makeDefault: ['设为默认', 'Make Default'],
  extrasTitle: ['拦截广告？', 'Block ads?'],
  extrasLead: ['{{short_name}} 可为你添加 uBlock Origin Lite，在页面加载前拦截广告、跟踪器及已知恶意网站。', '{{short_name}} can add uBlock Origin Lite, which stops ads, trackers and known harmful sites before they load.'],
  extrasF1: ['没有广告与跟踪器，网页更快速、更清爽', 'Pages are quicker and quieter without them'],
  extrasF2: ['基于本地保留的过滤规则列表运行', 'It works from lists kept on this Mac'],
  extrasF3: ['随时可针对单个网站关闭，或彻底移除', 'Turn it off for a site, or remove it, any time'],
  blockAds: ['拦截广告', 'Block Ads'],
  noThanks: ['暂不需要', 'No Thanks'],
  usageTitle: ['是否参与匿名用量统计？', 'Can we count you?'],
  usageLead: ['我们希望了解有多少人正在使用 {{short_name}}。若你同意，浏览器仅在安装时及每天首次使用时发送一次统计。', "We'd like to know how many people use {{short_name}}. If you say yes, it tells us once when it's installed, and once on each day it's used."],
  usageF1: ['仅包含 {{short_name}} 与 macOS 的版本号，以及 Mac 芯片类型（Apple 芯片或 Intel）', 'It says only which versions of {{short_name}} and macOS you have, and whether the Mac is Apple silicon or Intel'],
  usageF2: ['不包含任何身份标识、位置信息，且不保留 IP 地址', "No ID, no location, and your IP address isn't kept"],
  usageF3: ['绝不包含你访问的网站或输入的任何内容', 'Never the sites you visit or anything you type'],
  usageNote1: ['你随时可以在“设置”中更改此选项。崩溃报告相互独立，{{short_name}} 每次都会单独征求你的同意。完整发送字段列表详见 ', 'You can change your mind any time in Settings. Crash reports are separate, and {{short_name}} asks each time. The full list of what\'s sent is at '],
  usageNote2: ['。', '.'],
  countMeIn: ['愿意参与', 'Count Me In'],
  doneTitle: ['一切就绪', "You're all set"],
  doneLead: ['先记住这几个常用快捷键：', 'A few keys to start with.'],
  tipNewTab: ['新建标签页、搜索或访问网站', 'Open a tab, search or go to a site'],
  tipSidebar: ['显示或隐藏侧边栏', 'Show or hide the sidebar'],
  tipSpaces: ['切换空间', 'Switch spaces'],
  tipSpacesKey: ['在侧边栏左右轻扫', 'swipe sideways on the sidebar'],
  tipSettings: ['设置', 'Settings'],
  finish: ['开始浏览', 'Start Browsing'],
};
const steps = [...document.querySelectorAll('.step')];
const defaultButton = $('default-browser');
// How long a step takes to go, before the next comes: `leave` in welcome.css.
const LEAVE = 160;
// And how long the whole page takes to let go at the end.
const FAREWELL = 420;

// Asked only of an official release, and only until it is answered.
let askUsage = false;
let at = null;
let turn = 0;

orbitPlanet.turning($('planet'));

// The usage step is there only while there is a question to ask, and the
// Safari one only once Safari has been picked to import from.
let viaSafari = false;
const shown = () => steps.filter(({ dataset: { step } }) => (step !== 'usage' || askUsage) && (step !== 'safari' || viaSafari));

const rail = () => {
  const list = shown();
  const index = list.indexOf(at);
  // No way back to the first step: there is nothing on it to change.
  $('back').hidden = index <= 1;
  $('fill').style.setProperty('--p', `${((index + 1) / list.length) * 100}%`);
};

// Shows a step: the one showing goes first, the way it is being left.
const show = (step) => {
  if (!step || step === at) return rail();
  const from = at;
  const list = shown();
  document.body.dataset.dir = from && list.indexOf(step) < list.indexOf(from) ? 'back' : 'on';
  document.body.dataset.step = step.dataset.step;
  at = step;
  rail();
  const mine = ++turn;
  const arrive = () => {
    if (mine !== turn) return;
    for (const other of steps) other.classList.remove('on', 'out');
    step.classList.add('on');
    if (step.dataset.step === 'import' && !scanned) scan();
  };
  if (!from) return arrive();
  from.classList.add('out');
  setTimeout(arrive, LEAVE);
};
const move = (by) => {
  const list = shown();
  const from = list.indexOf(at);
  if (by < 0 && from <= 1) return;
  show(list[Math.max(0, Math.min(from + by, list.length - 1))]);
};
const goTo = (name) => show(shown().find((step) => step.dataset.step === name));

for (const button of document.querySelectorAll('[data-next]')) button.onclick = () => move(1);
$('back').onclick = () => move(-1);
// Return is the step's main button and Escape the way back, with nothing
// focused to say so: a ring round a button nobody tabbed to is noise. The
// usage step has no main button, so Return does nothing there: consent is
// only ever a click on Count Me In, never a key pressed to get past a step.
addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && !$('others').hidden) return closeOthers();
  if (event.key === 'Escape') move(-1);
  if (event.key !== 'Enter' || event.target.closest('button, input, label')) return;
  if (at?.dataset.step === 'usage') return;
  const main = [...(at?.querySelectorAll('button.primary') ?? [])].find((button) => !button.hidden && !button.disabled);
  main?.click();
});
defaultButton.onclick = () => orbit.send('default-browser');
// No page menu: its Back would leave for the empty page this one loaded
// over, and its Reload start the steps over, with nothing to get back by.
addEventListener('contextmenu', (event) => event.preventDefault());

// Usage counts: the answer goes to the browser, which sends nothing until
// it has one.
for (const button of document.querySelectorAll('[data-usage]')) {
  button.onclick = () => {
    orbit.send('usage', { agreed: button.dataset.usage === 'yes' });
    goTo('done');
  };
}

// Ads: asked here, and the blocker is added when the browser is there to
// add it to.
let blockAds = false;
for (const button of document.querySelectorAll('[data-ads]')) {
  button.onclick = () => {
    blockAds = button.dataset.ads === 'yes';
    move(1);
  };
}

// The end.
$('finish').onclick = () => {
  $('finish').disabled = true;
  document.body.classList.add('leaving');
  setTimeout(() => orbit.send('finish', { ads: blockAds }), FAREWELL);
  // The browser closes this page when it hears. Still here a while later,
  // it did not: the page comes back, to be pressed again.
  setTimeout(() => {
    document.body.classList.remove('leaving');
    $('finish').disabled = false;
  }, FAREWELL + 5000);
};

// An address to read, not a link: there is nowhere to follow one to yet.
const privacy = $('privacy-address');
privacy.textContent = privacy.dataset.url.replace(/^https?:\/\//, '');

// Importing from another browser on this Mac.
let scanned = false;
let sourcesLoaded = false;
let lastImportState = null;
let lastSafariState = null;
// Whether this build saves passwords, and so has somewhere to import them to.
let passwordsCome = false;
let sources = [];

const scan = () => {
  scanned = true;
  orbit.send('import-scan');
};

const plural = (n, zhUnit, one, many) => orbit.t(`${n} ${zhUnit}`, `${n} ${n === 1 ? one : many}`);

const describe = (source) => {
  const parts = [];
  if (source.spaces > 0) parts.push(plural(source.spaces, '个空间', 'space', 'spaces'));
  if (source.bookmarks > 0) parts.push(plural(source.bookmarks, '条书签', 'bookmark', 'bookmarks'));
  if (source.history) parts.push(orbit.t('历史记录', 'history'));
  if (source.extensions > 0) parts.push(plural(source.extensions, '个扩展', 'extension', 'extensions'));
  return parts.join(orbit.t('、', ', ')) || orbit.t('无可导入数据', 'Nothing to bring over');
};

// One card per browser found, its own icon on it.
let picked = null;

const browsers = () => {
  const byKey = new Map();
  for (const source of sources) {
    const key = source.key ?? source.browser;
    // On a card it is Chrome, as everyone calls it.
    const name = key === 'chrome' ? 'Chrome' : source.browser;
    if (!byKey.has(key)) byKey.set(key, { key, name, icon: source.icon, guided: Boolean(source.guided), profiles: [] });
    byKey.get(key).profiles.push(source);
  }
  return [...byKey.values()];
};

const isIcon = (icon) => typeof icon === 'string' && icon.startsWith('data:image/png;base64,');

// Picking a browser takes all of it: every profile, and everything each has
// that can come. What is not wanted is quicker to clear out afterwards than
// to choose among here. Nothing is picked to begin with.
// An import under way: nothing to press until it says how it went.
let importing = false;

const pick = (key) => {
  const browser = browsers().find((one) => one.key === key);
  if (!browser) return;
  picked = key;
  drawTiles();
  // Safari cannot be read where it is: its import is a step of its own.
  $('import-run').textContent = browser.guided ? orbit.t('继续', 'Continue') : orbit.t(`从 ${browser.name} 导入`, `Import from ${browser.name}`);
  $('import-run').disabled = importing;
};

const renderImportLead = () => {
  if (!sourcesLoaded) return;
  $('import-lead').textContent = sources.length === 0
    ? orbit.t('未在此 Mac 上找到其他浏览器，暂无可迁移数据。', 'No other browser was found on this Mac, so there is nothing to bring over.')
    : orbit.t('选择你正在使用的浏览器，书签、历史记录和扩展将一并迁移，原有浏览器数据不会受到任何影响。', 'Pick the browser you use, and your bookmarks, history and extensions come with you. Nothing changes in the old one.');
};

const showSources = (found) => {
  sourcesLoaded = true;
  sources = found;
  renderImportLead();
  if (found.length === 0) {
    for (const id of ['sources', 'import-run', 'import-skip']) $(id).hidden = true;
    $('import-continue').hidden = false;
    return;
  }
  drawTiles();
  for (const id of ['sources', 'import-run']) $(id).hidden = false;
};

// The three most people come from are there to pick, and the rest are behind
// a fourth card, Other, which opens a list of them beside it. The one picked
// from the list takes the card's place, so there are never more than four.
const FIRST = ['arc', 'chrome', 'safari', 'dia', 'brave', 'zen', 'firefox', 'edge', 'helium', 'comet', 'vivaldi', 'opera', 'opera-gx', 'chromium'];
const PRESETS = 3;
let fromOthers = null;

const inOrder = () => {
  const place = (browser) => (FIRST.indexOf(browser.key) + 1) || FIRST.length + 1;
  return browsers().sort((a, b) => place(a) - place(b));
};

const art = (browser) => {
  if (isIcon(browser.icon)) {
    const icon = orbit.node('img');
    icon.src = browser.icon;
    icon.alt = '';
    return icon;
  }
  return orbit.node('span', 'initial', browser.name.slice(0, 1));
};

const card = (browser) => {
  const tile = orbit.node('button', 'tile');
  tile.type = 'button';
  tile.dataset.key = browser.key;
  tile.setAttribute('aria-pressed', String(browser.key === picked));
  // Everything of it comes, every profile: say so when there are several.
  const words = orbit.node('span', 'words');
  words.append(orbit.node('span', 'name', browser.name));
  if (browser.profiles.length > 1) words.append(orbit.node('span', 'sub', orbit.t(`${browser.profiles.length} 个配置`, `${browser.profiles.length} profiles`)));
  tile.append(art(browser), words);
  tile.onclick = () => pick(browser.key);
  return tile;
};

const closeOthers = () => {
  $('others').hidden = true;
  document.querySelector('#sources .tile.other')?.setAttribute('aria-expanded', 'false');
};

function drawTiles() {
  const all = inOrder();
  // One left over is shown as itself: a card that hid a single browser
  // would be no shorter.
  const cut = all.length <= PRESETS + 1 ? all.length : PRESETS;
  const tiles = all.slice(0, cut).map(card);
  const rest = all.slice(cut);
  if (rest.length) {
    const chosen = rest.find((browser) => browser.key === fromOthers);
    const other = orbit.node('button', 'tile other');
    other.type = 'button';
    other.setAttribute('aria-haspopup', 'true');
    other.setAttribute('aria-expanded', 'false');
    other.setAttribute('aria-pressed', String(Boolean(chosen) && chosen.key === picked));
    const words = orbit.node('span', 'words');
    if (chosen) {
      // The one taken from the list, where Other was. A press brings the
      // list back, to change it.
      words.append(orbit.node('span', 'name', chosen.name), orbit.node('span', 'sub', orbit.t('其他', 'Other')));
      other.append(art(chosen), words);
    } else {
      const stack = orbit.node('span', 'stack');
      stack.append(...rest.slice(0, 3).map(art));
      words.append(orbit.node('span', 'name', orbit.t('其他', 'Other')), orbit.node('span', 'sub', orbit.t(`还有 ${rest.length} 个`, `${rest.length} more`)));
      other.append(stack, words);
    }
    other.onclick = (event) => {
      event.stopPropagation();
      const open = $('others').hidden;
      $('others').hidden = !open;
      other.setAttribute('aria-expanded', String(open));
    };
    tiles.push(other);
    $('others').replaceChildren(...rest.map((browser) => {
      const row = orbit.node('button', 'row');
      row.type = 'button';
      row.setAttribute('aria-pressed', String(browser.key === picked));
      row.append(art(browser), orbit.node('span', 'name', browser.name));
      row.onclick = () => {
        fromOthers = browser.key;
        closeOthers();
        pick(browser.key);
      };
      return row;
    }));
  }
  $('sources').replaceChildren(...tiles);
  if (importing) {
    for (const control of $('sources').querySelectorAll('button')) control.disabled = true;
  }
}
// The list goes away at a press anywhere else.
addEventListener('click', (event) => {
  if (!event.target.closest('#others')) closeOthers();
});

const chosen = () => sources.filter((source) => (source.key ?? source.browser) === picked).map((source) => source.id);

$('import-run').onclick = () => {
  if (browsers().find((one) => one.key === picked)?.guided) {
    viaSafari = true;
    return goTo('safari');
  }
  // Once: a second press before the browser answers would start another,
  // nor is another browser to be picked meanwhile.
  importing = true;
  $('import-run').disabled = true;
  for (const control of document.querySelectorAll('#sources button')) control.disabled = true;
  // From the press, not from the browser's answer: should that never come,
  // the way on comes back all the same.
  slow ??= setTimeout(() => {
    $('import-continue').hidden = false;
  }, PATIENCE);
  orbit.send('import-run', { sources: chosen(), bookmarks: true, history: true, extensions: true });
};

// Safari: the browser asks for the file Safari exported, and reads it.
for (const id of ['safari-zone', 'safari-choose']) $(id).onclick = () => orbit.send('import-safari');

const showSafari = (state) => {
  lastSafariState = state;
  const say = (text) => {
    $('safari-status').hidden = !text;
    $('safari-status').textContent = text ?? '';
  };
  const busy = Boolean(state.running);
  $('safari-zone').disabled = busy;
  $('safari-choose').disabled = busy;
  if (busy) return say(state.step ?? orbit.t('正在导入…', 'Bringing it over…'));
  if (state.error) return say(orbit.t(`导入失败：${state.error}`, `That didn't work: ${state.error}`));
  if (!state.done) return say('');
  const done = state.done;
  const parts = [];
  if (done.bookmarks) parts.push(plural(done.bookmarks, '条书签', 'bookmark', 'bookmarks'));
  if (done.history) parts.push(plural(done.history, '条历史记录', 'page of history', 'pages of history'));
  say(parts.length ? orbit.t(`已导入 ${parts.join('、')}。`, `Brought over ${parts.join(', ')}.`) : orbit.t('该文件中没有可导入的内容。', 'There was nothing in that file to bring over.'));
  const warnings = done.warnings ?? [];
  $('safari-warnings').hidden = warnings.length === 0;
  $('safari-warnings').replaceChildren(...warnings.map((warning) => orbit.node('li', '', warning)));
  // The steps are done with.
  document.querySelector('.guide').hidden = true;
  $('safari-lead').hidden = true;
  $('safari-zone').hidden = true;
  $('safari-choose').hidden = true;
  $('safari-skip').hidden = true;
  $('safari-continue').hidden = false;
};

const status = (text) => {
  $('import-status').hidden = !text;
  $('import-status').textContent = text ?? '';
};

// How long an import runs before the way on comes back: it goes on behind,
// and says how it went if the step is still showing.
const PATIENCE = 20000;
let slow = null;

const renderImportStatus = (state) => {
  if (state.running) {
    status(state.step ?? orbit.t('正在导入…', 'Bringing it over…'));
    return;
  }
  if (state.error) {
    status(orbit.t(`导入失败：${state.error}`, `That didn't work: ${state.error}`));
    return;
  }
  if (state.done) {
    const done = state.done;
    const parts = [];
    if (done.spaces) parts.push(plural(done.spaces, '个空间', 'space', 'spaces'));
    if (done.bookmarks) parts.push(plural(done.bookmarks, '条书签', 'bookmark', 'bookmarks'));
    if (done.history) parts.push(plural(done.history, '条历史记录', 'page of history', 'pages of history'));
    if (done.extensions) parts.push(plural(done.extensions, '个扩展', 'extension', 'extensions'));
    status(parts.length ? orbit.t(`已导入 ${parts.join('、')}。`, `Brought over ${parts.join(', ')}.`) : orbit.t('没有需要导入的新内容。', 'There was nothing new to bring over.'));
  }
};

const showImport = (state) => {
  if (state.sources) return showSources(state.sources);
  lastImportState = state;
  if (state.running) {
    importing = true;
    renderImportStatus(state);
    closeOthers();
    for (const control of document.querySelectorAll('#sources button')) control.disabled = true;
    $('import-run').disabled = true;
    $('import-skip').hidden = true;
    return;
  }
  clearTimeout(slow);
  slow = null;
  // Gone on past the step while it ran: said at the end instead, where it
  // will be seen.
  const wasImporting = importing;
  importing = false;
  const late = at?.dataset.step !== 'import' && wasImporting;
  if (late && (state.error || state.done?.warnings?.length)) {
    const why = state.error ?? state.done.warnings[0];
    $('import-late').textContent = orbit.t(`部分内容未能导入：${why}`, `The import didn't all come over: ${why}`);
    $('import-late').hidden = false;
  }
  if (state.error) {
    // Another page's import, as from a second Settings tab, is not this
    // page's to undo.
    renderImportStatus(state);
    // Any browser again, not only the one that failed.
    drawTiles();
    $('import-run').hidden = false;
    $('import-run').disabled = !picked;
    if (wasImporting) $('import-continue').hidden = true;
    $('import-skip').hidden = false;
    return;
  }
  if (state.done) {
    const done = state.done;
    renderImportStatus(state);
    const warnings = done.warnings ?? [];
    $('import-warnings').hidden = warnings.length === 0;
    $('import-warnings').replaceChildren(...warnings.map((warning) => orbit.node('li', '', warning)));
    // What did not come, said once there is something that did.
    $('import-passwords').hidden = !passwordsCome;
    drawTiles();
    $('import-run').disabled = !picked;
    $('import-run').hidden = true;
    $('import-skip').hidden = true;
    $('import-continue').hidden = false;
  }
};

let lastDefaultBrowser = false;
const renderDefault = () => {
  $('default-note').textContent = lastDefaultBrowser
    ? orbit.t('{{short_name}} 已设为默认浏览器。', '{{short_name}} is your default browser.')
    : orbit.t('macOS 将弹出确认提示。', 'macOS will ask you to confirm.');
  defaultButton.disabled = lastDefaultBrowser;
  defaultButton.textContent = lastDefaultBrowser ? orbit.t('已设置', 'Done') : orbit.t('设为默认', 'Make Default');
};

orbit.onLang(() => {
  orbit.applyI18n(I18N);
  renderDefault();
  if (sourcesLoaded) {
    renderImportLead();
    if (sources.length > 0) {
      if (picked) pick(picked);
      else drawTiles();
    }
  }
  if (lastImportState) renderImportStatus(lastImportState);
  if (lastSafariState) showSafari(lastSafariState);
});

orbit.listen((message) => {
  if (message.import) return showImport(message.import);
  if (message.safari) return showSafari(message.safari);
  const { defaultBrowser, savesPasswords, usageQuestion } = message;
  // Only a CEF built with the password patches saves them.
  passwordsCome = Boolean(savesPasswords);
  lastDefaultBrowser = Boolean(defaultBrowser);
  renderDefault();
  // Asked or answered since: the step comes or goes.
  askUsage = Boolean(usageQuestion);
  rail();
});

// `welcome#import` opens straight at the import step, as Settings asks for,
// and so for any other step by its name.
orbit.send('load');
show(steps.find((step) => step.dataset.step === location.hash.slice(1)) ?? steps[0]);
