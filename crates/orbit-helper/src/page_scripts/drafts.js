;(() => {
  // Only the first edit in a document, or after a leave check, invalidates
  // that check. No keystrokes or field contents cross the renderer boundary.
  const report = console.debug.bind(console);
  let watching = true;
  addEventListener('orbit-watch-edits', () => { watching = true; }, true);

  // A rich-text host has no defaultValue. Keep its original markup local to
  // the host, so undoing the edit can make the page eligible for sleep again.
  const tracked = new WeakSet();
  const track = (event, before) => {
    const host = event.composedPath()[0];
    if (!host?.isContentEditable || tracked.has(host)) return;
    tracked.add(host);
    const initial = before ? host.innerHTML : null;
    host.addEventListener('orbit-check-draft', event => {
      if (host.innerHTML !== initial) event.preventDefault();
    });
  };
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
