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

  function _waitKind(page, kind, value, timeoutMs) {
    const p = { for: kind };
    if (value !== undefined) p.value = String(value);
    if (timeoutMs !== undefined) p.timeout_ms = timeoutMs;
    return page.wait(p);
  }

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

  globalThis.__orbit_clear_pending = function () {
    _pending.clear();
  };

  function _normalizeTimeoutOpts(opts) {
    if (typeof opts === "number") return { timeout_ms: opts };
    if (!opts || typeof opts !== "object") return {};
    const out = { ...opts };
    if (out.timeoutMs !== undefined) {
      if (out.timeout_ms === undefined) out.timeout_ms = out.timeoutMs;
      delete out.timeoutMs;
    }
    return out;
  }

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

  // --- Base64 & URL bindings (backed by Rust base64 / url crates) ---
  if (typeof globalThis.btoa !== "function") {
    globalThis.btoa = (input) => __orbit_btoa(String(input));
  }
  if (typeof globalThis.atob !== "function") {
    globalThis.atob = (input) => __orbit_atob(String(input));
  }

  class URLSearchParams {
    constructor(init, _onChange) {
      this._entries = [];
      this._onChange = typeof _onChange === "function" ? _onChange : null;
      if (init == null) return;
      if (typeof init === "string") this._parse(init);
      else if (init instanceof URLSearchParams) this._entries = init._entries.map(([k, v]) => [k, v]);
      else if (Array.isArray(init)) {
        for (const p of init) {
          if (!p || p.length !== 2) throw new TypeError("URLSearchParams sequence entry must have 2 elements");
          this._entries.push([String(p[0]), String(p[1])]);
        }
      } else if (typeof init === "object") {
        for (const k of Object.keys(init)) this._entries.push([String(k), String(init[k])]);
      }
    }
    _parse(q) { this._entries = JSON.parse(__orbit_qs_parse(String(q))); }
    _notify() { if (this._onChange) this._onChange(); }
    get size() { return this._entries.length; }
    append(k, v) { this._entries.push([String(k), String(v)]); this._notify(); }
    delete(k, v) {
      const sk = String(k), hasV = v !== undefined, sv = hasV ? String(v) : null;
      this._entries = this._entries.filter(([ek, ev]) => ek !== sk || (hasV && ev !== sv));
      this._notify();
    }
    get(k) { const sk = String(k); const e = this._entries.find(([ek]) => ek === sk); return e ? e[1] : null; }
    getAll(k) { const sk = String(k); return this._entries.filter(([ek]) => ek === sk).map(([, ev]) => ev); }
    has(k, v) {
      const sk = String(k), hasV = v !== undefined, sv = hasV ? String(v) : null;
      return this._entries.some(([ek, ev]) => ek === sk && (!hasV || ev === sv));
    }
    set(k, v) {
      const sk = String(k), sv = String(v);
      let seen = false;
      this._entries = this._entries.filter(([ek]) => ek !== sk || (!seen && (seen = true)));
      const idx = this._entries.findIndex(([ek]) => ek === sk);
      if (idx >= 0) this._entries[idx][1] = sv; else this._entries.push([sk, sv]);
      this._notify();
    }
    sort() { this._entries.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this._notify(); }
    entries() { return this._entries.map(([k, v]) => [k, v])[Symbol.iterator](); }
    keys() { return this._entries.map(([k]) => k)[Symbol.iterator](); }
    values() { return this._entries.map(([, v]) => v)[Symbol.iterator](); }
    forEach(cb, thisArg) { for (const [k, v] of this._entries) cb.call(thisArg, v, k, this); }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return __orbit_qs_stringify(JSON.stringify(this._entries)); }
  }
  if (typeof globalThis.URLSearchParams !== "function") globalThis.URLSearchParams = URLSearchParams;

  const _DEFAULT_PORTS = { "http:": "80", "https:": "443", "ws:": "80", "wss:": "443", "ftp:": "21" };

  class URL {
    constructor(input, base) {
      const p = JSON.parse(__orbit_url_parse(String(input), base !== undefined ? String(base) : undefined));
      this._protocol = p.protocol;
      this._username = p.username;
      this._password = p.password;
      this._hostname = p.hostname;
      this._port = p.port;
      this._pathname = p.pathname;
      this._search = p.search;
      this._hash = p.hash;
      this._origin = p.origin;
      this._searchParams = new URLSearchParams(this._search, () => {
        const s = this._searchParams.toString();
        this._search = s ? "?" + s : "";
      });
    }
    _setSearchInternal(v) {
      const s = String(v);
      this._search = !s ? "" : (s.startsWith("?") ? s : "?" + s);
      this._searchParams._parse(this._search);
    }
    get protocol() { return this._protocol; }
    set protocol(v) { const s = String(v).toLowerCase(); this._protocol = s.endsWith(":") ? s : s + ":"; }
    get username() { return this._username; }
    set username(v) { this._username = String(v); }
    get password() { return this._password; }
    set password(v) { this._password = String(v); }
    get hostname() { return this._hostname; }
    set hostname(v) { this._hostname = String(v).toLowerCase(); }
    get port() { return this._port; }
    set port(v) { const p = String(v); this._port = (_DEFAULT_PORTS[this._protocol] === p) ? "" : p; }
    get host() { return this._port ? `${this._hostname}:${this._port}` : this._hostname; }
    set host(v) {
      const s = String(v), c = s.lastIndexOf(":");
      if (c !== -1 && !s.endsWith("]")) { this.hostname = s.slice(0, c); this.port = s.slice(c + 1); }
      else { this.hostname = s; this._port = ""; }
    }
    get pathname() { return this._pathname; }
    set pathname(v) { const s = String(v); this._pathname = s.startsWith("/") ? s : "/" + s; }
    get search() { return this._search; }
    set search(v) { this._setSearchInternal(v); }
    get searchParams() { return this._searchParams; }
    get hash() { return this._hash; }
    set hash(v) { const s = String(v); this._hash = !s ? "" : (s.startsWith("#") ? s : "#" + s); }
    get origin() { return this._hostname ? `${this._protocol}//${this.host}` : this._origin; }
    get href() {
      const auth = this._username ? (this._password ? `${this._username}:${this._password}@` : `${this._username}@`) : "";
      const hostPart = this._hostname ? `//${auth}${this.host}` : "";
      return `${this._protocol}${hostPart}${this._pathname}${this._search}${this._hash}`;
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }
  if (typeof globalThis.URL !== "function") globalThis.URL = URL;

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

  // A Page keeps the url and title from the last reply that carried them,
  // so `page.url` follows the tab instead of the moment the handle was made.
  function _absorbMeta(page, res) {
    if (!res || typeof res !== "object") return res;
    if (typeof res.url === "string") page.url = res.url;
    if (typeof res.title === "string") page.title = res.title;
    if (typeof res.loading === "boolean") page.loading = res.loading;
    if (typeof res.showing === "boolean") {
      page.showing = res.showing;
      page.active = res.showing;
    } else if (typeof res.active === "boolean") {
      page.active = res.active;
      page.showing = res.active;
    }
    // navigate replies: "Now at t21: Title\nhttps://..."
    const m = typeof res.text === "string" ? res.text.match(/^Now at \S+: (.*)\n/) : null;
    if (m && m[1] !== "(no title)") page.title = m[1];
    return res;
  }

  // snapshot and read text open with "title\nurl\n".
  function _absorbHeader(page, text) {
    const lines = text.split("\n", 2);
    if (lines.length === 2 && /^[a-z][a-z0-9+.-]*:\S*$/i.test(lines[1])) {
      page.title = lines[0];
      page.url = lines[1];
    }
    return text;
  }

  async function _refreshMeta(page) {
    const res = await _call("tabs", {});
    const tab = (res && Array.isArray(res.tabs))
      ? res.tabs.find((t) => (t.tab || t.id) === page.id)
      : null;
    if (tab) _absorbMeta(page, tab);
  }

  // These waits usually follow a navigation, so pick up where the tab landed.
  async function _waitThenRefresh(page, kind, value, timeoutMs) {
    const res = await _waitKind(page, kind, value, timeoutMs);
    await _refreshMeta(page);
    return res;
  }

  class Page {
    constructor(id, meta = {}) {
      this.id = id;
      if (meta && typeof meta === "object") {
        if (meta.title !== undefined) this.title = meta.title;
        if (meta.url !== undefined) this.url = meta.url;
        if (meta.loading !== undefined) this.loading = meta.loading;
        if (meta.showing !== undefined) this.showing = meta.showing;
        else if (meta.active !== undefined) this.showing = meta.active;
        if (meta.active !== undefined) this.active = meta.active;
        else if (meta.showing !== undefined) this.active = meta.showing;
        if (meta.receipt !== undefined) this.receipt = meta.receipt;
      }
    }

    async goto(url) {
      return _absorbMeta(this, await _call("navigate", { tab: this.id, url: String(url) }));
    }

    async back() { return _absorbMeta(this, await _call("navigate", { tab: this.id, action: "back" })); }
    async forward() { return _absorbMeta(this, await _call("navigate", { tab: this.id, action: "forward" })); }
    async reload() { return _absorbMeta(this, await _call("navigate", { tab: this.id, action: "reload" })); }
    close() { return _call("close_tab", { tab: this.id }); }

    async snapshot(opts = {}) {
      const res = await _call("snapshot", { tab: this.id, ...opts });
      return (res && res.text !== undefined) ? _absorbHeader(this, res.text) : String(res);
    }

    diff(opts = {}) {
      return this.snapshot({ ...opts, diff: true });
    }

    async read() {
      const res = await _call("read", { tab: this.id });
      return (res && res.text !== undefined) ? _absorbHeader(this, res.text) : String(res);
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

    keyDown(key, modifiers) { return this.press(key, modifiers, { action: "down" }); }
    keyUp(key, modifiers) { return this.press(key, modifiers, { action: "up" }); }

    mouse(action, x, y, opts = {}) {
      return _call("mouse", { tab: this.id, action: String(action), x: Number(x), y: Number(y), ...opts });
    }
    mouseClick(x, y, opts = {}) { return this.mouse("click", x, y, opts); }
    mouseMove(x, y, opts = {}) { return this.mouse("move", x, y, opts); }
    mouseDown(x, y, opts = {}) { return this.mouse("down", x, y, opts); }
    mouseUp(x, y, opts = {}) { return this.mouse("up", x, y, opts); }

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
      return _call("wait_for_download", { tab: this.id, ..._normalizeTimeoutOpts(opts) });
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
      return _call("wait", { tab: this.id, ..._normalizeTimeoutOpts(opts) });
    }

    waitForText(value, timeoutMs) { return _waitKind(this, "text", value, timeoutMs); }
    waitForSelector(selector, opts) {
      const params = { for: "selector", value: String(selector) };
      if (typeof opts === "number") params.timeout_ms = opts;
      else if (opts && typeof opts === "object") {
        if (opts.state !== undefined) params.state = String(opts.state);
        if (opts.timeout_ms !== undefined) params.timeout_ms = opts.timeout_ms;
        else if (opts.timeoutMs !== undefined) params.timeout_ms = opts.timeoutMs;
      }
      return this.wait(params);
    }
    waitForFunction(fn, arg, opts) {
      const params = { for: "function", value: typeof fn === "function" ? fn.toString() : String(fn) };
      if (arg !== undefined) params.arg = arg;
      Object.assign(params, _normalizeTimeoutOpts(opts));
      return this.wait(params);
    }
    waitForUrl(value, timeoutMs) { return _waitThenRefresh(this, "url", value, timeoutMs); }
    waitForNetworkIdle(timeoutMs) { return _waitThenRefresh(this, "networkidle", undefined, timeoutMs); }
    waitForLoad(timeoutMs) { return _waitThenRefresh(this, "load", undefined, timeoutMs); }

    watch(conditions, opts = {}) {
      const list = Array.isArray(conditions) ? conditions : [conditions];
      const extra = _normalizeTimeoutOpts(opts);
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

    space(opts = {}) { return _call(opts === undefined ? "space" : "space", typeof opts === "string" ? { action: opts } : (opts ?? {})); },
    split(opts = {}) { return _call("split", typeof opts === "string" ? { action: opts } : (opts ?? {})); },
    pins(opts = {}) { return _call("pins", typeof opts === "string" ? { action: opts } : (opts ?? {})); },
    history(opts = {}) { return _call("history", typeof opts === "string" ? { action: opts } : (opts ?? {})); },
    extensions(opts = {}) { return _call("extensions", typeof opts === "string" ? { action: opts } : (opts ?? {})); },
    downloads(opts = {}) { return _call("downloads", typeof opts === "string" ? { action: opts } : (opts ?? {})); },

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
