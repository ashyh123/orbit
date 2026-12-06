;(() => {
  // Says when the page has first painted something, to the app. A new tab's
  // page is kept out of sight until then: before it, a browser shows blank
  // white, which flashes in a dark window ahead of a dark site. Only the
  // page itself, not the frames in it, and once.
  if (window !== window.top) return;
  try {
    const debug = console.debug.bind(console);
    Object.defineProperty(window, Symbol.for('gpui.bridge'), {
      value: (prefix, sym, onReply, { checkToken, onReady } = {}) => {
        const stringify = JSON.stringify;
        let token = null;
        const post = message => debug(prefix + stringify(message));
        const send = message => post({ __proto__: null, ...message, token });
        Object.defineProperty(window, Symbol.for(sym), {
          __proto__: null,
          value: reply => {
            const said = reply?.token;
            if (typeof said === 'string') {
              if (token === null) {
                token = said;
                send({ kind: 'ready' });
                onReady?.();
              } else if (checkToken && said !== token) {
                return;
              } else if (!checkToken) {
                token = said;
              }
            } else if (checkToken) {
              return;
            }
            onReply(reply);
          },
        });
        return { send, token: () => token, hello: () => post({ kind: 'hello' }) };
      },
    });
    let said = false;
    const watcher = new PerformanceObserver(list => {
      if (said || !list.getEntries().length) return;
      said = true;
      watcher.disconnect();
      debug('gpui-cef:message:first-paint');
    });
    watcher.observe({ type: 'paint', buffered: true });
  } catch {}
})();
