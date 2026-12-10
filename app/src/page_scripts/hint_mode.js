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
  const MAX_IFRAME_DEPTH = 4;
  const MAX_IFRAMES = 32;
  const PROBE_SIZE = 100;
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

  function isVisible(el, ownerWin, offsetX, offsetY, clip) {
    const rect = el.getBoundingClientRect();
    const top = rect.top + offsetY;
    const left = rect.left + offsetX;
    const bottom = rect.bottom + offsetY;
    const right = rect.right + offsetX;
    if (
      rect.width <= 0 ||
      rect.height <= 0 ||
      bottom <= clip.top ||
      right <= clip.left ||
      top >= clip.bottom ||
      left >= clip.right
    ) {
      return null;
    }
    const view = ownerWin || window;
    const style = view.getComputedStyle(el);
    if (style.visibility === 'hidden' || style.display === 'none') {
      return null;
    }
    return { top, left, bottom, right, width: rect.width, height: rect.height };
  }

  function collectTargets(root, seen, seenDocs, out, offsetX, offsetY, clip, depth, state) {
    if (!root || typeof root.querySelectorAll !== 'function') return;
    const ownerDoc = root.nodeType === 9 ? root : root.ownerDocument || document;
    const ownerWin = ownerDoc.defaultView || window;
    const matches = root.querySelectorAll(SELECTOR);
    for (const el of matches) {
      if (el.id === HOST_ID || seen.has(el)) continue;
      seen.add(el);
      const rect = isVisible(el, ownerWin, offsetX, offsetY, clip);
      if (rect) {
        out.push({ el, rect });
      }
    }
    const all = root.querySelectorAll('*');
    for (const el of all) {
      if (el.id === HOST_ID) continue;
      if (el.shadowRoot) {
        collectTargets(
          el.shadowRoot,
          seen,
          seenDocs,
          out,
          offsetX,
          offsetY,
          clip,
          depth,
          state,
        );
      }
      const tag = (el.tagName || '').toUpperCase();
      if (
        (tag === 'IFRAME' || tag === 'FRAME') &&
        depth < MAX_IFRAME_DEPTH &&
        state.frames < MAX_IFRAMES
      ) {
        try {
          const frameStyle = ownerWin.getComputedStyle(el);
          if (frameStyle.visibility === 'hidden' || frameStyle.display === 'none') {
            continue;
          }
          const frameRect = el.getBoundingClientRect();
          if (frameRect.width <= 0 || frameRect.height <= 0) {
            continue;
          }
          const childDoc = el.contentDocument;
          if (!childDoc || seenDocs.has(childDoc)) {
            continue;
          }
          const borderLeft = parseFloat(frameStyle.borderLeftWidth) || 0;
          const borderTop = parseFloat(frameStyle.borderTopWidth) || 0;
          const borderRight = parseFloat(frameStyle.borderRightWidth) || 0;
          const borderBottom = parseFloat(frameStyle.borderBottomWidth) || 0;
          const padLeft = parseFloat(frameStyle.paddingLeft) || 0;
          const padTop = parseFloat(frameStyle.paddingTop) || 0;
          const padRight = parseFloat(frameStyle.paddingRight) || 0;
          const padBottom = parseFloat(frameStyle.paddingBottom) || 0;
          const childOffsetX = offsetX + frameRect.left + borderLeft + padLeft;
          const childOffsetY = offsetY + frameRect.top + borderTop + padTop;
          const childClip = {
            left: Math.max(clip.left, childOffsetX),
            top: Math.max(clip.top, childOffsetY),
            right: Math.min(clip.right, offsetX + frameRect.right - borderRight - padRight),
            bottom: Math.min(clip.bottom, offsetY + frameRect.bottom - borderBottom - padBottom),
          };
          if (childClip.right <= childClip.left || childClip.bottom <= childClip.top) {
            continue;
          }
          seenDocs.add(childDoc);
          state.frames += 1;
          if (childDoc.defaultView) {
            state.childWindows.add(childDoc.defaultView);
          }
          collectTargets(
            childDoc,
            seen,
            seenDocs,
            out,
            childOffsetX,
            childOffsetY,
            childClip,
            depth + 1,
            state,
          );
        } catch (_) {
          // Cross-origin or sandboxed iframe: skip safely.
        }
      }
    }
  }

  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const rootClip = { left: 0, top: 0, right: vw, bottom: vh };
  const targets = [];
  const traversalState = { frames: 0, childWindows: new Set() };
  const seenDocs = new Set([document]);
  collectTargets(document, new Set(), seenDocs, targets, 0, 0, rootClip, 0, traversalState);
  if (targets.length === 0) {
    return;
  }

  const labels = generateLabels(targets.length);
  const count = Math.min(targets.length, labels.length);

  const host = document.createElement('div');
  host.id = HOST_ID;
  host.style.cssText =
    'position: fixed; top: 0; left: 0; width: 0; height: 0; overflow: visible; pointer-events: none; z-index: 2147483647; margin: 0; padding: 0; border: 0;';

  const shadow = host.attachShadow({ mode: 'open' });
  const style = document.createElement('style');
  style.textContent = `
    .orbit-hint {
      position: absolute;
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
  (document.documentElement || document.body).appendChild(host);

  // Measure the actual viewport position & scale of `host` so CSS `transform`,
  // `perspective`, `filter`, or root offsets on `<html>` do not shift badges.
  function measureOverlayTransform() {
    const probe = document.createElement('div');
    probe.style.cssText = `position: absolute; top: 0; left: 0; width: ${PROBE_SIZE}px; height: ${PROBE_SIZE}px; pointer-events: none; visibility: hidden; margin: 0; padding: 0; border: 0;`;
    shadow.appendChild(probe);
    const rect = probe.getBoundingClientRect();
    probe.remove();
    const scaleX = rect.width > 0.01 ? rect.width / PROBE_SIZE : 1;
    const scaleY = rect.height > 0.01 ? rect.height / PROBE_SIZE : 1;
    return { offsetX: rect.left, offsetY: rect.top, scaleX, scaleY };
  }

  const overlay = measureOverlayTransform();
  const hints = [];
  const frag = document.createDocumentFragment();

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
    badge.style.top = `${(top - overlay.offsetY) / overlay.scaleY}px`;
    badge.style.left = `${(left - overlay.offsetX) / overlay.scaleX}px`;
    frag.appendChild(badge);
    hints.push({ el, code, badge, matched, rest });
  }
  shadow.appendChild(frag);

  let typed = '';
  let dismissed = false;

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
    const targetWin = el.ownerDocument?.defaultView || window;
    const tag = (el.tagName || '').toUpperCase();
    const anchor = tag === 'A' ? el : el.closest('a[href]');
    if (shiftKey && anchor && anchor.href) {
      targetWin.open(anchor.href, '_blank', 'noopener');
      return;
    }
    if (targetWin !== window && typeof targetWin.focus === 'function') {
      try {
        targetWin.focus();
      } catch (_) {}
    }
    if (typeof el.focus === 'function') {
      el.focus({ preventScroll: true });
    }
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

  const attachedChildWindows = [];

  function dismiss() {
    if (dismissed) return;
    dismissed = true;
    window.removeEventListener('keydown', onKeyDown, true);
    window.removeEventListener('mousedown', onDismissEvent, true);
    window.removeEventListener('pointerdown', onDismissEvent, true);
    window.removeEventListener('scroll', onDismissEvent, true);
    window.removeEventListener('resize', onDismissEvent);
    window.removeEventListener('blur', onDismissEvent);
    document.removeEventListener('visibilitychange', onVisibilityChange);
    for (const childWin of attachedChildWindows) {
      try {
        childWin.removeEventListener('keydown', onKeyDown, true);
        childWin.removeEventListener('mousedown', onDismissEvent, true);
        childWin.removeEventListener('pointerdown', onDismissEvent, true);
        childWin.removeEventListener('scroll', onDismissEvent, true);
        childWin.removeEventListener('resize', onDismissEvent);
      } catch (_) {}
    }
    attachedChildWindows.length = 0;
    if (host.parentNode) {
      host.parentNode.removeChild(host);
    }
    delete window[DISMISS_KEY];
  }

  function onDismissEvent() {
    dismiss();
  }

  function onVisibilityChange() {
    if (document.hidden) {
      dismiss();
    }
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
  window.addEventListener('mousedown', onDismissEvent, true);
  window.addEventListener('pointerdown', onDismissEvent, true);
  window.addEventListener('scroll', onDismissEvent, true);
  window.addEventListener('resize', onDismissEvent);
  window.addEventListener('blur', onDismissEvent);
  document.addEventListener('visibilitychange', onVisibilityChange);
  for (const childWin of traversalState.childWindows) {
    try {
      childWin.addEventListener('keydown', onKeyDown, true);
      childWin.addEventListener('mousedown', onDismissEvent, true);
      childWin.addEventListener('pointerdown', onDismissEvent, true);
      childWin.addEventListener('scroll', onDismissEvent, true);
      childWin.addEventListener('resize', onDismissEvent);
      attachedChildWindows.push(childWin);
    } catch (_) {}
  }
})();
