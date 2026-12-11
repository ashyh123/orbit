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

  function _call(method, args, own) {
    // The script's own frames, so a failure can name the line that called;
    // "orbit:sdk" marks a call the SDK makes on its own behalf.
    const site = own ? "orbit:sdk" : String(new Error().stack || "");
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

  // After a click, the next read of the page first lets the requests the
  // click started finish, so it reads the page's answer and not the one
  // before it. A wait or watch in between does its own waiting instead.
  async function _settle(page) {
    if (!page._unsettled) return;
    page._unsettled = false;
    try {
      await sleep(60);
      await _call("wait", { tab: page.id, for: "networkidle", timeout_ms: 3000 }, true);
    } catch (_) { /* a page that keeps polling is read as it is */ }
  }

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

  // A line copied from a snapshot, `textbox "Email"`, names a role and an
  // accessible name: it becomes the role locator for them.
  function _loc(value) {
    if (typeof value !== "string") return value;
    const v = value.trim();
    const m = v.match(/^-?\s*([a-z]+) "(.*)"(?:\s*\[[^\]]*\])?$/);
    if (m) return `role:${m[1]}[name=${JSON.stringify(m[2])}]`;
    // A bare css selector: #id, .class, [attr], tag[attr], tag.class, a > b.
    if (!_isLocator(v) && !_isRef(v) && /^([#.\[]|[a-z][\w-]*([#.\[:]|\s*[>+~]\s*))/i.test(v)) return "css:" + v;
    return value;
  }

  function _isRef(value) {
    return typeof value === "string" && /^@?(f\d+)?e\d+$/.test(value);
  }

  // Runs in the page (serialized by page.eval): finds each labelled field,
  // marks it with a data attribute, and answers with a css locator for it.
  function _resolveFormFields(arg) {
    const norm = (t) => String(t == null ? "" : t).replace(/\s+/g, " ").trim().replace(/[\s:*]+$/, "").toLowerCase();
    const visible = (el) => {
      if (!el.isConnected || !el.getClientRects().length) return false;
      const st = getComputedStyle(el);
      return st.visibility !== "hidden" && st.display !== "none";
    };
    const textOf = (node) => {
      if (!node) return "";
      const copy = node.cloneNode(true);
      copy.querySelectorAll("input, select, textarea, option, script, style").forEach((n) => n.remove());
      return copy.textContent;
    };
    const names = (el) => {
      const out = [];
      const add = (t, weight) => { const n = norm(t); if (n) out.push([n, weight]); };
      add(el.getAttribute("aria-label"), 3);
      const by = el.getAttribute("aria-labelledby");
      if (by) add(by.split(/\s+/).map((id) => textOf(document.getElementById(id))).join(" "), 3);
      for (const l of el.labels || []) add(textOf(l), 3);
      add(el.getAttribute("placeholder"), 2);
      add(el.getAttribute("name"), 2);
      add(el.id, 1);
      return out;
    };
    const score = (el, key) => {
      let best = 0;
      for (const [n, w] of names(el)) {
        if (n === key) best = Math.max(best, w * 10);
        else if (n.startsWith(key) || key.startsWith(n)) best = Math.max(best, w * 2);
        else if (n.includes(key)) best = Math.max(best, w);
      }
      return best;
    };
    const controls = Array.from(document.querySelectorAll(
      "input, select, textarea, [contenteditable=''], [contenteditable='true'], [role=textbox], [role=combobox]"
    )).filter((el) => !(el.tagName === "INPUT" && /^(hidden|submit|button|reset|image|file)$/i.test(el.type)));
    const truthy = (v) => v === true || /^(true|yes|on|1|checked)$/i.test(String(v));
    let n = 0;
    const mark = (el) => {
      const had = el.getAttribute("data-orbit-fill");
      const id = had && had.startsWith(arg.token) ? had : `${arg.token}-${n++}`;
      el.setAttribute("data-orbit-fill", id);
      return `css:[data-orbit-fill="${id}"]`;
    };
    // A hidden field sits in a hidden panel: find the visible tab, step or
    // summary that shows it (aria-controls, href, a shared data value, or the
    // panel's legend/heading in the tab's text).
    const revealer = (el) => {
      let panel = el;
      while (panel.parentElement && !visible(panel.parentElement)) panel = panel.parentElement;
      if (panel === el && !el.parentElement) return null;
      const host = panel.parentElement;
      if (!host) return null;
      if (panel.tagName === "DETAILS" || (host.tagName === "DETAILS" && !host.open)) {
        const d = panel.tagName === "DETAILS" ? panel : host;
        const sum = d.querySelector(":scope > summary");
        return sum && visible(sum) ? mark(sum) : null;
      }
      const dataVals = new Set(Object.values(panel.dataset || {}).map(norm).filter(Boolean));
      if (panel.id) dataVals.add(norm(panel.id));
      const heading = norm(textOf(panel.querySelector("legend, h1, h2, h3, h4, [role=heading]")) || panel.getAttribute("aria-label") || "");
      const cands = Array.from(document.querySelectorAll("[role=tab], button, a, [aria-controls], [data-tab], [data-step], [data-target]")).filter(visible);
      const hit = cands.find((c) => panel.id && (c.getAttribute("aria-controls") === panel.id || c.getAttribute("href") === "#" + panel.id))
        || cands.find((c) => Object.values(c.dataset || {}).some((v) => dataVals.has(norm(v).replace(/^#/, ""))))
        || (heading ? cands.find((c) => c.getAttribute("role") === "tab" && norm(textOf(c)).includes(heading)) : null)
        || (heading ? cands.find((c) => norm(textOf(c)).replace(/^\d+[.)]?\s*/, "") === heading) : null);
      return hit ? mark(hit) : null;
    };
    const fields = {};
    const missing = [];
    for (const [rawKey, value] of arg.fields) {
      const key = norm(rawKey);
      let best = null;
      let bestScore = 0;
      for (const el of controls) {
        const sc = score(el, key) + (visible(el) ? 0.5 : 0);
        if (sc > bestScore) { best = el; bestScore = sc; }
      }
      if (!best || bestScore < 1) {
        missing.push({ field: rawKey, why: "no field with this label" });
        continue;
      }
      let el = best;
      let kind = "text";
      if (el.tagName === "SELECT") {
        kind = "select";
      } else if (el.type === "radio") {
        const group = el.name ? controls.filter((c) => c.type === "radio" && c.name === el.name) : [el];
        const want = norm(value);
        const option = group.find((r) => norm(r.value) === want || names(r).some(([t]) => t === want));
        if (option) el = option;
        else if (!truthy(value)) {
          const offered = group.map((r) => names(r).find(([, w]) => w === 3)?.[0] || r.value).join(", ");
          missing.push({ field: rawKey, why: `no option "${value}" (options: ${offered})` });
          continue;
        }
        kind = el.checked ? "skip" : "click";
      } else if (el.type === "checkbox") {
        kind = el.checked === truthy(value) ? "skip" : "click";
      }
      let reveal = null;
      if (!visible(el)) {
        reveal = revealer(el);
        if (!reveal) {
          missing.push({ field: rawKey, why: "not visible: open the tab or section that shows it, then fill it" });
          continue;
        }
      }
      fields[rawKey] = { kind, locator: mark(el), ...(reveal ? { reveal } : {}) };
    }
    let submit = null;
    let submitReveal = null;
    if (arg.submit) {
      const want = norm(arg.submit);
      const all = Array.from(document.querySelectorAll(
        "button, input[type=submit], input[type=button], [role=button], a"
      ));
      const label = (b) => norm(b.getAttribute("aria-label") || b.textContent || b.value);
      const pick = (list) => list.find((b) => label(b) === want) || list.find((b) => label(b).includes(want));
      let hit = pick(all.filter(visible));
      if (!hit) {
        const hidden = pick(all.filter((b) => !visible(b)));
        const r = hidden ? revealer(hidden) : null;
        if (r) { hit = hidden; submitReveal = r; }
      }
      if (hit) submit = mark(hit);
    }
    return { fields, missing, submit, submitReveal };
  }

  // Runs in the page after a fill: what it shows as errors and status now.
  function _formFeedback(submitted) {
    document.querySelectorAll("[data-orbit-fill]").forEach((el) => el.removeAttribute("data-orbit-fill"));
    const visible = (el) => el.isConnected && el.getClientRects().length > 0 && getComputedStyle(el).visibility !== "hidden";
    const seen = new Set();
    const add = (list, t) => {
      t = String(t || "").replace(/\s+/g, " ").trim();
      if (t && !seen.has(t) && list.length < 8) { seen.add(t); list.push(t.slice(0, 300)); }
    };
    const errors = [];
    const status = [];
    document.querySelectorAll(
      "[role=alert], [aria-live=assertive], .error, .errors, .invalid-feedback, .field-error, .form-error, [data-error]"
    ).forEach((el) => { if (visible(el)) add(errors, el.innerText); });
    if (submitted) {
      document.querySelectorAll("input, select, textarea").forEach((el) => {
        if ((el.willValidate && !el.validity.valid) || el.getAttribute("aria-invalid") === "true") {
          const name = (el.labels && el.labels[0] && el.labels[0].innerText) || el.name || el.id || el.tagName.toLowerCase();
          add(errors, `${name.trim()}: ${el.validationMessage || "invalid"}`);
        }
      });
    }
    document.querySelectorAll("[role=status], [aria-live=polite]").forEach((el) => { if (visible(el)) add(status, el.innerText); });
    return { errors, status };
  }

  function _targetArg(key) {
    key = _loc(key);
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

  const _LOADING_LINE = /^\s*(…|\.{3}|loading(\s[^\n]{0,30})?(…|\.{3})?)\s*$/im;

  // A fetch reply also reads like the browser's Response: r.text(), r.json().
  // Orbit's one-line summary moves to r.summary.
  function _asResponse(res) {
    if (!res || typeof res !== "object" || res.body === undefined) return res;
    const body = res.body;
    if (typeof res.text === "string") res.summary = res.text;
    const str = typeof body === "string" ? body : JSON.stringify(body);
    // r.text() as in a browser, yet r.text.split(...) or `${r.text}` still
    // reads the body, for code that takes it for a string.
    res.text = new Proxy(async () => str, {
      get(fn, key) {
        if (key === Symbol.toPrimitive) return () => str;
        if (key === "length") return str.length;
        if (typeof key === "string" && /^\d+$/.test(key)) return str[key];
        if (key in fn && key !== "toString" && key !== "valueOf") return fn[key];
        const v = str[key];
        return typeof v === "function" ? v.bind(str) : v;
      },
    });
    res.json = async () => (typeof body === "string" ? JSON.parse(body) : body);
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
      if (this._unsettled) await _settle(this);
      const res = await _call("snapshot", { tab: this.id, ...opts });
      const text = (res && res.text !== undefined) ? _absorbHeader(this, res.text) : String(res);
      // Nothing to act on: answer with what the page says, saving a read().
      if (/\(Nothing on this page can be clicked or typed in\. /.test(text)) {
        return (await this.read()) + "\n\n(Nothing on this page can be clicked or typed in; this is its text.)";
      }
      return text;
    }

    diff(opts = {}) {
      return this.snapshot({ ...opts, diff: true });
    }

    async read() {
      if (this._unsettled) await _settle(this);
      const res = await _call("read", { tab: this.id });
      const text = (res && res.text !== undefined) ? _absorbHeader(this, res.text) : String(res);
      // A page still filling in ("Loading…", a lone "…") is read again once
      // the placeholder is gone, instead of answering with it.
      if (!_LOADING_LINE.test(text)) return text;
      try {
        await this.waitForFunction(
          "(src) => !new RegExp(src, 'im').test(document.body ? document.body.innerText : '')",
          _LOADING_LINE.source,
          2500,
        );
      } catch (_) { return text; }
      const again = await _call("read", { tab: this.id });
      return (again && again.text !== undefined) ? _absorbHeader(this, again.text) : String(again);
    }

    async click(target, opts = {}) {
      target = _loc(target);
      const { settle, ...rest } = opts || {};
      const res = _isLocator(target)
        ? await _call("click", { tab: this.id, ...rest, locator: target })
        : await _call("click", { tab: this.id, ...rest, ref: _normRef(target) });
      if (settle !== false && rest.mode !== "fast") this._unsettled = true;
      return res;
    }

    type(target, text, opts = {}) {
      if (text === undefined) {
        return _call("type", { tab: this.id, text: String(target) });
      }
      target = _loc(target);
      if (_isLocator(target)) {
        return _call("type", { tab: this.id, ...opts, locator: target, text: String(text) });
      }
      return _call("type", { tab: this.id, ...opts, ref: _normRef(target), text: String(text) });
    }

    // fill(fields, opts): one call for a whole form. A key is a ref, a locator,
    // or else a label (aria-label, <label>, placeholder or name), resolved in
    // the page; radios and checkboxes are clicked, <select>s chosen. With
    // `submit`, it waits for the page to settle and answers with the errors
    // and status messages it shows, so the agent needs no look of its own.
    async fill(targetOrFields, textOrOpts, opts = {}) {
      if (typeof targetOrFields !== "object" || targetOrFields === null || Array.isArray(targetOrFields)) {
        return this.type(targetOrFields, textOrOpts, { clear: true, ...opts });
      }
      const callOpts = textOrOpts ?? {};
      const entries = Object.entries(targetOrFields);
      const byLabel = (key) => !_isRef(_loc(key)) && !_isLocator(_loc(key));
      const submitByLabel = callOpts.submit !== undefined && callOpts.submit !== null && byLabel(String(callOpts.submit));
      const labelled = entries.filter(([key]) => byLabel(key));
      let found = {};
      let notFilled = [];
      let submitTarget = callOpts.submit;
      let submitReveal = null;
      if (labelled.length || submitByLabel) {
        const token = "f" + Date.now().toString(36);
        const res = await this.eval(_resolveFormFields, {
          fields: labelled,
          submit: submitByLabel ? String(callOpts.submit) : null,
          token,
        });
        found = (res && res.fields) || {};
        notFilled = (res && res.missing) || [];
        if (submitByLabel) {
          if (res && res.submit) {
          submitTarget = res.submit;
          submitReveal = res.submitReveal || null;
        }
          else notFilled.push({ field: String(callOpts.submit), why: "no button with this text" });
        }
      }
      const mode = callOpts.mode ? { mode: callOpts.mode } : {};
      const steps = [];
      const filled = [];
      // Fields already showing first, then each hidden panel's fields after a
      // click on the tab that shows it.
      const panelOrder = [];
      for (const [key] of entries) {
        const r = byLabel(key) && found[key] && found[key].reveal;
        if (r && !panelOrder.includes(r)) panelOrder.push(r);
      }
      const rank = ([key]) => {
        const r = byLabel(key) && found[key] && found[key].reveal;
        return r ? 1 + panelOrder.indexOf(r) : 0;
      };
      const ordered = entries.map((e, i) => [e, i]).sort((a, b) => rank(a[0]) - rank(b[0]) || a[1] - b[1]).map(([e]) => e);
      let shown = null;
      const reveal = (r) => {
        if (r && r !== shown) {
          steps.push({ tool: "click", args: { tab: this.id, locator: r, ...mode } });
          shown = r;
        }
      };
      for (const [key, val] of ordered) {
        if (byLabel(key)) {
          const hit = found[key];
          if (!hit) continue;
          filled.push(key);
          if (hit.kind === "skip") continue;
          reveal(hit.reveal);
          const target = { locator: hit.locator };
          if (hit.kind === "select") {
            steps.push({ tool: "select", args: { tab: this.id, ...target, values: (Array.isArray(val) ? val : [val]).map(String) } });
          } else if (hit.kind === "click") {
            steps.push({ tool: "click", args: { tab: this.id, ...target, ...mode } });
          } else {
            steps.push({ tool: "type", args: { tab: this.id, ...target, text: String(val), clear: true, ...mode } });
          }
        } else if (Array.isArray(val)) {
          filled.push(key);
          steps.push({ tool: "select", args: { tab: this.id, ..._targetArg(key), values: val.map(String) } });
        } else {
          filled.push(key);
          steps.push({ tool: "type", args: { tab: this.id, ..._targetArg(key), text: String(val), clear: true, ...mode } });
        }
      }
      const keyOrder = entries.map(([key]) => key);
      filled.sort((x, y) => keyOrder.indexOf(x) - keyOrder.indexOf(y));
      // Submitting with a field left out only earns a validation error.
      const submit = submitTarget !== undefined && submitTarget !== null && notFilled.length === 0;
      if (submit) {
        reveal(submitReveal);
        steps.push({
          tool: "click",
          args: {
            tab: this.id,
            ...(typeof submitTarget === "string" && !byLabel(submitTarget) ? _targetArg(submitTarget) : { locator: String(submitTarget) }),
            ...(callOpts.submitMode || callOpts.mode ? { mode: callOpts.submitMode ?? callOpts.mode } : {}),
          },
        });
      }
      let res = { ok: true, text: "" };
      if (steps.length) {
        res = await _call("batch", {
          steps,
          ...(callOpts.stop_on_error !== undefined ? { stop_on_error: callOpts.stop_on_error } : {}),
          ...(callOpts.then_snapshot !== undefined ? { then_snapshot: callOpts.then_snapshot } : {}),
          ...mode,
        });
      }
      if (!res || typeof res !== "object") res = { value: res };
      res.filled = filled;
      res.submitted = submit;
      if (notFilled.length) res.not_filled = notFilled;
      if (submit || labelled.length || submitByLabel) {
        if (submit) {
          try { await this.waitForNetworkIdle(3000); } catch (_) { /* a page that keeps polling still answers below */ }
        }
        const feedback = await this.eval(_formFeedback, submit);
        if (feedback && feedback.errors && feedback.errors.length) res.errors = feedback.errors;
        if (feedback && feedback.status && feedback.status.length) res.status = feedback.status;
      }
      // Each step's own reply is noise once every step worked.
      const failed = Array.isArray(res.steps) && res.steps.some((st) => st && st.ok === false);
      let detail = "";
      if (failed) {
        detail = res.text || "";
      } else {
        delete res.steps;
        if (typeof res.snapshot === "string") detail = res.snapshot;
      }
      const lines = [`Filled ${filled.length ? filled.join(", ") : "nothing"}.`];
      for (const miss of notFilled) lines.push(`Not filled: ${miss.field} (${miss.why}).`);
      if (submitTarget !== undefined && submitTarget !== null) {
        lines.push(submit ? "Submitted." : "Did not submit, because of the fields above.");
      }
      for (const err of res.errors || []) lines.push(`Page error: ${err}`);
      for (const msg of res.status || []) lines.push(`Page status: ${msg}`);
      res.text = lines.join("\n") + (detail ? "\n\n" + detail : "");
      return res;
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
      target = _loc(target);
      const list = Array.isArray(values) ? values.map(String) : [String(values)];
      if (_isLocator(target)) {
        return _call("select", { tab: this.id, ...opts, locator: target, values: list });
      }
      return _call("select", { tab: this.id, ...opts, ref: _normRef(target), values: list });
    }

    hover(target, opts = {}) {
      target = _loc(target);
      if (_isLocator(target)) {
        return _call("hover", { tab: this.id, ...opts, locator: target });
      }
      return _call("hover", { tab: this.id, ...opts, ref: _normRef(target) });
    }

    // Playwright-style handles: page.locator("#q"), getByRole("button", { name: "Go" }),
    // getByLabel("Email"), getByText("Sign in"). A bare selector is css.
    locator(expr, opts = {}) {
      return new Locator(this, _locExpr(expr), opts);
    }
    getByRole(role, opts = {}) {
      const name = opts && opts.name !== undefined ? `[name=${JSON.stringify(String(opts.name))}]` : "";
      return new Locator(this, `role:${String(role).toLowerCase()}${name}`);
    }
    getByLabel(label) { return new Locator(this, `label=${label}`); }
    getByPlaceholder(text) { return new Locator(this, `label=${text}`); }
    getByText(text, opts = {}) {
      return new Locator(this, `text=${opts && opts.exact ? JSON.stringify(String(text)) : text}`);
    }
    getByTestId(id) { return new Locator(this, `css:[data-testid=${JSON.stringify(String(id))}]`); }
    check(t, o) { return this.locator(t).check(o); }
    uncheck(t, o) { return this.locator(t).uncheck(o); }
    selectOption(t, values, o) { return this.select(t, values, o); }
    textContent(t) { return this.locator(t).textContent(); }
    innerText(t) { return this.locator(t).innerText(); }
    inputValue(t) { return this.locator(t).inputValue(); }
    getAttribute(t, name) { return this.locator(t).getAttribute(name); }
    isVisible(t) { return this.locator(t).isVisible(); }
    content() { return this.eval(() => document.documentElement.outerHTML); }
    waitForLoadState(_state, opts) { return this.waitForLoad(opts && (opts.timeout ?? opts.timeoutMs)); }
    waitForURL(value, opts) { return this.waitForUrl(value instanceof RegExp ? value.source : value, typeof opts === "number" ? opts : opts && (opts.timeout ?? opts.timeoutMs)); }
    waitForTimeout(ms) { return sleep(ms); }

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
      this._unsettled = false;
      return _call("wait", { tab: this.id, ..._normalizeTimeoutOpts(opts) });
    }

    waitForText(value, timeoutMs) { return _waitKind(this, "text", value, timeoutMs); }
    waitForSelector(selector, opts) {
      this._unsettled = false;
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
      this._unsettled = false;
      const list = Array.isArray(conditions) ? conditions : [conditions];
      const extra = _normalizeTimeoutOpts(opts);
      return _call("wait", { tab: this.id, for: "watch", conditions: list, ...extra });
    }

    evaluate(fnOrExpr, arg, timeoutMs) {
      return this.eval(fnOrExpr, arg, timeoutMs);
    }

    async eval(fnOrExpr, arg, timeoutMs) {
      if (this._unsettled) await _settle(this);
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

    async fetch(url, opts = {}) {
      return _asResponse(await _call("fetch", { tab: this.id, url: String(url), ...opts }));
    }

    async fetchAll(requests, opts = {}) {
      const list = Array.isArray(requests) ? requests : [requests];
      const res = await _call("fetch", { tab: this.id, requests: list, ...opts });
      if (Array.isArray(res)) return res.map(_asResponse);
      if (res && Array.isArray(res.results)) res.results = res.results.map(_asResponse);
      return res;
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

  // A bare selector is css; a snapshot line or role=… becomes a role locator.
  function _locExpr(expr) {
    let e = _loc(String(expr).trim());
    if (e.startsWith("role=")) e = "role:" + e.slice(5);
    if (_isLocator(e) || e.startsWith("label=") || _isRef(e)) return e;
    return "css:" + e;
  }

  // Runs in the page: the elements a locator names (css, text=, role:, href:).
  function _locQuery(arg) {
    const collapse = (t) => String(t == null ? "" : t).replace(/\s+/g, " ").trim();
    const low = (t) => collapse(t).toLowerCase();
    const visible = (el) => el.isConnected && el.getClientRects().length > 0 && getComputedStyle(el).visibility !== "hidden";
    const implicit = {
      button: "button, input[type=button], input[type=submit], input[type=reset]",
      link: "a[href]",
      textbox: "input:not([type]), input[type=text], input[type=email], input[type=search], input[type=tel], input[type=url], input[type=password], input[type=number], textarea, [contenteditable=true]",
      checkbox: "input[type=checkbox]", radio: "input[type=radio]", combobox: "select",
      heading: "h1, h2, h3, h4, h5, h6", listitem: "li", row: "tr", cell: "td", img: "img", option: "option",
    };
    const accName = (el) => collapse(el.getAttribute("aria-label")
      || (el.labels && el.labels[0] && el.labels[0].textContent)
      || el.getAttribute("alt") || el.getAttribute("title") || el.textContent || el.value || el.getAttribute("placeholder"));
    const e = arg.expr;
    let list = [];
    if (e.startsWith("css:")) {
      list = Array.from(document.querySelectorAll(e.slice(4)));
    } else if (e.startsWith("text=")) {
      let t = e.slice(5);
      const q = t.match(/^"(.*)"$/);
      if (q) t = q[1];
      const want = low(t);
      const hit = (el) => (q ? low(el.textContent) === want : low(el.textContent).includes(want));
      list = Array.from(document.body.querySelectorAll("*")).filter((el) =>
        !/^(SCRIPT|STYLE|HEAD|TITLE)$/.test(el.tagName) && hit(el) && !Array.from(el.children).some(hit));
    } else if (e.startsWith("role:")) {
      const m = e.slice(5).match(/^([a-z]+)(?:\[name=(["']?)(.*)\2\])?$/);
      if (m) {
        const sel = (implicit[m[1]] ? implicit[m[1]] + ", " : "") + `[role=${m[1]}]`;
        list = Array.from(new Set(document.querySelectorAll(sel)));
        if (m[3] !== undefined) list = list.filter((el) => low(accName(el)) === low(m[3]));
      }
    } else if (e.startsWith("href:")) {
      const want = e.slice(5).toLowerCase();
      list = Array.from(document.querySelectorAll("a[href]")).filter((a) => a.getAttribute("href").toLowerCase().includes(want));
    }
    if (arg.what === "count") return list.length;
    if (arg.what === "visibleCount") return list.filter(visible).length;
    if (arg.what === "allTextContents") return list.map((el) => el.textContent);
    if (arg.what === "allInnerTexts") return list.map((el) => el.innerText);
    const i = arg.nth == null ? 0 : arg.nth < 0 ? list.length + arg.nth : arg.nth;
    const el = list[i];
    if (arg.what === "isVisible") return !!el && visible(el);
    if (!el) return null;
    switch (arg.what) {
      case "textContent": return el.textContent;
      case "innerText": return el.innerText;
      case "inputValue": return el.value;
      case "getAttribute": return el.getAttribute(arg.attr);
      case "isChecked": return !!el.checked || el.getAttribute("aria-checked") === "true";
      case "isEnabled": return !el.disabled;
      default: return null;
    }
  }

  class Locator {
    constructor(page, expr, opts = {}, nth) {
      this.page = page;
      this.expr = expr;
      this.opts = opts && typeof opts === "object" ? { ...opts } : {};
      this.index = nth;
    }
    // What the click/type tools take: a label is found (and marked) in the page first.
    async _target() {
      if (this.expr.startsWith("label=")) {
        const label = this.expr.slice(6);
        const res = await this.page.eval(_resolveFormFields, {
          fields: [[label, true]], submit: null, token: "l" + Date.now().toString(36),
        });
        const hit = res && res.fields && res.fields[label];
        if (!hit) throw new Error(`No field labelled "${label}"`);
        return { locator: hit.locator };
      }
      if (_isRef(this.expr)) return { ref: _normRef(this.expr) };
      return { locator: this.expr, ...(this.index !== undefined ? { nth: this.index } : {}) };
    }
    async _act(tool, extra = {}, callOpts = {}) {
      return _call(tool, { tab: this.page.id, ...this.opts, ...callOpts, ...(await this._target()), ...extra });
    }
    async _read(what, attr) {
      const t = await this._target();
      const expr = t.ref ? null : t.locator;
      if (!expr) throw new Error("A ref cannot be read this way; use page.eval");
      return this.page.eval(_locQuery, { expr, what, attr, nth: this.index });
    }
    locator(sub) {
      const inner = _locExpr(sub);
      if (this.expr.startsWith("css:") && inner.startsWith("css:")) return new Locator(this.page, `${this.expr} ${inner.slice(4)}`, this.opts);
      return new Locator(this.page, inner, this.opts);
    }
    nth(i) { return new Locator(this.page, this.expr, this.opts, i); }
    first() { return this.nth(0); }
    last() { return this.nth(-1); }
    async click(o = {}) {
      const { settle, ...rest } = o || {};
      const res = await this._act("click", {}, rest);
      if (settle !== false && rest.mode !== "fast") this.page._unsettled = true;
      return res;
    }
    fill(text, o) { return this._act("type", { text: String(text), clear: true }, o); }
    type(text, o) { return this._act("type", { text: String(text) }, o); }
    pressSequentially(text, o) { return this.type(text, o); }
    async press(key, o) { await this.click(o); return this.page.press(key); }
    select(values, o) { return this._act("select", { values: (Array.isArray(values) ? values : [values]).map(String) }, o); }
    selectOption(values, o) { return this.select(values, o); }
    hover(o) { return this._act("hover", {}, o); }
    async check(o) { if (!(await this.isChecked())) return this.click(o); return { ok: true, text: "Already checked." }; }
    async uncheck(o) { if (await this.isChecked()) return this.click(o); return { ok: true, text: "Already unchecked." }; }
    count() { return this._read("count"); }
    textContent() { return this._read("textContent"); }
    innerText() { return this._read("innerText"); }
    inputValue() { return this._read("inputValue"); }
    getAttribute(name) { return this._read("getAttribute", name); }
    isVisible() { return this._read("isVisible"); }
    isChecked() { return this._read("isChecked"); }
    isEnabled() { return this._read("isEnabled"); }
    allTextContents() { return this._read("allTextContents"); }
    allInnerTexts() { return this._read("allInnerTexts"); }
    async all() {
      const n = await this.count();
      return Array.from({ length: n }, (_, i) => this.nth(i));
    }
    async waitFor(o = {}) {
      const hidden = o.state === "hidden" || o.state === "detached";
      const t = await this._target();
      if (t.ref) return { ok: true };
      if (t.locator.startsWith("css:")) return this.page.waitForSelector(t.locator.slice(4), { ...this.opts, ...o });
      const probe = `(a) => (${_locQuery.toString()})(a) ${hidden ? "=== 0" : "> 0"}`;
      return this.page.waitForFunction(probe, { expr: t.locator, what: "visibleCount" }, o.timeout ?? o.timeoutMs ?? o.timeout_ms);
    }
  }
  globalThis.Locator = Locator;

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

    pages() {
      return this.tabs();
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
