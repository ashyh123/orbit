// What the browser's own pages share. A page shows what the browser sends it and says
// what was pressed: core.js carries both ways. Nearly everything shown started
// out on some website, so it goes in as text, through `node`, never as markup.
const orbit = (() => {
  const page = document.documentElement.dataset.page;
  const channel = new BroadcastChannel('orbit-pages');
  // How long a dangerous button waits for the second press.
  const CONFIRM_WINDOW = 3000;
  const LANG_KEY = 'orbit-ui-lang';
  const normalize = (value) => (value === 'en' || value === 'en-US' ? 'en' : 'zh-CN');
  const injected = '{{ui_language}}';
  const initial = injected.startsWith('{' + '{')
    ? document.documentElement.lang || 'zh-CN'
    : injected;
  let lang = normalize(localStorage.getItem(LANG_KEY) || initial);
  const langListeners = new Set();

  const applyLang = (next) => {
    const normalized = normalize(next);
    document.documentElement.lang = normalized;
    localStorage.setItem(LANG_KEY, normalized);
    if (normalized === lang) return;
    lang = normalized;
    for (const fn of langListeners) {
      try {
        fn(lang);
      } catch (_) {}
    }
  };
  document.documentElement.lang = lang;

  channel.addEventListener('message', ({ data }) => {
    if (data && data.to === '*' && data.action === 'language' && data.lang) {
      applyLang(data.lang);
    }
  });

  const node = (tag, className, text) => {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text !== undefined) element.textContent = text;
    return element;
  };

  const api = {
    node,
    send: (action, details) => channel.postMessage({ ...details, page, action }),
    listen: (listener) => channel.addEventListener('message', ({ data }) => {
      if (data.to === page) listener(data);
    }),
    // Runs `action` on a second press, soon after a first that only asks.
    confirmed(button, question, action) {
      const label = button.textContent;
      let timer;
      button.onclick = () => {
        if (button.classList.contains('armed')) {
          clearTimeout(timer);
          button.classList.remove('armed');
          button.textContent = label;
          action();
          return;
        }
        button.classList.add('armed');
        button.textContent = question;
        timer = setTimeout(() => {
          button.classList.remove('armed');
          button.textContent = label;
        }, CONFIRM_WINDOW);
      };
    },
    isWeb: (url) => /^https?:\/\//i.test(url),
    lang: () => lang,
    isZh: () => lang === 'zh-CN',
    t: (zh, en) => (lang === 'zh-CN' ? zh : en),
    setLang: applyLang,
    onLang(fn) {
      langListeners.add(fn);
      fn(lang);
      return () => langListeners.delete(fn);
    },
    applyI18n(dict) {
      const pick = (entry) => (Array.isArray(entry) ? api.t(entry[0], entry[1]) : entry);
      for (const el of document.querySelectorAll('[data-i18n]')) {
        const entry = dict[el.dataset.i18n];
        if (entry) el.textContent = pick(entry);
      }
      for (const el of document.querySelectorAll('[data-i18n-placeholder]')) {
        const entry = dict[el.dataset.i18nPlaceholder];
        if (entry) el.placeholder = pick(entry);
      }
      for (const el of document.querySelectorAll('[data-i18n-aria]')) {
        const entry = dict[el.dataset.i18nAria];
        if (entry) el.setAttribute('aria-label', pick(entry));
      }
      for (const el of document.querySelectorAll('[data-i18n-title]')) {
        const entry = dict[el.dataset.i18nTitle];
        if (entry) el.title = pick(entry);
      }
    },
  };

  channel.postMessage({ page, action: 'lang' });
  return api;
})();
