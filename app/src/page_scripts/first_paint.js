const { bridge: __orbitMakeBridge, dispatch: __orbitDispatch } = (() => {
  const debug = console.debug.bind(console);
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const slice = Function.prototype.call.bind(String.prototype.slice);
  const charCodeAt = Function.prototype.call.bind(String.prototype.charCodeAt);
  const mapGet = Function.prototype.call.bind(Map.prototype.get);
  const mapSet = Function.prototype.call.bind(Map.prototype.set);
  const setProto = Object.setPrototypeOf;
  const isArray = Array.isArray;
  const ownKeys = Object.keys;
  const receivers = new Map();

  const isHexToken = value => {
    if (typeof value !== 'string' || value.length === 0 || value.length > 64) return false;
    for (let i = 0; i < value.length; i++) {
      const c = charCodeAt(value, i);
      const ok = (c >= 48 && c <= 57) || (c >= 65 && c <= 70) || (c >= 97 && c <= 102);
      if (!ok) return false;
    }
    return true;
  };

  const stripProto = value => {
    if (value && typeof value === 'object') {
      if (!isArray(value)) setProto(value, null);
      const keys = ownKeys(value);
      for (let i = 0; i < keys.length; i++) stripProto(value[keys[i]]);
    }
    return value;
  };

  const bridge = (prefix, sym, onReply, { checkToken, onReady } = {}) => {
    let token = null;
    const post = raw => debug(prefix + raw);
    const send = message => {
      const base = stringify({ __proto__: null, ...message });
      if (typeof base !== 'string' || slice(base, 0, 1) !== '{' || slice(base, -1) !== '}') {
        return;
      }
      if (isHexToken(token)) {
        // Splice the token outside JSON.stringify so a page-tampered
        // String.prototype.toJSON cannot intercept or exfiltrate it.
        const sep = base.length > 2 ? ',' : '';
        post(slice(base, 0, -1) + sep + '"token":"' + token + '"}');
      } else {
        post(base);
      }
    };
    mapSet(receivers, sym, reply => {
      const said = reply?.token;
      if (typeof said === 'string' && isHexToken(said)) {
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
    });
    return {
      send,
      token: () => token,
      hello: () => post('{"kind":"hello"}'),
    };
  };

  const dispatch = (sym, json) => {
    const receiver = mapGet(receivers, sym);
    if (typeof receiver !== 'function') return;
    let reply;
    try {
      reply = stripProto(parse(json));
    } catch {
      return;
    }
    if (!reply || typeof reply !== 'object') return;
    try {
      receiver(reply);
    } catch {}
  };

  // Says when the page has first painted something, to the app. A new tab's
  // page is kept out of sight until then: before it, a browser shows blank
  // white, which flashes in a dark window ahead of a dark site. Only the
  // page itself, not the frames in it, and once.
  if (window === window.top) {
    try {
      let said = false;
      const watcher = new PerformanceObserver(list => {
        if (said || !list.getEntries().length) return;
        said = true;
        watcher.disconnect();
        debug('gpui-cef:message:first-paint');
      });
      watcher.observe({ type: 'paint', buffered: true });
    } catch {}
  }

  return { bridge, dispatch };
})();
