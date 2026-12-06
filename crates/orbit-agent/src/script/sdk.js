// Orbit Agent High-Level JS SDK (loaded once per QuickJS-NG context).
(function () {
  "use strict";

  // --- Error type & serialization ---
  class OrbitError extends Error {
    constructor(code, message) {
      super(message != null ? String(message) : "Orbit error");
      this.name = "OrbitError";
      this.code = code || "failed";
    }
  }
  globalThis.OrbitError = OrbitError;

  globalThis.__orbit_serialize_error = function (e) {
    return JSON.stringify({
      code: (e && e.code) ? String(e.code) : "failed",
      message: (e && e.message) ? String(e.message) : String(e),
      stack: (e && e.stack) ? String(e.stack) : "",
      // Where the script made the Orbit call that failed: the rejection
      // itself has no script frames on its stack.
      site: (e && e.site) ? String(e.site) : "",
    });
  };

  // --- Promise dispatch bridge ---
  let _nextId = 1;
  const _pending = new Map();

  globalThis.__orbit_resolve = function (id, jsonStr) {
    const entry = _pending.get(id);
    if (!entry) return;
    _pending.delete(id);
    try {
      const value = (jsonStr === undefined || jsonStr === "")
        ? undefined
        : JSON.parse(jsonStr);
      entry.resolve(value);
    } catch (err) {
      entry.reject(new OrbitError("failed", "Failed to parse Orbit reply: " + String(err)));
    }
  };

  globalThis.__orbit_reject = function (id, code, message) {
    const entry = _pending.get(id);
    if (!entry) return;
    _pending.delete(id);
    const err = new OrbitError(code || "failed", message != null ? String(message) : "Orbit call failed");
    if (entry.site) err.site = entry.site;
    entry.reject(err);
  };

  function _call(method, args) {
    // The script's own frames, so a failure can name the line that called.
    const site = String(new Error().stack || "");
    return new Promise((resolve, reject) => {
      const id = _nextId++;
      _pending.set(id, { resolve, reject, site });
      __orbit_start(id, String(method), JSON.stringify(args ?? {}), site);
    });
  }

  // --- sleep ---
  globalThis.sleep = function (ms) {
    return new Promise((resolve, reject) => {
      const id = _nextId++;
      _pending.set(id, { resolve, reject });
      __orbit_sleep(id, Math.max(0, Number(ms) || 0));
    });
  };

  // --- console ---
  function _formatArg(arg) {
    if (typeof arg === "string") return arg;
    if (arg instanceof Error) return arg.message ? String(arg.message) : String(arg);
    if (arg === undefined) return "undefined";
    if (arg === null) return "null";
    if (typeof arg === "object") {
      try {
        return JSON.stringify(arg);
      } catch (_) {
        return String(arg);
      }
    }
    return String(arg);
  }

  function _log(level, args) {
    const parts = [];
    for (let i = 0; i < args.length; i++) {
      parts.push(_formatArg(args[i]));
    }
    __orbit_log(level, parts.join(" "));
  }

  globalThis.console = {
    log: function () { _log("log", arguments); },
    info: function () { _log("info", arguments); },
    warn: function () { _log("warn", arguments); },
    error: function () { _log("error", arguments); },
  };

  // --- fs / env / cwd ---
  function _fs(op, args) {
    const raw = __orbit_fs(op, JSON.stringify(args ?? {}));
    let res;
    try {
      res = JSON.parse(raw);
    } catch (err) {
      throw new Error(`fs.${op} returned invalid JSON: ${err}`);
    }
    if (!res || !res.ok) {
      throw new Error((res && res.error) ? String(res.error) : `fs.${op} failed`);
    }
    return res.value;
  }

  globalThis.fs = {
    readText(path) {
      return _fs("readText", { path: String(path) });
    },
    writeText(path, content) {
      return _fs("writeText", { path: String(path), content: String(content) });
    },
    readJson(path) {
      return _fs("readJson", { path: String(path) });
    },
    writeJson(path, value, pretty = true) {
      return _fs("writeJson", { path: String(path), value, pretty: Boolean(pretty) });
    },
    exists(path) {
      return _fs("exists", { path: String(path) });
    },
    mkdir(path) {
      return _fs("mkdir", { path: String(path) });
    },
    list(path) {
      return _fs("list", { path: String(path) });
    },
  };

  globalThis.env = function (key) {
    return __orbit_env(String(key));
  };

  globalThis.cwd = function () {
    return __orbit_cwd();
  };

  function _skill(op, args) {
    const raw = __orbit_skill(op, JSON.stringify(args ?? {}));
    let res;
    try {
      res = JSON.parse(raw);
    } catch (err) {
      throw new Error(`skill.${op} returned invalid JSON: ${err}`);
    }
    if (!res || !res.ok) {
      throw new Error((res && res.error) ? String(res.error) : `skill.${op} failed`);
    }
    return res.value;
  }

  function _help(topic) {
    return __orbit_help(topic === undefined || topic === null ? "" : String(topic));
  }

  // --- Base64 polyfills (atob / btoa) ---
  const _B64_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  const _B64_LOOKUP = new Uint8Array(128);
  for (let i = 0; i < _B64_CHARS.length; i++) {
    _B64_LOOKUP[_B64_CHARS.charCodeAt(i)] = i;
  }

  if (typeof globalThis.btoa !== "function") {
    globalThis.btoa = function (input) {
      const str = String(input);
      let out = "";
      let i = 0;
      const len = str.length;
      while (i < len) {
        const c1 = str.charCodeAt(i++);
        if (c1 > 0xff) throw new Error("btoa: character out of Latin1 range");
        if (i >= len) {
          out += _B64_CHARS[c1 >> 2] + _B64_CHARS[(c1 & 3) << 4] + "==";
          break;
        }
        const c2 = str.charCodeAt(i++);
        if (c2 > 0xff) throw new Error("btoa: character out of Latin1 range");
        if (i >= len) {
          out +=
            _B64_CHARS[c1 >> 2] +
            _B64_CHARS[((c1 & 3) << 4) | (c2 >> 4)] +
            _B64_CHARS[(c2 & 0xf) << 2] +
            "=";
          break;
        }
        const c3 = str.charCodeAt(i++);
        if (c3 > 0xff) throw new Error("btoa: character out of Latin1 range");
        out +=
          _B64_CHARS[c1 >> 2] +
          _B64_CHARS[((c1 & 3) << 4) | (c2 >> 4)] +
          _B64_CHARS[((c2 & 0xf) << 2) | (c3 >> 6)] +
          _B64_CHARS[c3 & 0x3f];
      }
      return out;
    };
  }

  if (typeof globalThis.atob !== "function") {
    globalThis.atob = function (input) {
      const clean = String(input).replace(/[\t\n\f\r ]+/g, "");
      if (clean.length % 4 === 1) {
        throw new Error("atob: invalid base64 length");
      }
      let out = "";
      let i = 0;
      while (i < clean.length) {
        const a = clean.charCodeAt(i++);
        const b = clean.charCodeAt(i++);
        const c = i < clean.length ? clean.charCodeAt(i++) : 61;
        const d = i < clean.length ? clean.charCodeAt(i++) : 61;
        const v1 = a < 128 ? _B64_LOOKUP[a] : 0;
        const v2 = b < 128 ? _B64_LOOKUP[b] : 0;
        const v3 = c === 61 ? 0 : (c < 128 ? _B64_LOOKUP[c] : 0);
        const v4 = d === 61 ? 0 : (d < 128 ? _B64_LOOKUP[d] : 0);
        const triple = (v1 << 18) | (v2 << 12) | (v3 << 6) | v4;
        out += String.fromCharCode((triple >> 16) & 0xff);
        if (c !== 61) out += String.fromCharCode((triple >> 8) & 0xff);
        if (d !== 61) out += String.fromCharCode(triple & 0xff);
      }
      return out;
    };
  }

  // --- URLSearchParams & URL polyfills ---
  function _encodeQueryPart(str) {
    return encodeURIComponent(String(str))
      .replace(/[!'()~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase())
      .replace(/%20/g, "+");
  }

  function _decodeQueryPart(str) {
    try {
      return decodeURIComponent(String(str).replace(/\+/g, " "));
    } catch (_) {
      return String(str).replace(/\+/g, " ");
    }
  }

  class URLSearchParams {
    constructor(init, _onChange) {
      this._entries = [];
      this._onChange = typeof _onChange === "function" ? _onChange : null;
      if (init == null) return;
      if (typeof init === "string") {
        this._parse(init);
      } else if (init instanceof URLSearchParams) {
        for (const [k, v] of init._entries) {
          this._entries.push([k, v]);
        }
      } else if (Array.isArray(init)) {
        for (const pair of init) {
          if (!pair || pair.length !== 2) {
            throw new TypeError("URLSearchParams sequence entry must have 2 elements");
          }
          this._entries.push([String(pair[0]), String(pair[1])]);
        }
      } else if (typeof init === "object") {
        for (const key of Object.keys(init)) {
          this._entries.push([String(key), String(init[key])]);
        }
      }
    }

    _parse(query) {
      this._entries.length = 0;
      const q = query.startsWith("?") ? query.slice(1) : query;
      if (!q) return;
      for (const part of q.split("&")) {
        if (part === "") continue;
        const eq = part.indexOf("=");
        if (eq === -1) {
          this._entries.push([_decodeQueryPart(part), ""]);
        } else {
          this._entries.push([
            _decodeQueryPart(part.slice(0, eq)),
            _decodeQueryPart(part.slice(eq + 1)),
          ]);
        }
      }
    }

    _notify() {
      if (this._onChange) this._onChange();
    }

    get size() {
      return this._entries.length;
    }

    append(name, value) {
      this._entries.push([String(name), String(value)]);
      this._notify();
    }

    delete(name, value) {
      const k = String(name);
      const hasVal = value !== undefined;
      const v = hasVal ? String(value) : null;
      this._entries = this._entries.filter(([ek, ev]) =>
        ek !== k || (hasVal && ev !== v)
      );
      this._notify();
    }

    get(name) {
      const k = String(name);
      for (const [ek, ev] of this._entries) {
        if (ek === k) return ev;
      }
      return null;
    }

    getAll(name) {
      const k = String(name);
      const out = [];
      for (const [ek, ev] of this._entries) {
        if (ek === k) out.push(ev);
      }
      return out;
    }

    has(name, value) {
      const k = String(name);
      const hasVal = value !== undefined;
      const v = hasVal ? String(value) : null;
      for (const [ek, ev] of this._entries) {
        if (ek === k && (!hasVal || ev === v)) return true;
      }
      return false;
    }

    set(name, value) {
      const k = String(name);
      const v = String(value);
      let found = false;
      const next = [];
      for (const [ek, ev] of this._entries) {
        if (ek === k) {
          if (!found) {
            next.push([k, v]);
            found = true;
          }
        } else {
          next.push([ek, ev]);
        }
      }
      if (!found) next.push([k, v]);
      this._entries = next;
      this._notify();
    }

    sort() {
      this._entries.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      this._notify();
    }

    entries() {
      return this._entries.map(([k, v]) => [k, v])[Symbol.iterator]();
    }

    keys() {
      return this._entries.map(([k]) => k)[Symbol.iterator]();
    }

    values() {
      return this._entries.map(([, v]) => v)[Symbol.iterator]();
    }

    forEach(cb, thisArg) {
      for (const [k, v] of this._entries) {
        cb.call(thisArg, v, k, this);
      }
    }

    [Symbol.iterator]() {
      return this.entries();
    }

    toString() {
      return this._entries
        .map(([k, v]) => `${_encodeQueryPart(k)}=${_encodeQueryPart(v)}`)
        .join("&");
    }
  }

  if (typeof globalThis.URLSearchParams !== "function") {
    globalThis.URLSearchParams = URLSearchParams;
  }

  const _DEFAULT_PORTS = {
    "http:": "80",
    "https:": "443",
    "ws:": "80",
    "wss:": "443",
    "ftp:": "21",
  };

  function _normalizePathname(path) {
    const parts = path.split("/");
    const out = [];
    for (let i = 0; i < parts.length; i++) {
      const seg = parts[i];
      if (seg === "." && i > 0) {
        if (i === parts.length - 1) out.push("");
      } else if (seg === "..") {
        if (out.length > 1) out.pop();
        if (i === parts.length - 1 && out[out.length - 1] !== "") out.push("");
      } else {
        out.push(seg);
      }
    }
    const joined = out.join("/");
    return joined.startsWith("/") ? joined : "/" + joined;
  }

  class URL {
    constructor(input, base) {
      let raw = String(input).trim();
      let baseUrl = null;
      if (base !== undefined) {
        baseUrl = base instanceof URL ? base : new URL(String(base));
      }

      const schemeMatch = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)(.*)$/);
      let protocol = "";
      let rest = raw;

      if (schemeMatch) {
        protocol = schemeMatch[1].toLowerCase();
        rest = schemeMatch[2];
      } else if (baseUrl) {
        protocol = baseUrl.protocol;
        if (raw.startsWith("//")) {
          rest = raw;
        } else if (raw === "") {
          this._initFrom(baseUrl);
          return;
        } else if (raw.startsWith("#")) {
          this._initFrom(baseUrl);
          this.hash = raw;
          return;
        } else if (raw.startsWith("?")) {
          this._initFrom(baseUrl);
          const hashIdx = raw.indexOf("#");
          if (hashIdx !== -1) {
            this._setSearchInternal(raw.slice(0, hashIdx));
            this._hash = raw.slice(hashIdx);
          } else {
            this._setSearchInternal(raw);
            this._hash = "";
          }
          return;
        } else {
          this._initFrom(baseUrl);
          let pathPart = raw;
          let searchPart = "";
          let hashPart = "";
          const hashIdx = pathPart.indexOf("#");
          if (hashIdx !== -1) {
            hashPart = pathPart.slice(hashIdx);
            pathPart = pathPart.slice(0, hashIdx);
          }
          const queryIdx = pathPart.indexOf("?");
          if (queryIdx !== -1) {
            searchPart = pathPart.slice(queryIdx);
            pathPart = pathPart.slice(0, queryIdx);
          }
          if (pathPart.startsWith("/")) {
            this._pathname = _normalizePathname(pathPart);
          } else {
            const baseDir = baseUrl.pathname.slice(0, baseUrl.pathname.lastIndexOf("/") + 1);
            this._pathname = _normalizePathname(baseDir + pathPart);
          }
          this._setSearchInternal(searchPart);
          this._hash = hashPart;
          return;
        }
      } else {
        throw new TypeError("Invalid URL: " + raw);
      }

      this._protocol = protocol;
      this._username = "";
      this._password = "";
      this._hostname = "";
      this._port = "";
      this._pathname = "/";
      this._search = "";
      this._hash = "";

      let hashIdx = rest.indexOf("#");
      if (hashIdx !== -1) {
        this._hash = rest.slice(hashIdx);
        rest = rest.slice(0, hashIdx);
      }
      let queryIdx = rest.indexOf("?");
      if (queryIdx !== -1) {
        this._search = rest.slice(queryIdx);
        rest = rest.slice(0, queryIdx);
      }

      if (rest.startsWith("//")) {
        rest = rest.slice(2);
        const slashIdx = rest.indexOf("/");
        let authority = slashIdx === -1 ? rest : rest.slice(0, slashIdx);
        this._pathname = slashIdx === -1 ? "/" : _normalizePathname(rest.slice(slashIdx));

        const atIdx = authority.lastIndexOf("@");
        if (atIdx !== -1) {
          const userInfo = authority.slice(0, atIdx);
          authority = authority.slice(atIdx + 1);
          const colonIdx = userInfo.indexOf(":");
          if (colonIdx !== -1) {
            this._username = userInfo.slice(0, colonIdx);
            this._password = userInfo.slice(colonIdx + 1);
          } else {
            this._username = userInfo;
          }
        }

        if (authority.startsWith("[")) {
          const endBracket = authority.indexOf("]");
          if (endBracket === -1) throw new TypeError("Invalid URL IPv6 host: " + raw);
          this._hostname = authority.slice(0, endBracket + 1).toLowerCase();
          const after = authority.slice(endBracket + 1);
          if (after.startsWith(":")) this._port = after.slice(1);
        } else {
          const colonIdx = authority.lastIndexOf(":");
          if (colonIdx !== -1) {
            this._hostname = authority.slice(0, colonIdx).toLowerCase();
            this._port = authority.slice(colonIdx + 1);
          } else {
            this._hostname = authority.toLowerCase();
          }
        }
        if (this._port && _DEFAULT_PORTS[this._protocol] === this._port) {
          this._port = "";
        }
      } else {
        this._pathname = rest || "";
      }

      this._searchParams = new URLSearchParams(this._search, () => {
        const s = this._searchParams.toString();
        this._search = s ? "?" + s : "";
      });
    }

    _initFrom(other) {
      this._protocol = other._protocol;
      this._username = other._username;
      this._password = other._password;
      this._hostname = other._hostname;
      this._port = other._port;
      this._pathname = other._pathname;
      this._search = other._search;
      this._hash = other._hash;
      this._searchParams = new URLSearchParams(this._search, () => {
        const s = this._searchParams.toString();
        this._search = s ? "?" + s : "";
      });
    }

    _setSearchInternal(val) {
      const s = String(val);
      this._search = !s ? "" : (s.startsWith("?") ? s : "?" + s);
      this._searchParams._parse(this._search);
    }

    get protocol() { return this._protocol; }
    set protocol(v) {
      const s = String(v).toLowerCase();
      this._protocol = s.endsWith(":") ? s : s + ":";
    }

    get username() { return this._username; }
    set username(v) { this._username = String(v); }

    get password() { return this._password; }
    set password(v) { this._password = String(v); }

    get hostname() { return this._hostname; }
    set hostname(v) { this._hostname = String(v).toLowerCase(); }

    get port() { return this._port; }
    set port(v) {
      const p = String(v);
      this._port = (_DEFAULT_PORTS[this._protocol] === p) ? "" : p;
    }

    get host() {
      return this._port ? `${this._hostname}:${this._port}` : this._hostname;
    }
    set host(v) {
      const s = String(v);
      const colonIdx = s.lastIndexOf(":");
      if (colonIdx !== -1 && !s.endsWith("]")) {
        this.hostname = s.slice(0, colonIdx);
        this.port = s.slice(colonIdx + 1);
      } else {
        this.hostname = s;
        this._port = "";
      }
    }

    get pathname() { return this._pathname; }
    set pathname(v) {
      const s = String(v);
      this._pathname = s.startsWith("/") ? s : "/" + s;
    }

    get search() { return this._search; }
    set search(v) { this._setSearchInternal(v); }

    get searchParams() { return this._searchParams; }

    get hash() { return this._hash; }
    set hash(v) {
      const s = String(v);
      this._hash = !s ? "" : (s.startsWith("#") ? s : "#" + s);
    }

    get origin() {
      if (this._hostname) {
        return `${this._protocol}//${this.host}`;
      }
      return "null";
    }

    get href() {
      const auth = this._username
        ? (this._password ? `${this._username}:${this._password}@` : `${this._username}@`)
        : "";
      const hostPart = this._hostname ? `//${auth}${this.host}` : "";
      return `${this._protocol}${hostPart}${this._pathname}${this._search}${this._hash}`;
    }

    toString() {
      return this.href;
    }

    toJSON() {
      return this.href;
    }
  }

  if (typeof globalThis.URL !== "function") {
    globalThis.URL = URL;
  }

  // --- Snapshot ref helpers ---
  function _extractRef(line) {
    const m = line.match(/\bref=(e\d+)\b/);
    return m ? m[1] : null;
  }

  globalThis.findRefs = function (snapshot, query) {
    const lines = String(snapshot || "").split(/\r?\n/);
    if (query instanceof RegExp) {
      const results = [];
      for (let i = 0; i < lines.length; i++) {
        query.lastIndex = 0;
        if (query.test(lines[i])) {
          const ref = _extractRef(lines[i]);
          if (ref) results.push(ref);
        }
      }
      return results;
    }

    const needle = String(query);
    const exact = [];
    for (let i = 0; i < lines.length; i++) {
      if (lines[i].includes(needle)) {
        const ref = _extractRef(lines[i]);
        if (ref) exact.push(ref);
      }
    }
    if (exact.length > 0) return exact;

    const lower = needle.toLowerCase();
    const insensitive = [];
    for (let i = 0; i < lines.length; i++) {
      if (lines[i].toLowerCase().includes(lower)) {
        const ref = _extractRef(lines[i]);
        if (ref) insensitive.push(ref);
      }
    }
    return insensitive;
  };

  globalThis.findRef = function (snapshot, query) {
    const matches = globalThis.findRefs(snapshot, query);
    return matches.length > 0 ? matches[0] : null;
  };

  // --- Page class ---
  function _normRef(ref) {
    return String(ref).replace(/^@/, "");
  }

  function _isLocator(value) {
    if (typeof value !== "string") return false;
    return (
      value.startsWith("text=") ||
      value.startsWith("role:") ||
      value.startsWith("css:") ||
      value.startsWith("href:")
    );
  }

  function _targetArg(key) {
    return _isLocator(key) ? { locator: key } : { ref: _normRef(key) };
  }

  function _tryJson(text) {
    try {
      return JSON.parse(text);
    } catch (_) {
      return text;
    }
  }

  class Page {
    constructor(id, meta = {}) {
      this.id = id;
      if (meta && typeof meta === "object") {
        if (meta.title !== undefined) this.title = meta.title;
        if (meta.url !== undefined) this.url = meta.url;
        if (meta.loading !== undefined) this.loading = meta.loading;
        if (meta.active !== undefined) this.active = meta.active;
        if (meta.receipt !== undefined) this.receipt = meta.receipt;
      }
    }

    goto(url) {
      return _call("navigate", { tab: this.id, url: String(url) });
    }

    back() {
      return _call("navigate", { tab: this.id, action: "back" });
    }

    forward() {
      return _call("navigate", { tab: this.id, action: "forward" });
    }

    reload() {
      return _call("navigate", { tab: this.id, action: "reload" });
    }

    close() {
      return _call("close_tab", { tab: this.id });
    }

    async snapshot(opts = {}) {
      const res = await _call("snapshot", { tab: this.id, ...opts });
      return (res && res.text !== undefined) ? res.text : String(res);
    }

    diff(opts = {}) {
      return this.snapshot({ ...opts, diff: true });
    }

    async read() {
      const res = await _call("read", { tab: this.id });
      return (res && res.text !== undefined) ? res.text : String(res);
    }

    click(target, opts = {}) {
      if (_isLocator(target)) {
        return _call("click", { tab: this.id, ...opts, locator: target });
      }
      return _call("click", { tab: this.id, ...opts, ref: _normRef(target) });
    }

    type(target, text, opts = {}) {
      if (text === undefined) {
        return _call("type", { tab: this.id, text: String(target) });
      }
      if (_isLocator(target)) {
        return _call("type", { tab: this.id, ...opts, locator: target, text: String(text) });
      }
      return _call("type", { tab: this.id, ...opts, ref: _normRef(target), text: String(text) });
    }

    fill(targetOrFields, textOrOpts, opts = {}) {
      if (typeof targetOrFields === "object" && targetOrFields !== null && !Array.isArray(targetOrFields)) {
        const callOpts = textOrOpts ?? {};
        const steps = [];
        for (const [key, val] of Object.entries(targetOrFields)) {
          if (Array.isArray(val)) {
            steps.push({ tool: "select", args: { tab: this.id, ..._targetArg(key), values: val.map(String) } });
          } else {
            steps.push({
              tool: "type",
              args: {
                tab: this.id,
                ..._targetArg(key),
                text: String(val),
                clear: true,
                ...(callOpts.mode ? { mode: callOpts.mode } : {}),
              },
            });
          }
        }
        if (callOpts.submit !== undefined && callOpts.submit !== null) {
          steps.push({
            tool: "click",
            args: {
              tab: this.id,
              ..._targetArg(callOpts.submit),
              ...(callOpts.submitMode || callOpts.mode ? { mode: callOpts.submitMode ?? callOpts.mode } : {}),
            },
          });
        }
        return _call("batch", {
          steps,
          ...(callOpts.stop_on_error !== undefined ? { stop_on_error: callOpts.stop_on_error } : {}),
          ...(callOpts.then_snapshot !== undefined ? { then_snapshot: callOpts.then_snapshot } : {}),
          ...(callOpts.mode ? { mode: callOpts.mode } : {}),
        });
      }
      return this.type(targetOrFields, textOrOpts, { clear: true, ...opts });
    }

    batch(steps, opts = {}) {
      const list = Array.isArray(steps) ? steps : [];
      const normalized = list.map((step) => {
        if (!step || typeof step !== "object") return step;
        const args = (step.args && typeof step.args === "object")
          ? (step.args.tab === undefined ? { tab: this.id, ...step.args } : step.args)
          : { tab: this.id };
        return { ...step, args };
      });
      return _call("batch", { steps: normalized, ...opts });
    }

    select(target, values, opts = {}) {
      const list = Array.isArray(values) ? values.map(String) : [String(values)];
      if (_isLocator(target)) {
        return _call("select", { tab: this.id, ...opts, locator: target, values: list });
      }
      return _call("select", { tab: this.id, ...opts, ref: _normRef(target), values: list });
    }

    hover(target, opts = {}) {
      if (_isLocator(target)) {
        return _call("hover", { tab: this.id, ...opts, locator: target });
      }
      return _call("hover", { tab: this.id, ...opts, ref: _normRef(target) });
    }

    locator(expr, opts = {}) {
      const locatorExpr = String(expr);
      const baseOpts = opts && typeof opts === "object" ? { ...opts } : {};
      return {
        click: (callOpts = {}) =>
          _call("click", { tab: this.id, ...baseOpts, ...callOpts, locator: locatorExpr }),
        type: (text, callOpts = {}) =>
          _call("type", {
            tab: this.id,
            ...baseOpts,
            ...callOpts,
            locator: locatorExpr,
            text: String(text),
          }),
        select: (values, callOpts = {}) => {
          const list = Array.isArray(values) ? values.map(String) : [String(values)];
          return _call("select", {
            tab: this.id,
            ...baseOpts,
            ...callOpts,
            locator: locatorExpr,
            values: list,
          });
        },
        hover: (callOpts = {}) =>
          _call("hover", { tab: this.id, ...baseOpts, ...callOpts, locator: locatorExpr }),
        waitFor: (callOpts = {}) => {
          const waitValue = locatorExpr.startsWith("css:") ? locatorExpr.slice(4) : locatorExpr;
          return this.waitForSelector(waitValue, { ...baseOpts, ...callOpts });
        },
      };
    }

    press(key, modifiers, opts = {}) {
      const params = { tab: this.id, key: String(key), ...opts };
      if (modifiers !== undefined && modifiers !== null) {
        params.modifiers = Array.isArray(modifiers) ? modifiers : [modifiers];
      }
      return _call("press", params);
    }

    keyDown(key, modifiers) {
      return this.press(key, modifiers, { action: "down" });
    }

    keyUp(key, modifiers) {
      return this.press(key, modifiers, { action: "up" });
    }

    mouse(action, x, y, opts = {}) {
      return _call("mouse", {
        tab: this.id,
        action: String(action),
        x: Number(x),
        y: Number(y),
        ...opts,
      });
    }

    mouseClick(x, y, opts = {}) {
      return this.mouse("click", x, y, opts);
    }

    mouseMove(x, y, opts = {}) {
      return this.mouse("move", x, y, opts);
    }

    mouseDown(x, y, opts = {}) {
      return this.mouse("down", x, y, opts);
    }

    mouseUp(x, y, opts = {}) {
      return this.mouse("up", x, y, opts);
    }

    mouseWheel(x, y, deltaX = 0, deltaY = 0, opts = {}) {
      return this.mouse("wheel", x, y, {
        delta_x: Number(deltaX),
        delta_y: Number(deltaY),
        ...opts,
      });
    }

    dragAndDrop(source, target, opts = {}) {
      const params = { tab: this.id, ...opts };
      if (source && typeof source === "object") {
        params.source_x = Number(source.x);
        params.source_y = Number(source.y);
      } else if (source !== undefined && source !== null) {
        params.source_ref = _normRef(source);
      }
      if (target && typeof target === "object") {
        params.target_x = Number(target.x);
        params.target_y = Number(target.y);
      } else if (target !== undefined && target !== null) {
        params.target_ref = _normRef(target);
      }
      return _call("drag_and_drop", params);
    }

    upload(refOrFiles, filesOrOpts, opts = {}) {
      if (Array.isArray(refOrFiles)) {
        return _call("upload", {
          tab: this.id,
          files: refOrFiles.map(String),
          ...(filesOrOpts || {}),
        });
      }
      return _call("upload", {
        tab: this.id,
        ref: _normRef(refOrFiles),
        files: Array.isArray(filesOrOpts) ? filesOrOpts.map(String) : [String(filesOrOpts)],
        ...(opts || {}),
      });
    }

    setFiles(refOrFiles, filesOrOpts, opts = {}) {
      return this.upload(refOrFiles, filesOrOpts, opts);
    }

    waitForDownload(opts = {}) {
      return _call("wait_for_download", { tab: this.id, ...opts });
    }

    scroll(opts = {}) {
      const params = { tab: this.id, ...opts };
      if (params.ref !== undefined) params.ref = _normRef(params.ref);
      return _call("scroll", params);
    }

    paste(text, html) {
      const params = { tab: this.id, text: String(text) };
      if (html !== undefined) params.html = String(html);
      return _call("paste", params);
    }

    wait(opts = {}) {
      return _call("wait", { tab: this.id, ...opts });
    }

    waitForText(value, timeoutMs) {
      const params = { for: "text", value: String(value) };
      if (timeoutMs !== undefined) params.timeout_ms = timeoutMs;
      return this.wait(params);
    }

    waitForSelector(selector, opts) {
      const params = { for: "selector", value: String(selector) };
      if (typeof opts === "number") {
        params.timeout_ms = opts;
      } else if (opts && typeof opts === "object") {
        if (opts.state !== undefined) params.state = String(opts.state);
        if (opts.timeout_ms !== undefined) params.timeout_ms = opts.timeout_ms;
      }
      return this.wait(params);
    }

    waitForFunction(fn, arg, opts) {
      const value = typeof fn === "function" ? fn.toString() : String(fn);
      const params = { for: "function", value };
      if (arg !== undefined) params.arg = arg;
      if (typeof opts === "number") {
        params.timeout_ms = opts;
      } else if (opts && typeof opts === "object") {
        Object.assign(params, opts);
      }
      return this.wait(params);
    }

    waitForUrl(value, timeoutMs) {
      const params = { for: "url", value: String(value) };
      if (timeoutMs !== undefined) params.timeout_ms = timeoutMs;
      return this.wait(params);
    }

    waitForNetworkIdle(timeoutMs) {
      const params = { for: "networkidle" };
      if (timeoutMs !== undefined) params.timeout_ms = timeoutMs;
      return this.wait(params);
    }

    waitForLoad(timeoutMs) {
      const params = { for: "load" };
      if (timeoutMs !== undefined) params.timeout_ms = timeoutMs;
      return this.wait(params);
    }

    watch(conditions, opts = {}) {
      const list = Array.isArray(conditions) ? conditions : [conditions];
      const extra = typeof opts === "number" ? { timeout_ms: opts } : (opts ?? {});
      return _call("wait", { tab: this.id, for: "watch", conditions: list, ...extra });
    }

    async eval(fnOrExpr, arg, timeoutMs) {
      let expression;
      if (typeof fnOrExpr === "function") {
        const serializedArg = arg === undefined ? "" : JSON.stringify(arg);
        expression = `(${fnOrExpr.toString()})(${serializedArg})`;
      } else {
        expression = String(fnOrExpr);
      }
      const params = { tab: this.id, expression };
      if (timeoutMs !== undefined && timeoutMs !== null) {
        params.timeout_ms = timeoutMs;
      }
      const res = await _call("eval", params);
      if (res && typeof res === "object") {
        if (res.value !== undefined) return res.value;
        if (res.text !== undefined) return _tryJson(res.text);
      }
      return res;
    }

    fetch(url, opts = {}) {
      return _call("fetch", { tab: this.id, url: String(url), ...opts });
    }

    fetchAll(requests, opts = {}) {
      const list = Array.isArray(requests) ? requests : [requests];
      return _call("fetch", { tab: this.id, requests: list, ...opts });
    }

    screenshot(opts = {}) {
      const params = { tab: this.id, ...opts };
      if (params.ref !== undefined) params.ref = _normRef(params.ref);
      return _call("screenshot", params);
    }

    console(opts = {}) {
      return _call("console", { tab: this.id, ...opts });
    }

    network(opts = {}) {
      return _call("network", { tab: this.id, ...opts });
    }

    apis(opts = {}) {
      const params = typeof opts === "string" ? { filter: opts } : (opts ?? {});
      return _call("network", { tab: this.id, action: "apis", ...params });
    }

    networkBody(requestId) {
      return _call("network", { tab: this.id, action: "body", request_id: String(requestId) });
    }

    exportHar(opts = {}) {
      if (typeof opts === "string") {
        return _call("network", { tab: this.id, action: "har", save_as: opts });
      }
      return _call("network", { tab: this.id, action: "har", ...opts });
    }

    blockUrls(urls) {
      const list = Array.isArray(urls) ? urls.map(String) : [String(urls)];
      return _call("network", { tab: this.id, action: "block", urls: list });
    }

    mockRoute(rules) {
      const list = Array.isArray(rules) ? rules : [rules];
      return _call("network", { tab: this.id, action: "mock", rules: list });
    }

    clearNetworkRules() {
      return _call("network", { tab: this.id, action: "clear_rules" });
    }

    cdp(method, params) {
      const payload = { tab: this.id, method: String(method) };
      if (params !== undefined) payload.params = params;
      return _call("cdp", payload);
    }

    cookies(urls) {
      const payload = { tab: this.id, action: "get" };
      if (urls !== undefined) {
        payload.urls = Array.isArray(urls) ? urls.map(String) : [String(urls)];
      }
      return _call("cookies", payload);
    }

    setCookies(cookies) {
      return _call("cookies", {
        tab: this.id,
        action: "set",
        cookies: Array.isArray(cookies) ? cookies : [cookies],
      });
    }

    deleteCookies(opts = {}) {
      const payload = { tab: this.id, action: "delete" };
      if (typeof opts === "string") {
        payload.name = opts;
      } else if (opts && typeof opts === "object") {
        Object.assign(payload, opts);
      }
      return _call("cookies", payload);
    }

    clearCookies() {
      return _call("cookies", { tab: this.id, action: "clear" });
    }

    exportStorageState() {
      return _call("cookies", { tab: this.id, action: "export_state" });
    }

    importStorageState(state) {
      return _call("cookies", { tab: this.id, action: "import_state", state });
    }

    pdf(opts = {}) {
      if (typeof opts === "string") {
        return _call("pdf", { tab: this.id, path: opts });
      }
      return _call("pdf", { tab: this.id, ...opts });
    }

    setAudioMuted(muted) {
      return _call("set_audio_muted", { tab: this.id, muted: Boolean(muted) });
    }

    dialog(accept = true, promptText) {
      const params = { tab: this.id, accept: Boolean(accept) };
      if (promptText !== undefined) params.prompt_text = String(promptText);
      return _call("dialog", params);
    }

    findRef(snap, query) {
      return globalThis.findRef(snap, query);
    }

    findRefs(snap, query) {
      return globalThis.findRefs(snap, query);
    }

    get webmcp() {
      const page = this;
      return {
        list() {
          return page.eval(
            "(()=>{const mc=navigator.modelContext||document.modelContext;if(!mc)return{available:false,tools:[]};const t=typeof mc.getTools==='function'?mc.getTools():(mc.tools||[]);return{available:true,tools:Array.from(t,x=>({name:x.name,description:x.description||'',inputSchema:x.inputSchema||null}))}})()"
          );
        },
        call(name, args = {}) {
          const expr = `((n,a)=>{const mc=navigator.modelContext||document.modelContext;if(!mc)throw new Error('WebMCP modelContext not available');if(typeof mc.callTool==='function')return mc.callTool(n,a);const t=(typeof mc.getTools==='function'?mc.getTools():(mc.tools||[])).find(x=>x.name===n);if(!t||typeof t.execute!=='function')throw new Error('WebMCP tool not found: '+n);return t.execute(a)})(${JSON.stringify(String(name))},${JSON.stringify(args ?? {})})`;
          return page.eval(expr);
        },
      };
    }
  }
  globalThis.Page = Page;

  // --- orbit namespace ---
  globalThis.orbit = {
    async open(url, opts = {}) {
      const res = await _call("open", { url: String(url), ...opts });
      let tabId = (res && typeof res === "object" && res.tab) ? res.tab : null;
      if (!tabId && res && typeof res.text === "string") {
        const m = res.text.match(/\b(w\d+-t\d+|t\d+)\b/);
        if (m) tabId = m[1];
      }
      return new Page(tabId, (res && typeof res === "object") ? res : {});
    },

    async tabs() {
      const res = await _call("tabs", {});
      if (res && Array.isArray(res.tabs)) {
        return res.tabs.map((t) => new Page(t.tab || t.id, t));
      }
      if (res && typeof res.text === "string") {
        const pages = [];
        for (const line of res.text.split(/\r?\n/)) {
          const m = line.match(/\b(w\d+-t\d+|t\d+)\b/);
          if (m) pages.push(new Page(m[1], {}));
        }
        return pages;
      }
      return [];
    },

    page(tabId) {
      return new Page(tabId);
    },

    spaces() {
      return _call("spaces", {});
    },

    space(opts = {}) {
      const params = typeof opts === "string" ? { action: opts } : (opts ?? {});
      return _call("space", params);
    },

    split(opts = {}) {
      const params = typeof opts === "string" ? { action: opts } : (opts ?? {});
      return _call("split", params);
    },

    pins(opts = {}) {
      const params = typeof opts === "string" ? { action: opts } : (opts ?? {});
      return _call("pins", params);
    },

    history(opts = {}) {
      const params = typeof opts === "string" ? { action: opts } : (opts ?? {});
      return _call("history", params);
    },

    extensions(opts = {}) {
      const params = typeof opts === "string" ? { action: opts } : (opts ?? {});
      return _call("extensions", params);
    },

    downloads(opts = {}) {
      const params = typeof opts === "string" ? { action: opts } : (opts ?? {});
      return _call("downloads", params);
    },

    switchSpace(space, reason) {
      return _call("switch_space", { space: String(space), reason: String(reason) });
    },

    takeOver(reasonOrOpts, spaceOrOpts) {
      if (reasonOrOpts && typeof reasonOrOpts === "object") {
        return _call("take_over", { ...reasonOrOpts });
      }
      const params = { reason: String(reasonOrOpts) };
      if (typeof spaceOrOpts === "string") {
        if (spaceOrOpts) params.space = spaceOrOpts;
      } else if (spaceOrOpts && typeof spaceOrOpts === "object") {
        Object.assign(params, spaceOrOpts);
      }
      return _call("take_over", params);
    },

    handOff(reason, opts = {}) {
      const params = { reason: String(reason) };
      if (opts && typeof opts === "object") {
        if (opts.non_blocking !== undefined) {
          params.non_blocking = Boolean(opts.non_blocking);
        }
      }
      return _call("hand_off", params);
    },

    task(opts = {}) {
      const params = {};
      if (typeof opts === "string") {
        params.action = opts;
      } else if (opts && typeof opts === "object") {
        Object.assign(params, opts);
        if (Array.isArray(params.keep)) {
          params.keep = params.keep.map((item) =>
            item instanceof Page ? item.id : String(item)
          );
        }
      }
      return _call("task", params);
    },

    waitForControl(timeoutMs) {
      const params = {};
      if (timeoutMs !== undefined) params.timeout_ms = timeoutMs;
      return _call("wait_for_control", params);
    },

    release(summaryOrOpts) {
      const params = {};
      if (typeof summaryOrOpts === "string") {
        params.summary = summaryOrOpts;
      } else if (summaryOrOpts && typeof summaryOrOpts === "object") {
        if (summaryOrOpts.summary !== undefined) params.summary = String(summaryOrOpts.summary);
        if (summaryOrOpts.close !== undefined) params.close = Boolean(summaryOrOpts.close);
        if (summaryOrOpts.name !== undefined && summaryOrOpts.name !== null) {
          params.name = String(summaryOrOpts.name);
        }
        if (summaryOrOpts.present !== undefined && summaryOrOpts.present !== null) {
          params.present = String(summaryOrOpts.present);
        }
        if (summaryOrOpts.keep !== undefined) {
          if (summaryOrOpts.keep === "all") {
            params.keep = "all";
          } else if (Array.isArray(summaryOrOpts.keep)) {
            params.keep = summaryOrOpts.keep.map((item) =>
              item instanceof Page ? item.id : String(item)
            );
          }
        }
      } else if (summaryOrOpts !== undefined && summaryOrOpts !== null) {
        params.summary = String(summaryOrOpts);
      }
      return _call("release", params);
    },

    async skill(name, params = {}) {
      const loaded = _skill("load", { name: String(name) });
      const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
      const fn = new AsyncFunction("params", "orbit", loaded.code);
      return await fn(params ?? {}, globalThis.orbit);
    },

    skills: {
      list() {
        return _skill("list", {});
      },
      save(name, code, opts = {}) {
        const o = typeof opts === "string" ? { description: opts } : (opts ?? {});
        return _skill("save", {
          name: String(name),
          code: String(code),
          description: o.description ? String(o.description) : "",
          domains: Array.isArray(o.domains) ? o.domains.map(String) : [],
        });
      },
      remove(name) {
        return _skill("remove", { name: String(name) });
      },
    },

    help(topic) {
      return _help(topic);
    },

    call(tool, args = {}) {
      return _call(String(tool), args ?? {});
    },
  };
})();
