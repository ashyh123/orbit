// The History page, straight from Chromium's own list. Titles and addresses
// come from websites: they go in as text, and only web addresses become links.
const days = document.getElementById('days');
const empty = document.getElementById('empty');
const more = document.getElementById('more');
const search = document.getElementById('search');
const BATCH = 200;
// A pause in typing before looking anything up.
const SEARCH_DELAY = 150;
let shown = [];
let cursor = null;
// Bumped by each new search, so a slow old answer cannot replace a newer one.
let generation = 0;
let timer;

const SCHEME = '{{scheme}}' === '{' + '{scheme}}' ? 'sedna' : '{{scheme}}';
const CORE_ID = chrome?.runtime?.id || location.host;
const BRIDGE_DIRS = new Set(['orbit_bridge', 'bark_bridge']);
const BUILTIN_PAGES = {
  'manage.html': 'extensions',
  'settings.html': 'settings',
  'history.html': 'history',
  'downloads.html': 'downloads',
  'reader.html': 'reader',
  'welcome.html': 'welcome',
  'about.html': 'about',
};

const I18N = {
  title: ['历史记录', 'History'],
  search: ['搜索历史记录', 'Search history'],
  empty: ['暂无历史记录。', 'Nothing here.'],
  more: ['显示更多', 'Show More'],
};

const dayName = (date) => {
  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  if (date.toDateString() === today.toDateString()) return orbit.t('今天', 'Today');
  if (date.toDateString() === yesterday.toDateString()) return orbit.t('昨天', 'Yesterday');
  return date.toLocaleDateString(orbit.isZh() ? 'zh-CN' : 'en-US', { weekday: 'long', month: 'long', day: 'numeric', year: 'numeric' });
};

const parseBridgePage = (url) => {
  try {
    const parsed = new URL(url);
    if (parsed.protocol !== 'chrome-extension:') return null;
    const parts = parsed.pathname.replace(/^\/+/, '').split('/');
    if (parts.length !== 2 || !BRIDGE_DIRS.has(parts[0])) return null;
    return { extId: parsed.host, file: parts[1] };
  } catch {
    return null;
  }
};

const isInternalPage = (url) => {
  const page = parseBridgePage(url);
  if (!page) return false;
  if (page.file === 'host.html') return true;
  return page.extId === CORE_ID && page.file === 'probe.html';
};

const builtinUrl = (url) => {
  const page = parseBridgePage(url);
  if (!page || page.extId !== CORE_ID) return null;
  const name = BUILTIN_PAGES[page.file];
  return name ? `${SCHEME}://${name}` : null;
};

const host = (url) => {
  const builtin = builtinUrl(url);
  if (builtin) return builtin;
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
};

const row = (item) => {
  const node = orbit.node('div', 'row');
  const time = new Date(item.lastVisitTime).toLocaleTimeString(orbit.isZh() ? 'zh-CN' : 'en-US', { hour: 'numeric', minute: '2-digit' });
  const about = orbit.node('div');
  const title = item.title || item.url;
  const link = orbit.node(orbit.isWeb(item.url) ? 'a' : 'span', 'title', title);
  if (orbit.isWeb(item.url)) link.href = item.url;
  about.append(link, orbit.node('p', 'note', `${time} · ${host(item.url)}`));
  const remove = orbit.node('button', '', orbit.t('删除', 'Delete'));
  remove.onclick = async () => {
    await chrome.history.deleteUrl({ url: item.url });
    shown = shown.filter((other) => other !== item);
    render();
    orbit.send('history-changed');
  };
  node.append(about, remove);
  return node;
};

const render = () => {
  const groups = new Map();
  for (const item of shown) {
    const name = dayName(new Date(item.lastVisitTime));
    if (!groups.has(name)) groups.set(name, []);
    groups.get(name).push(item);
  }
  days.replaceChildren(...[...groups].flatMap(([name, items]) => {
    const card = orbit.node('div', 'card');
    card.append(...items.map(row));
    return [orbit.node('h2', 'group', name), card];
  }));
  empty.hidden = shown.length > 0;
};

const load = async (fresh) => {
  generation += 1;
  const mine = generation;
  const prevCursor = fresh ? null : cursor;
  const found = await chrome.history.search({
    text: search.value,
    startTime: 0,
    endTime: prevCursor ?? Date.now(),
    maxResults: BATCH,
  });
  if (mine !== generation) return;
  const nextCursor = found.at(-1)?.lastVisitTime ?? null;
  cursor = fresh ? nextCursor : (nextCursor ?? prevCursor);
  const known = new Set(fresh ? [] : shown.map((item) => item.id));
  const added = found.filter((item) => !isInternalPage(item.url) && !known.has(item.id));
  shown = fresh ? added : [...shown, ...added];
  more.hidden =
    found.length < BATCH ||
    nextCursor == null ||
    (!fresh && nextCursor === prevCursor && added.length === 0);
  render();
};

search.oninput = () => {
  clearTimeout(timer);
  timer = setTimeout(() => load(true), SEARCH_DELAY);
};
orbit.onLang(() => {
  orbit.applyI18n(I18N);
  if (shown.length) render();
});
more.onclick = () => load(false);
load(true);
