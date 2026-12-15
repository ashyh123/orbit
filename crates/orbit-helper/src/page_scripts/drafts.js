;(() => {
  // Only the first edit in a document, or after a leave check, invalidates
  // that check. No keystrokes or field contents cross the renderer boundary.
  const report = console.debug.bind(console);
  let watching = true;
  addEventListener('orbit-watch-edits', () => { watching = true; }, true);

  // A page can mirror input into defaultValue without saving it. Keep the
  // pre-edit value in this document only. Detached controls can be collected.
  const originals = new WeakMap();
  const textTypes = new Set(['text', 'search', 'email', 'tel', 'url']);
  const checkDraft = event => {
    const host = event.currentTarget;
    if (!originals.has(host)) return;
    // For a select this signals a trusted edit. The idle probe compares the
    // actual selection with its defaults, even if the page disabled it.
    if (host instanceof HTMLSelectElement ||
        (host.isContentEditable ? host.innerHTML : host.value) !== originals.get(host)) {
      event.preventDefault();
    }
  };
  const track = (event, before) => {
    const host = event.composedPath()[0];
    if (!host || originals.has(host)) return;
    if (host instanceof HTMLSelectElement) {
      originals.set(host, null);
    } else if (host instanceof HTMLTextAreaElement ||
               (host instanceof HTMLInputElement && textTypes.has(host.type))) {
      originals.set(host, before ? host.value : host.defaultValue);
    } else if (host.isContentEditable) {
      originals.set(host, before ? host.innerHTML : null);
    } else {
      return;
    }
    host.addEventListener('orbit-check-draft', checkDraft);
  };
  addEventListener('reset', event => {
    const form = event.target;
    if (!event.isTrusted || !(form instanceof HTMLFormElement)) return;
    queueMicrotask(() => {
      if (!event.defaultPrevented) {
        for (const field of form.elements) originals.delete(field);
      }
    });
  }, true);
  addEventListener('beforeinput', event => {
    if (event.isTrusted) track(event, true);
  }, true);
  addEventListener('input', event => {
    if (!event.isTrusted) return;
    if (watching) {
      watching = false;
      report('gpui-cef:message:orbit-edited');
    }
    // Some editing commands have no beforeinput. In doubt, keep the draft.
    track(event, false);
  }, true);
})();
