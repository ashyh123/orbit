(() => {
  const HOST_ID = '__orbit_hint_mode_host';
  const DISMISS_KEY = '__orbitHintModeDismiss';

  if (typeof window[DISMISS_KEY] === 'function') {
    window[DISMISS_KEY]();
    return;
  }
  const existing = document.getElementById(HOST_ID);
  if (existing) {
    existing.remove();
    return;
  }

  const ALPHABET = 'asdfghjklqweruiopzxcvnm';
  const SELECTOR = [
    'a[href]',
    'button',
    'input:not([type=hidden])',
    'textarea',
    'select',
    'summary',
    '[role=button]',
    '[role=link]',
    '[role=tab]',
    '[role=menuitem]',
    '[contenteditable="true"]',
    '[tabindex]:not([tabindex="-1"])',
  ].join(',');

  function generateLabels(count) {
    const n = ALPHABET.length;
    if (count <= 0) return [];
    if (count <= n) {
      return Array.from(ALPHABET.slice(0, count));
    }
    const max = n * n;
    const target = Math.min(count, max);
    let k = 1;
    while (n - k + k * n < target && k < n) {
      k += 1;
    }
    const singleCount = n - k;
    const labels = [];
    for (let i = 0; i < singleCount && labels.length < target; i += 1) {
      labels.push(ALPHABET[i]);
    }
    for (let i = singleCount; i < n && labels.length < target; i += 1) {
      const prefix = ALPHABET[i];
      for (let j = 0; j < n && labels.length < target; j += 1) {
        labels.push(prefix + ALPHABET[j]);
      }
    }
    return labels;
  }

  function isVisible(el) {
    const rect = el.getBoundingClientRect();
    if (
      rect.width <= 0 ||
      rect.height <= 0 ||
      rect.bottom <= 0 ||
      rect.right <= 0 ||
      rect.top >= window.innerHeight ||
      rect.left >= window.innerWidth
    ) {
      return null;
    }
    const style = window.getComputedStyle(el);
    if (style.visibility === 'hidden' || style.display === 'none') {
      return null;
    }
    return rect;
  }

  function collectTargets(root, seen, out) {
    if (!root || typeof root.querySelectorAll !== 'function') return;
    const matches = root.querySelectorAll(SELECTOR);
    for (const el of matches) {
      if (el.id === HOST_ID || seen.has(el)) continue;
      seen.add(el);
      const rect = isVisible(el);
      if (rect) {
        out.push({ el, rect });
      }
    }
    const all = root.querySelectorAll('*');
    for (const el of all) {
      if (el.id !== HOST_ID && el.shadowRoot) {
        collectTargets(el.shadowRoot, seen, out);
      }
    }
  }

  const targets = [];
  collectTargets(document, new Set(), targets);
  if (targets.length === 0) {
    return;
  }

  const labels = generateLabels(targets.length);
  const count = Math.min(targets.length, labels.length);

  const host = document.createElement('div');
  host.id = HOST_ID;
  host.style.cssText =
    'position: fixed; inset: 0; pointer-events: none; z-index: 2147483647; margin: 0; padding: 0; border: 0;';

  const shadow = host.attachShadow({ mode: 'open' });
  const style = document.createElement('style');
  style.textContent = `
    .orbit-hint {
      position: fixed;
      padding: 1px 5px;
      border-radius: 4px;
      background: #ffd60a;
      color: #111111;
      border: 1px solid rgba(0, 0, 0, 0.35);
      box-shadow: 0 2px 6px rgba(0, 0, 0, 0.28);
      font: 700 11px/14px ui-monospace, SFMono-Regular, Menlo, Monaco, monospace;
      letter-spacing: 0.04em;
      text-transform: uppercase;
      white-space: nowrap;
      user-select: none;
    }
    .orbit-hint[hidden] {
      display: none;
    }
    .orbit-hint-matched {
      color: #b45309;
      opacity: 0.65;
    }
  `;
  shadow.appendChild(style);

  const hints = [];
  const vw = window.innerWidth;
  const vh = window.innerHeight;

  for (let i = 0; i < count; i += 1) {
    const { el, rect } = targets[i];
    const code = labels[i];
    const badge = document.createElement('span');
    badge.className = 'orbit-hint';
    const matched = document.createElement('span');
    matched.className = 'orbit-hint-matched';
    const rest = document.createElement('span');
    rest.textContent = code;
    badge.appendChild(matched);
    badge.appendChild(rest);

    const top = Math.max(2, Math.min(vh - 20, rect.top));
    const left = Math.max(2, Math.min(vw - 32, rect.left));
    badge.style.top = `${top}px`;
    badge.style.left = `${left}px`;
    shadow.appendChild(badge);
    hints.push({ el, code, badge, matched, rest });
  }

  (document.documentElement || document.body).appendChild(host);

  let typed = '';

  function updateFilter() {
    for (const hint of hints) {
      if (hint.code.startsWith(typed)) {
        hint.badge.hidden = false;
        hint.matched.textContent = typed;
        hint.rest.textContent = hint.code.slice(typed.length);
      } else {
        hint.badge.hidden = true;
      }
    }
  }

  function activateElement(el, shiftKey) {
    const anchor = el.tagName === 'A' ? el : el.closest('a[href]');
    if (shiftKey && anchor && anchor.href) {
      window.open(anchor.href, '_blank', 'noopener');
      return;
    }
    if (typeof el.focus === 'function') {
      el.focus({ preventScroll: true });
    }
    const tag = el.tagName;
    const isTextInput =
      tag === 'TEXTAREA' ||
      el.isContentEditable ||
      (tag === 'INPUT' &&
        !['button', 'submit', 'reset', 'checkbox', 'radio', 'file', 'image'].includes(
          (el.type || '').toLowerCase(),
        ));
    if (!isTextInput && typeof el.click === 'function') {
      el.click();
    }
  }

  function dismiss() {
    window.removeEventListener('keydown', onKeyDown, true);
    window.removeEventListener('mousedown', onPointerDismiss, true);
    window.removeEventListener('pointerdown', onPointerDismiss, true);
    if (host.parentNode) {
      host.parentNode.removeChild(host);
    }
    delete window[DISMISS_KEY];
  }

  function onPointerDismiss() {
    dismiss();
  }

  function onKeyDown(e) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      dismiss();
      return;
    }
    if (e.key === 'Backspace') {
      e.preventDefault();
      e.stopPropagation();
      if (typed.length > 0) {
        typed = typed.slice(0, -1);
        updateFilter();
      }
      return;
    }
    if (e.metaKey || e.ctrlKey || e.altKey) {
      return;
    }
    const ch = e.key.length === 1 ? e.key.toLowerCase() : '';
    if (!ch || !ALPHABET.includes(ch)) {
      return;
    }
    e.preventDefault();
    e.stopPropagation();

    const next = typed + ch;
    const exact = hints.find((h) => h.code === next);
    if (exact) {
      const target = exact.el;
      const shift = e.shiftKey;
      dismiss();
      activateElement(target, shift);
      return;
    }
    if (hints.some((h) => h.code.startsWith(next))) {
      typed = next;
      updateFilter();
    }
  }

  window[DISMISS_KEY] = dismiss;
  window.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('mousedown', onPointerDismiss, true);
  window.addEventListener('pointerdown', onPointerDismiss, true);
})();
