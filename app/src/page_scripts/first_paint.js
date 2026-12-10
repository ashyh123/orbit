const { bridge: __orbitMakeBridge, dispatch: __orbitDispatch } = (() => {
  const debug = console.debug.bind(console);
  const parse = JSON.parse;
  const slice = Function.prototype.call.bind(String.prototype.slice);
  const charCodeAt = Function.prototype.call.bind(String.prototype.charCodeAt);
  const mapGet = Function.prototype.call.bind(Map.prototype.get);
  const mapSet = Function.prototype.call.bind(Map.prototype.set);
  const setProto = Object.setPrototypeOf;
  const isArray = Array.isArray;
  const ownKeys = Object.keys;
  const getOwnProp = Object.getOwnPropertyDescriptor;
  const hasOwn = Object.hasOwn;
  const isFiniteNum = Number.isFinite;
  const HEX = '0123456789abcdef';
  const MAX_DEPTH = 8;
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

  const quote = str => {
    let out = '"';
    let start = 0;
    for (let i = 0; i < str.length; i++) {
      const c = charCodeAt(str, i);
      let esc = null;
      if (c === 34) esc = '\\"';
      else if (c === 92) esc = '\\\\';
      else if (c === 8) esc = '\\b';
      else if (c === 12) esc = '\\f';
      else if (c === 10) esc = '\\n';
      else if (c === 13) esc = '\\r';
      else if (c === 9) esc = '\\t';
      else if (c < 32) {
        const hi = c >> 4;
        const lo = c & 15;
        esc = '\\u00' + slice(HEX, hi, hi + 1) + slice(HEX, lo, lo + 1);
      }
      if (esc !== null) {
        if (i > start) out += slice(str, start, i);
        out += esc;
        start = i + 1;
      }
    }
    if (start < str.length) out += slice(str, start, str.length);
    return out + '"';
  };

  const serializeValue = (value, depth) => {
    if (value === null) return 'null';
    const type = typeof value;
    if (type === 'string') return quote(value);
    if (type === 'boolean') return value ? 'true' : 'false';
    if (type === 'number') return isFiniteNum(value) ? '' + value : 'null';
    if (type !== 'object' || depth >= MAX_DEPTH) return undefined;
    if (isArray(value)) {
      let out = '[';
      for (let i = 0; i < value.length; i++) {
        if (i > 0) out += ',';
        const desc = getOwnProp(value, '' + i);
        const encoded =
          desc && hasOwn(desc, 'value') ? serializeValue(desc.value, depth + 1) : undefined;
        out += encoded === undefined ? 'null' : encoded;
      }
      return out + ']';
    }
    return serializeObject(value, depth, null);
  };

  // Self-contained JSON serializer using only document_start-captured
  // intrinsics so page-tampered JSON.stringify or *.prototype.toJSON cannot
  // intercept, alter, or exfiltrate bridge messages or tokens.
  const serializeObject = (obj, depth, authToken) => {
    const keys = ownKeys(obj);
    let out = '{';
    let first = true;
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      if (authToken !== null && k === 'token') continue;
      const desc = getOwnProp(obj, k);
      if (!desc || !hasOwn(desc, 'value')) continue;
      const encoded = serializeValue(desc.value, depth + 1);
      if (encoded === undefined) continue;
      if (!first) out += ',';
      first = false;
      out += quote(k) + ':' + encoded;
    }
    if (authToken !== null) {
      if (!first) out += ',';
      out += '"token":' + quote(authToken);
    }
    return out + '}';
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
      try {
        if (!message || typeof message !== 'object' || isArray(message)) return;
        const authToken = isHexToken(token) ? token : null;
        post(serializeObject(message, 0, authToken));
      } catch {}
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
    if (!reply || typeof reply !== 'object' || isArray(reply)) return;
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
