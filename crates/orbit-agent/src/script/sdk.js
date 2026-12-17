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

  // A timeout as a number or as Playwright passes it: { timeout } (or
  // { timeoutMs }, { timeout_ms }).
  function _ms(t) {
    if (t && typeof t === "object") t = t.timeout ?? t.timeoutMs ?? t.timeout_ms;
    return t === undefined || t === null ? undefined : Number(t);
  }

  function _waitKind(page, kind, value, timeoutMs) {
    const p = { for: kind };
    if (value !== undefined) p.value = String(value);
    timeoutMs = _ms(timeoutMs);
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
    // Each script ends its own timers and calls. A later script in the
    // same session can still read after a click, but must start a fresh wait.
    if (_actions) {
      for (const action of _actions.values()) action.wait = null;
    }
  };

  function _normalizeTimeoutOpts(opts) {
    if (typeof opts === "number") return { timeout_ms: opts };
    if (!opts || typeof opts !== "object") return {};
    const out = { ...opts };
    const ms = _ms(out);
    delete out.timeout;
    delete out.timeoutMs;
    if (ms !== undefined) out.timeout_ms = ms;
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

  // setTimeout / clearTimeout, as page code has them: scripts copied from a
  // browser reach for `new Promise(r => setTimeout(r, 500))`.
  globalThis.setTimeout = function (fn, ms, ...args) {
    const id = _nextId++;
    _pending.set(id, {
      resolve: () => { if (typeof fn === "function") fn(...args); },
      reject: () => {},
    });
    __orbit_sleep(id, Math.max(0, Number(ms) || 0));
    return id;
  };
  globalThis.clearTimeout = function (id) {
    _pending.delete(id);
  };

  // All Page handles for a tab share the latest click. Each click gets a
  // fresh record so an older wait can only retire its own action.
  let _actions;

  async function _click(page, target, opts) {
    const { settle, changes, ...rest } = opts || {};
    let before = null;
    if (changes === true) {
      before = page._lastState || await page.eval(_capturePageState);
    }
    const res = await _call("click", { tab: page.id, ...rest, ...target });
    await _answerDialog(page, res);
    page._actionEpoch = (page._actionEpoch || 0) + 1;
    if (settle !== false && rest.mode !== "fast" && !(res && res.receipt && res.receipt.dialog && !(res.dialog && res.dialog.answered))) {
      _actions ??= new Map();
      _actions.set(page.id, { wait: null });
    }
    if (changes === true && res && typeof res === "object" && !(res.receipt && res.receipt.dialog && !(res.dialog && res.dialog.answered))) {
      const wait = _settle(page.id);
      if (wait) await wait;
      const after = await page.eval(_capturePageState);
      page._lastState = after;
      res.changes = _diffPageState(before, after);
    }
    return res;
  }

  function _shareWait(tab, wait) {
    const action = _actions?.get(tab);
    if (!action || action.wait) return wait;
    action.wait = wait.finally(() => {
      if (_actions?.get(tab) === action) _actions.delete(tab);
    });
    return action.wait;
  }

  async function _networkIdle(tab) {
    try {
      await sleep(60);
      if (_actions?.has(tab)) await _call("wait", { tab, for: "networkidle", timeout_ms: 3000 }, true);
    } catch (_) { /* a page that keeps polling is read as it is */ }
  }

  function _settle(tab) {
    const action = _actions?.get(tab);
    if (action) return action.wait ?? _shareWait(tab, _networkIdle(tab));
  }

  async function _navigate(page, params) {
    const res = await _call("navigate", { tab: page.id, ...params });
    _actions?.delete(page.id);
    page._lastState = null;
    return _absorbMeta(page, res);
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

  function _parseTextFilter(value) {
    if (typeof value !== "string") return null;
    const s = value.trim();
    const hm = s.match(/^(.*?):has-text\(\s*(["'])([\s\S]*)\2\s*\)$/);
    if (hm) return { base: hm[1].trim() || "*", text: hm[3] };
    const pm = s.match(/^(.*?)\s*>>\s*text=(.+)$/);
    if (pm) {
      let text = pm[2].trim();
      const qm = text.match(/^(["'])([\s\S]*)\1$/);
      if (qm) text = qm[2];
      return { base: pm[1].trim() || "*", text };
    }
    return null;
  }

  // A line copied from a snapshot, `textbox "Email"` or `button 'Next month'`,
  // names a role and an accessible name: it becomes the role locator for them.
  // Single-quoted matching is restricted to valid ARIA role tokens so normal
  // UI text with apostrophes ("Don't save", "User's guide") is not misclassified.
  function _loc(value) {
    if (typeof value !== "string") return value;
    const v = value.trim();
    const tf = _parseTextFilter(v);
    if (tf) {
      if (tf.base === "button") return `role:button[name=${JSON.stringify(tf.text)}]`;
      if (tf.base === "a") return `role:link[name=${JSON.stringify(tf.text)}]`;
      return "css:" + v;
    }
    const m = v.match(/^-?\s*([a-z]+) "(.*)"(?:\s*\[[^\]]*\])?$/)
      || v.match(/^-?\s*(button|link|textbox|checkbox|radio|combobox|listbox|option|tab|menuitem|switch|heading|img|row|cell|gridcell|searchbox|spinbutton|slider|dialog|alert|treeitem|menuitemcheckbox|menuitemradio) '(.*)'(?:\s*\[[^\]]*\])?$/);
    if (m) return `role:${m[1]}[name=${JSON.stringify(m[2])}]`;
    // A bare css selector: #id, .class, [attr], tag[attr], tag.class, tag:pseudo, a > b.
    if (!_isLocator(v) && !_isRef(v) && /^([#.\[]|[a-z][\w-]*([#.][a-z_-]|#[0-9]|\[|:[a-z:-]|\s*[>+~]\s*\S))/i.test(v)) return "css:" + v;
    return value;
  }

  // What to click or hover: as _loc, and anything that is still not a ref
  // or locator is the text it shows ("T-4821", "Next ›").
  function _pointLoc(value) {
    const t = _loc(value);
    if (typeof t !== "string" || _isLocator(t) || _isRef(t) || t.startsWith("label=")) return t;
    return t.trim() ? "text=" + t.trim() : t;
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
    // A button that opens a list of options: a custom dropdown.
    const popup = (el) => !/^(INPUT|TEXTAREA|SELECT)$/i.test(el.tagName) && /^(listbox|true)$/i.test(el.getAttribute("aria-haspopup") || "");
    const ownNames = (el) => {
      const out = [];
      const add = (t, weight) => { const n = norm(t); if (n) out.push([n, weight]); };
      add(el.getAttribute("aria-label"), 3);
      const by = el.getAttribute("aria-labelledby");
      if (by) add(by.split(/\s+/).map((id) => textOf(document.getElementById(id))).join(" "), 3);
      for (const l of el.labels || []) add(textOf(l), 3);
      if (!(el.labels && el.labels.length)) {
        const lbl = el.closest && el.closest("label");
        if (lbl) add(textOf(lbl), 3);
      }
      const role = el.getAttribute && el.getAttribute("role");
      if (role === "switch" || role === "checkbox" || role === "radio" || role === "combobox" || popup(el)) add(textOf(el), 2);
      add(el.getAttribute("placeholder"), 2);
      add(el.getAttribute("name"), 2);
      add(el.id, 1);
      return out;
    };
    const radioGroupOf = (el) => (el.closest && el.closest("[role=radiogroup]")) || null;
    const radioGroupLabel = (rg) => {
      if (!rg) return "";
      const own = rg.getAttribute("aria-label");
      if (own) return own;
      const by = rg.getAttribute("aria-labelledby");
      if (by) return by.split(/\s+/).map((id) => textOf(document.getElementById(id))).join(" ");
      const head = rg.querySelector && rg.querySelector("legend, h1, h2, h3, h4, [role=heading]");
      return head ? textOf(head) : "";
    };
    const names = (el) => {
      const out = ownNames(el);
      if (el.getAttribute && el.getAttribute("role") === "radio") {
        const gl = norm(radioGroupLabel(radioGroupOf(el)));
        if (gl) out.push([gl, 3]);
      }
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
      "input, select, textarea, [contenteditable=''], [contenteditable='true'], [role=textbox], [role=combobox], [role=switch], [role=checkbox], [role=radio], [aria-haspopup]"
    )).filter((el) => !(el.tagName === "INPUT" && /^(hidden|submit|button|reset|image|file)$/i.test(el.type)))
      .filter((el) => !el.hasAttribute("aria-haspopup") || /^(INPUT|TEXTAREA|SELECT)$/i.test(el.tagName) || popup(el));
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
      const key = norm(String(rawKey).replace(/^label=/i, ""));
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
      let isAriaRadio = false;
      if (el.tagName === "SELECT") {
        kind = "select";
      } else if (/^(INPUT|TEXTAREA)$/i.test(el.tagName) && (
        el.getAttribute("role") === "combobox"
        || el.hasAttribute("aria-autocomplete")
        || el.getAttribute("aria-haspopup") === "listbox"
        || (el.getAttribute("aria-controls") && document.getElementById(el.getAttribute("aria-controls"))?.getAttribute("role") === "listbox")
      )) {
        kind = "autocomplete";
      } else if ((el.getAttribute("role") === "combobox" || popup(el)) && !/^(SELECT|INPUT|TEXTAREA)$/i.test(el.tagName)) {
        kind = "combobox";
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
      } else if (el.getAttribute && el.getAttribute("role") === "radio") {
        isAriaRadio = true;
        const rg = radioGroupOf(el);
        const group = rg ? controls.filter((c) => c.getAttribute && c.getAttribute("role") === "radio" && radioGroupOf(c) === rg) : [el];
        const want = norm(value);
        const option = group.find((r) => norm(r.getAttribute("value") || r.value || "") === want || ownNames(r).some(([t]) => t === want));
        if (option) el = option;
        else if (!truthy(value)) {
          const offered = group.map((r) => ownNames(r).find(([, w]) => w >= 2)?.[0] || r.getAttribute("value") || r.value || "").filter(Boolean).join(", ");
          missing.push({ field: rawKey, why: `no option "${value}" (options: ${offered})` });
          continue;
        }
        kind = el.getAttribute("aria-checked") === "true" ? "skip" : "click";
      } else if (el.type === "checkbox") {
        kind = el.checked === truthy(value) ? "skip" : "click";
      } else if (el.getAttribute("role") === "switch" || el.getAttribute("role") === "checkbox") {
        const checked = el.getAttribute("aria-checked") === "true";
        kind = checked === truthy(value) ? "skip" : "click";
      }
      let reveal = null;
      if (!visible(el)) {
        reveal = revealer(el);
        if (!reveal) {
          missing.push({ field: rawKey, why: "not visible: open the tab or section that shows it, then fill it" });
          continue;
        }
      }
      fields[rawKey] = { kind, locator: mark(el), ...(reveal ? { reveal } : {}), ...(isAriaRadio ? { ariaRadio: true } : {}) };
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
    const messages = Array.from(document.querySelectorAll("[role=status], [role=alert], [aria-live]"))
      .map((el) => el.isConnected && el.getClientRects().length ? el.innerText.trim() : "").join("\n");
    return { fields, missing, submit, submitReveal, messages };
  }

  // Runs in the page: the form fields as p.fill names them, with what each
  // holds and offers, so one fill call can set them all. Null for a page
  // with no form worth listing.
  function _formInventory() {
    const clean = (t) => String(t == null ? "" : t).replace(/\s+/g, " ").trim();
    const visible = (el) => {
      if (!el.isConnected || !el.getClientRects().length) return false;
      const st = getComputedStyle(el);
      return st.visibility !== "hidden" && st.display !== "none";
    };
    const textOf = (node) => {
      if (!node) return "";
      const copy = node.cloneNode(true);
      copy.querySelectorAll("input, select, textarea, option, [role=option], [role=listbox], script, style").forEach((n) => n.remove());
      return clean(copy.textContent);
    };
    const native = (el) => /^(INPUT|TEXTAREA|SELECT)$/i.test(el.tagName);
    const popup = (el) => !native(el) && /^(listbox|true)$/i.test(el.getAttribute("aria-haspopup") || "");
    const label = (el) => {
      const own = el.getAttribute("aria-label");
      if (own) return clean(own);
      for (const l of el.labels || []) { const t = textOf(l); if (t) return t; }
      const wrap = el.closest && el.closest("label");
      if (wrap && !(el.labels && el.labels.length)) { const t = textOf(wrap); if (t) return t; }
      const by = (el.getAttribute("aria-labelledby") || "").split(/\s+/).filter((id) => id && id !== el.id);
      const t = by.map((id) => textOf(document.getElementById(id))).join(" ");
      if (clean(t)) return clean(t);
      if (el.type === "radio" || el.type === "checkbox") {
        const fs = el.closest && el.closest("fieldset");
        const lg = fs && fs.querySelector("legend");
        if (lg) return textOf(lg);
      }
      return clean(el.getAttribute("placeholder") || el.getAttribute("name") || "");
    };
    const optionsOf = (el) => {
      const ids = ["aria-controls", "aria-owns"].flatMap((a) => (el.getAttribute(a) || "").split(/\s+/).filter(Boolean));
      let boxes = ids.map((id) => document.getElementById(id)).filter(Boolean);
      if (!boxes.length && el.parentElement) boxes = Array.from(el.parentElement.querySelectorAll("[role=listbox]"));
      return boxes.flatMap((b) => Array.from(b.querySelectorAll("[role=option]"))).map((o) => clean(o.textContent)).filter(Boolean);
    };
    // A field in a hidden tab, step or <details>: fill opens it, so it is
    // listed with where it lives. One hidden for no such reason is left out.
    const panelOf = (el) => {
      for (let n = el.parentElement; n && n !== document.body; n = n.parentElement) {
        if (visible(n)) return null;
        const head = n.matches("details") ? n.querySelector(":scope > summary")
          : n.querySelector(":scope > legend, :scope > h1, :scope > h2, :scope > h3, :scope > h4");
        const name = clean((head && head.textContent) || n.getAttribute("aria-label") || "");
        if (name && (n.matches("fieldset, details, section, [role=tabpanel], form > div") || Object.keys(n.dataset || {}).length)) return name;
      }
      return null;
    };
    const short = (list) => {
      const uniq = Array.from(new Set(list));
      return uniq.slice(0, 10).map((o) => JSON.stringify(o)).join(", ") + (uniq.length > 10 ? `, +${uniq.length - 10} more` : "");
    };
    const all = Array.from(document.querySelectorAll(
      "input, select, textarea, [role=textbox], [role=combobox], [role=switch], [role=checkbox], [role=radio], [aria-haspopup]"
    )).filter((el) => !el.disabled && el.closest("[aria-hidden=true], template") === null
      && !(el.tagName === "INPUT" && /^(hidden|submit|button|reset|image|file)$/i.test(el.type))
      && (!el.hasAttribute("aria-haspopup") || native(el) || popup(el)));
    const where = new Map();
    const shown = all.filter((el) => {
      if (visible(el)) return true;
      const panel = panelOf(el);
      if (panel) where.set(el, panel);
      return Boolean(panel);
    });
    const fields = [];
    const radios = new Set();
    const ariaRadios = new Set();
    let custom = 0;
    for (const el of shown) {
      const at = where.has(el) ? ` [in "${where.get(el)}", which fill opens]` : "";
      const before = fields.length;
      const invMsg = (node) => {
        const ariaInv = node.getAttribute && node.getAttribute("aria-invalid") === "true";
        const htmlInv = Boolean(node.willValidate && node.validity && !node.validity.valid);
        if (!ariaInv && !htmlInv) return "";
        return clean(node.validationMessage) || "invalid";
      };
      const invSuffix = (node) => {
        const msg = invMsg(node);
        if (!msg) return "";
        return msg === "invalid" ? ", invalid" : `, invalid (${msg})`;
      };
      const hintOf = (node, fieldName) => {
        const parts = [];
        const ph = clean(node.getAttribute("placeholder") || "");
        if (ph && ph.toLowerCase() !== fieldName.toLowerCase() && ph.length <= 32) {
          parts.push(`e.g. ${JSON.stringify(ph)}`);
        }
        const pat = clean(node.getAttribute("pattern") || "");
        if (pat && pat.length <= 32) {
          parts.push(`pattern ${pat}`);
        }
        return parts.length ? ` (${parts.join(", ")})` : "";
      };
      if (el.type === "radio") {
        if (radios.has(el.name)) continue;
        radios.add(el.name);
        const group = shown.filter((r) => r.type === "radio" && r.name === el.name);
        const on = group.find((r) => r.checked);
        const opt = (r) => (r.labels && r.labels[0] ? textOf(r.labels[0]) : "") || r.value;
        // fill finds a radio group by its name or an option's label.
        const name = el.name || label(el);
        if (!name) continue;
        fields.push(`"${name}" radio: ${on ? JSON.stringify(opt(on)) : "none"} (options: ${short(group.map(opt))})${invSuffix(el)}${at}`);
        continue;
      }
      if (el.getAttribute && el.getAttribute("role") === "radio") {
        custom++;
        const grpOf = (r) => (r.closest && (r.closest("[role=radiogroup]") || r.closest("fieldset"))) || null;
        const rg = grpOf(el);
        if (rg) {
          if (ariaRadios.has(rg)) continue;
          ariaRadios.add(rg);
          const group = shown.filter((r) => r.getAttribute && r.getAttribute("role") === "radio" && grpOf(r) === rg);
          const on = group.find((r) => r.getAttribute("aria-checked") === "true");
          const opt = (r) => clean(r.getAttribute("aria-label") || textOf(r) || r.getAttribute("value") || "");
          const byIds = (rg.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean).map((id) => textOf(document.getElementById(id))).join(" ");
          const head = rg.querySelector && rg.querySelector("legend, h1, h2, h3, h4, [role=heading]");
          const gname = clean(rg.getAttribute("aria-label") || byIds || (head ? textOf(head) : "") || label(el));
          if (!gname) continue;
          fields.push(`"${gname}" radio: ${on ? JSON.stringify(opt(on)) : "none"} (options: ${short(group.map(opt))})${invSuffix(rg)}${at}`);
          continue;
        }
        const rname = label(el) || textOf(el);
        if (!rname) continue;
        fields.push(`"${rname}" radio: ${el.getAttribute("aria-checked") === "true" ? "on" : "off"}${invSuffix(el)}${at}`);
        continue;
      }
      const name = label(el);
      if (!name) continue;
      if (el.type === "password") {
        fields.push(`"${name}" password: ${el.value ? "set" : "empty"}${el.required ? ", required" : ""}${invSuffix(el)}${hintOf(el, name)}`);
      } else if (el.tagName === "SELECT") {
        const cur = el.selectedOptions && el.selectedOptions[0];
        fields.push(`"${name}" select: ${cur ? JSON.stringify(clean(cur.text)) : "none"} (options: ${short(Array.from(el.options || []).map((o) => clean(o.text)))})${el.required ? ", required" : ""}${invSuffix(el)}`);
      } else if (el.type === "checkbox") {
        fields.push(`"${name}" checkbox: ${el.checked ? "on" : "off"}${el.required ? ", required" : ""}${invSuffix(el)}`);
      } else if (el.getAttribute("role") === "switch" || el.getAttribute("role") === "checkbox") {
        custom++;
        fields.push(`"${name}" ${el.getAttribute("role")}: ${el.getAttribute("aria-checked") === "true" ? "on" : "off"}${invSuffix(el)}`);
      } else if (popup(el) || (el.getAttribute("role") === "combobox" && !native(el))) {
        custom++;
        const opts = optionsOf(el);
        fields.push(`"${name}" dropdown: ${JSON.stringify(textOf(el).replace(/[▾▼⌄]/g, "").trim())}${opts.length ? ` (options: ${short(opts)})` : ""}${invSuffix(el)}`);
      } else if (native(el) && (el.getAttribute("role") === "combobox" || el.hasAttribute("aria-autocomplete") || el.getAttribute("list"))) {
        custom++;
        fields.push(`"${name}" autocomplete: ${JSON.stringify(el.value)} (fill types it and picks the matching suggestion)${el.required ? ", required" : ""}${invSuffix(el)}${hintOf(el, name)}`);
      } else {
        const kind = el.tagName === "TEXTAREA" ? "textarea" : (el.type || "text");
        fields.push(`"${name}" ${kind}: ${el.value ? JSON.stringify(el.value) : "empty"}${el.required ? ", required" : ""}${invSuffix(el)}${hintOf(el, name)}`);
      }
      if (at && fields.length > before) fields[fields.length - 1] += at;
    }
    if (!fields.length) return null;
    const actionRe = /save|submit|send|book|sign|register|continue|next|apply|update|create|confirm|place|pay|order|done|finish|join|subscribe|search/i;
    const allBtns = Array.from(document.querySelectorAll("button, input[type=submit], [role=button]"))
      .filter((b) => (visible(b) || panelOf(b)) && !popup(b) && b.getAttribute("role") !== "tab")
      .map((b) => ({
        text: clean(b.getAttribute("aria-label") || b.textContent || b.value),
        disabled: Boolean(b.disabled || b.getAttribute("aria-disabled") === "true"),
      }))
      .filter((b) => b.text && b.text.length <= 40 && actionRe.test(b.text));
    const buttons = [];
    const disabledButtons = [];
    const seenBtns = new Set();
    for (const b of allBtns) {
      if (seenBtns.has(b.text)) continue;
      seenBtns.add(b.text);
      if (b.disabled) disabledButtons.push(b.text);
      else buttons.push(b.text);
    }
    if (!custom && fields.length < 3 && !disabledButtons.length) return null;
    return { fields, buttons: buttons.slice(0, 4), disabledButtons: disabledButtons.slice(0, 4) };
  }

  function _formInventoryText(inv) {
    const enabledBtns = Array.isArray(inv.buttons) ? inv.buttons : [];
    const disabledBtns = Array.isArray(inv.disabledButtons) ? inv.disabledButtons : [];
    const firstBtn = enabledBtns[0] || disabledBtns[0] || null;
    const example = inv.fields.slice(0, 2).map((f) => f.match(/^"([^"]*)"/)[1]).map((n) => `${JSON.stringify(n)}: …`).join(", ");
    const submit = firstBtn ? `, { submit: ${JSON.stringify(firstBtn)} }` : "";
    const btnParts = [
      ...enabledBtns.map((b) => JSON.stringify(b)),
      ...disabledBtns.map((b) => `${JSON.stringify(b)} (disabled)`),
    ];
    return `\n\nForm fields — set them all, then submit, with ONE call: await p.fill({ ${example} }${submit})\n`
      + inv.fields.map((f) => `- ${f}`).join("\n")
      + (btnParts.length ? `\nButtons: ${btnParts.join(", ")}` : "");
  }

  // Runs in the page (serialized by page.eval): extracts deterministic table,
  // pagination, and JSON-LD summaries (or full rows when opts.extract is true).
  function _collectionInventory(opts) {
    const extract = Boolean(opts && opts.extract);
    const explicitMax = opts && (opts.maxRows ?? opts.max_rows);
    const hasExplicitMax = explicitMax !== undefined && explicitMax !== null;
    const requestedMax = hasExplicitMax ? Math.max(1, Number(explicitMax) || 50) : null;
    const wantObjects = Boolean(opts && opts.format === "objects");
    const clean = (t) => String(t == null ? "" : t).replace(/\s+/g, " ").trim();
    const visible = (el) => {
      if (!el || !el.isConnected || !el.getClientRects().length) return false;
      const st = getComputedStyle(el);
      return st.visibility !== "hidden" && st.display !== "none";
    };
    const cellText = (el) => clean(el.innerText || el.textContent);
    const selectorFor = (el) => {
      if (el.id) return `#${el.id}`;
      const tid = el.getAttribute && el.getAttribute("data-testid");
      if (tid) return `[data-testid="${tid}"]`;
      if (el.tagName === "TABLE") return "table";
      const role = el.getAttribute && el.getAttribute("role");
      return role ? `[role="${role}"]` : el.tagName.toLowerCase();
    };
    const headingFor = (el) => {
      const cap = el.querySelector && el.querySelector("caption");
      if (cap) { const t = clean(cap.textContent); if (t) return t; }
      const aria = el.getAttribute && el.getAttribute("aria-label");
      if (aria) { const t = clean(aria); if (t) return t; }
      let prev = el.previousElementSibling || null;
      while (prev) {
        const tag = prev.tagName || "";
        if (/^H[1-6]$/.test(tag) || (prev.getAttribute && prev.getAttribute("role") === "heading")) {
          const t = clean(prev.textContent);
          if (t) return t;
        }
        prev = prev.previousElementSibling || null;
      }
      if (el.parentElement && el.parentElement.children) {
        const sibs = Array.from(el.parentElement.children);
        const idx = sibs.indexOf(el);
        for (let i = idx - 1; i >= 0; i--) {
          const s = sibs[i];
          if (/^H[1-6]$/.test(s.tagName || "") || (s.getAttribute && s.getAttribute("role") === "heading")) {
            const t = clean(s.textContent);
            if (t) return t;
          }
        }
      }
      return "";
    };
    const tables = [];
    const tableEls = Array.from(document.querySelectorAll("table, [role=table], [role=grid]")).filter(visible);
    const tableCap = extract ? tableEls.length : 5;
    for (const el of tableEls) {
      if (tables.length >= tableCap) break;
      let headers = [];
      let dataRows = [];
      if (el.tagName === "TABLE") {
        const thead = el.querySelector("thead");
        const allRows = Array.from(el.querySelectorAll("tr")).filter(visible);
        let headerRow = null;
        if (thead) {
          const ths = Array.from(thead.querySelectorAll("th"));
          if (ths.length) {
            headers = ths.map(cellText);
            headerRow = thead.querySelector("tr");
          }
        }
        if (!headers.length && allRows.length) {
          const first = allRows[0];
          const ths = Array.from(first.querySelectorAll("th"));
          const tds = Array.from(first.querySelectorAll("td"));
          if (ths.length && !tds.length) {
            headers = ths.map(cellText);
            headerRow = first;
          }
        }
        const tbody = el.querySelector("tbody");
        const candidates = tbody ? Array.from(tbody.querySelectorAll("tr")).filter(visible) : allRows;
        dataRows = candidates.filter((r) => r !== headerRow && r.querySelectorAll("td, th").length > 0);
      } else {
        const allRows = Array.from(el.querySelectorAll("[role=row]")).filter(visible);
        let headerRow = null;
        for (const r of allRows) {
          const chs = Array.from(r.querySelectorAll("[role=columnheader]"));
          if (chs.length) {
            headers = chs.map(cellText);
            headerRow = r;
            break;
          }
        }
        dataRows = allRows.filter((r) => r !== headerRow && r.querySelectorAll("[role=cell], [role=gridcell], [role=rowheader]").length > 0);
      }
      if (dataRows.length < (extract ? 1 : 2)) continue;
      const cellSel = el.tagName === "TABLE" ? "td, th" : "[role=cell], [role=gridcell], [role=rowheader]";
      if (extract) {
        const maxRows = hasExplicitMax ? requestedMax : (dataRows.length > 100 ? 20 : 50);
        const useObjects = wantObjects && headers.length > 0 && headers.every(Boolean);
        const rows = dataRows.slice(0, maxRows).map((r) => {
          const vals = Array.from(r.querySelectorAll(cellSel)).map(cellText);
          if (useObjects && vals.length === headers.length) {
            const obj = {};
            for (let i = 0; i < headers.length; i++) obj[headers[i]] = vals[i];
            return obj;
          }
          return vals;
        });
        tables.push({
          heading: headingFor(el),
          selector: selectorFor(el),
          headers,
          totalRows: dataRows.length,
          rows,
        });
      } else {
        const hasRowActions = dataRows.slice(0, 5).some((r) =>
          Array.from(r.querySelectorAll("button, a, [role=button]")).some((a) =>
            a.tagName !== "A" || a.hasAttribute("href")
          )
        );
        const sampleRow = Array.from(dataRows[0].querySelectorAll(cellSel))
          .slice(0, 10)
          .map((c) => cellText(c).slice(0, 60));
        tables.push({
          heading: headingFor(el),
          selector: selectorFor(el),
          headers: headers.slice(0, 10),
          rowCount: dataRows.length,
          sampleRow,
          hasRowActions,
        });
      }
    }

    // Pagination extraction
    const nextRe = /^(next|next page|下一页|load more|more results)(\s*[›»→>])?$/i;
    const prevRe = /^(prev|previous|previous page|上一页)(\s*[‹«←<])?$/i;
    const totalRe = /(?:page\s+\d+\s+of\s+\d+|\b\d+\s*\/\s*\d+\b|第\s*\d+\s*[\/页]\s*共?\s*\d+\s*页?|共\s*\d+\s*页)/i;
    const curEl = Array.from(document.querySelectorAll('[aria-current="page"]')).find(visible) || null;
    let current = curEl ? (clean(curEl.textContent) || null) : null;
    const navs = Array.from(document.querySelectorAll("nav, [role=navigation]")).filter((n) => {
      if (!visible(n)) return false;
      const aria = n.getAttribute("aria-label") || "";
      if (/pag/i.test(aria)) return true;
      return n.getAttribute("role") === "navigation" && n.querySelectorAll("a, button").length >= 2;
    });
    const findNavBtn = (rel, re) => {
      let el = Array.from(document.querySelectorAll(`a[rel=${rel}]`)).find(visible) || null;
      if (!el) {
        for (const n of navs) {
          el = Array.from(n.querySelectorAll("a, button, [role=button]")).find((b) => {
            if (!visible(b)) return false;
            const t = clean(b.textContent || "");
            const al = clean(b.getAttribute("aria-label") || "");
            return re.test(t) || re.test(al);
          }) || null;
          if (el) break;
        }
      }
      if (!el) {
        el = Array.from(document.querySelectorAll("a, button, [role=button]")).find((b) => {
          if (!visible(b)) return false;
          const t = clean(b.textContent || "");
          const al = clean(b.getAttribute("aria-label") || "");
          return re.test(t) || re.test(al);
        }) || null;
      }
      return el;
    };
    const nextEl = findNavBtn("next", nextRe);
    const prevEl = findNavBtn("prev", prevRe);
    const nextText = nextEl ? (clean(nextEl.textContent || nextEl.getAttribute("aria-label") || "") || null) : null;
    const nextHref = nextEl && nextEl.getAttribute ? (nextEl.getAttribute("href") || null) : null;
    let totalPagesText = null;
    const pagContainers = [...navs];
    for (const anchor of [curEl, nextEl, prevEl]) {
      if (anchor && anchor.parentElement && !pagContainers.includes(anchor.parentElement)) {
        pagContainers.push(anchor.parentElement);
      }
    }
    for (const c of pagContainers) {
      const m = clean(c.textContent || "").match(totalRe);
      if (m) { totalPagesText = m[0]; break; }
    }
    if (!current && totalPagesText) {
      const cm = totalPagesText.match(/(?:page\s+(\d+)\s+of\s+\d+|第\s*(\d+)\s*[\/页]|\b(\d+)\s*\/\s*\d+\b)/i);
      if (cm) current = cm[1] || cm[2] || cm[3] || null;
    }
    const pagination = (current || nextText || nextHref || totalPagesText)
      ? { current, nextText, nextHref, totalPagesText }
      : null;

    // JSON-LD extraction
    const counts = new Map();
    const visitLd = (node) => {
      if (!node || typeof node !== "object") return;
      if (Array.isArray(node)) {
        for (const item of node) visitLd(item);
        return;
      }
      const tp = node["@type"];
      if (typeof tp === "string" && tp.trim()) {
        const k = tp.trim();
        counts.set(k, (counts.get(k) || 0) + 1);
      } else if (Array.isArray(tp)) {
        for (const t of tp) {
          if (typeof t === "string" && t.trim()) {
            const k = t.trim();
            counts.set(k, (counts.get(k) || 0) + 1);
          }
        }
      }
      if (Array.isArray(node["@graph"])) visitLd(node["@graph"]);
    };
    const scripts = Array.from(document.querySelectorAll('script[type="application/ld+json"]'));
    for (const s of scripts) {
      const raw = s.textContent || "";
      if (!raw.trim()) continue;
      try {
        visitLd(JSON.parse(raw));
      } catch (_) { /* ignore malformed JSON-LD */ }
    }
    const jsonLd = Array.from(counts.entries()).slice(0, 8).map(([type, count]) => ({ type, count }));

    return { tables, pagination, jsonLd };
  }

  function _collectionInventoryText(col) {
    if (!col || typeof col !== "object") return "";
    const tables = Array.isArray(col.tables) ? col.tables : [];
    const pag = col.pagination || null;
    const jsonLd = Array.isArray(col.jsonLd) ? col.jsonLd : [];
    if (!tables.length && !pag && !jsonLd.length) return "";
    const lines = [];
    if (tables.length) {
      lines.push("Tables — extract rows with await p.collections({ maxRows: 50 })");
      for (const t of tables) {
        const label = t.heading ? `${JSON.stringify(t.heading)} ` : "";
        const cols = Array.isArray(t.headers) && t.headers.length
          ? `, cols: ${t.headers.slice(0, 6).join(", ")}`
          : "";
        const acts = t.hasRowActions ? ", row actions" : "";
        lines.push(`- ${label}${t.selector} (${t.rowCount} rows${cols}${acts})`);
      }
    }
    if (pag) {
      const parts = [];
      if (pag.current) parts.push(`current ${pag.current}`);
      if (pag.nextText) parts.push(`next ${JSON.stringify(pag.nextText)}`);
      if (pag.totalPagesText) parts.push(pag.totalPagesText);
      if (parts.length) lines.push(`Pagination: ${parts.join(", ")}`);
    }
    if (jsonLd.length) {
      lines.push(`JSON-LD: ${jsonLd.map((j) => j.count > 1 ? `${j.type} (${j.count})` : j.type).join(", ")}`);
    }
    const out = "\n\n" + lines.join("\n");
    return out.length > 1000 ? out.slice(0, 999) + "…" : out;
  }

  // Runs in the page (serialized by page.eval): returns deterministic page
  // structure without any heuristic page-type guessing.
  function _describePage(collectFn) {
    const clean = (t) => String(t == null ? "" : t).replace(/\s+/g, " ").trim();
    const visible = (el) => {
      if (!el || !el.isConnected || !el.getClientRects().length) return false;
      const st = getComputedStyle(el);
      return st.visibility !== "hidden" && st.display !== "none";
    };
    const native = (el) => /^(INPUT|TEXTAREA|SELECT)$/i.test(el.tagName);
    const textOf = (node) => {
      if (!node) return "";
      const copy = node.cloneNode ? node.cloneNode(true) : node;
      if (copy.querySelectorAll && copy !== node) {
        copy.querySelectorAll("input, select, textarea, option, [role=option], [role=listbox], script, style").forEach((n) => n.remove());
      }
      return clean(copy.textContent);
    };
    const labelOf = (el) => {
      const own = el.getAttribute("aria-label");
      if (own) return clean(own);
      for (const l of el.labels || []) { const t = textOf(l); if (t) return t; }
      const wrap = el.closest && el.closest("label");
      if (wrap && !(el.labels && el.labels.length)) { const t = textOf(wrap); if (t) return t; }
      const by = (el.getAttribute("aria-labelledby") || "").split(/\s+/).filter((id) => id && id !== el.id);
      const t = by.map((id) => textOf(document.getElementById(id))).join(" ");
      if (clean(t)) return clean(t);
      return clean(el.getAttribute("placeholder") || el.getAttribute("name") || el.id || "");
    };
    const col = collectFn();
    const headings = Array.from(document.querySelectorAll("h1, h2, h3"))
      .filter(visible)
      .slice(0, 15)
      .map((h) => ({ level: Number(h.tagName.slice(1)) || 0, text: clean(h.textContent) }))
      .filter((h) => h.text);
    const fields = [];
    const missing = [];
    const invalid = [];
    const controls = Array.from(document.querySelectorAll(
      "input, select, textarea, [role=textbox], [role=combobox], [role=switch], [role=checkbox], [role=radio]"
    )).filter((el) => visible(el) && !(el.tagName === "INPUT" && /^(hidden|submit|button|reset|image|file)$/i.test(el.type)));
    const seenAriaRadioGroups = new Set();
    for (const el of controls) {
      if (el.getAttribute && el.getAttribute("role") === "radio") {
        const grpOf = (r) => (r.closest && (r.closest("[role=radiogroup]") || r.closest("fieldset"))) || null;
        const rg = grpOf(el);
        if (rg) {
          if (seenAriaRadioGroups.has(rg)) continue;
          seenAriaRadioGroups.add(rg);
          const group = controls.filter((r) => r.getAttribute && r.getAttribute("role") === "radio" && grpOf(r) === rg);
          const optOf = (r) => clean(r.getAttribute("aria-label") || textOf(r) || r.getAttribute("value") || "");
          const on = group.find((r) => r.getAttribute("aria-checked") === "true");
          const byIds = (rg.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean).map((id) => textOf(document.getElementById(id))).join(" ");
          const head = rg.querySelector && rg.querySelector("legend, h1, h2, h3, h4, [role=heading]");
          const gname = clean(rg.getAttribute("aria-label") || byIds || (head ? textOf(head) : "") || labelOf(el));
          if (!gname) continue;
          const required = Boolean(rg.getAttribute("aria-required") === "true" || group.some((r) => r.getAttribute("aria-required") === "true"));
          const isInvalid = Boolean(rg.getAttribute("aria-invalid") === "true" || group.some((r) => r.getAttribute("aria-invalid") === "true"));
          const validationMessage = isInvalid ? "invalid" : "";
          const val = on ? optOf(on) : "";
          const entry = {
            name: gname,
            kind: "radio",
            value: val,
            required,
            invalid: isInvalid,
            options: group.map(optOf).filter(Boolean).slice(0, 12),
          };
          if (validationMessage) entry.validationMessage = validationMessage;
          fields.push(entry);
          if (required && !val) missing.push(gname);
          if (isInvalid) invalid.push({ name: gname, message: validationMessage });
          continue;
        }
      }
      const name = labelOf(el) || (el.getAttribute && el.getAttribute("role") === "radio" ? textOf(el) : "");
      if (!name) continue;
      const isInvalid = Boolean((el.willValidate && el.validity && !el.validity.valid) || el.getAttribute("aria-invalid") === "true");
      const validationMessage = isInvalid ? (clean(el.validationMessage) || "invalid") : "";
      const kind = el.tagName === "SELECT" ? "select"
        : el.tagName === "TEXTAREA" ? "textarea"
        : (el.type || el.getAttribute("role") || "text");
      const isCheck = el.type === "checkbox" || el.type === "radio" || el.getAttribute("role") === "checkbox" || el.getAttribute("role") === "switch" || el.getAttribute("role") === "radio";
      const val = el.type === "password" ? (el.value ? "set" : "")
        : isCheck ? Boolean(el.checked || el.getAttribute("aria-checked") === "true")
        : (el.value !== undefined && el.value !== null ? String(el.value) : "");
      const required = Boolean(el.required || el.getAttribute("aria-required") === "true");
      const entry = { name, kind, value: val, required, invalid: isInvalid };
      if (validationMessage) entry.validationMessage = validationMessage;
      const ph = clean(el.getAttribute("placeholder") || "");
      if (ph && ph.length <= 64) entry.placeholder = ph;
      const pat = clean(el.getAttribute("pattern") || "");
      if (pat && pat.length <= 64) entry.pattern = pat;
      if (native(el) && el.tagName === "SELECT") {
        entry.options = Array.from(el.options || []).map((o) => clean(o.text)).slice(0, 12);
      }
      fields.push(entry);
      if (required && (isCheck ? !val : !clean(val))) missing.push(name);
      if (isInvalid) invalid.push({ name, message: validationMessage });
    }
    const actionRe = /save|submit|send|book|sign|register|continue|next|apply|update|create|confirm|place|pay|order|done|finish|join|subscribe|search|ok|cancel|close/i;
    const btnEls = Array.from(document.querySelectorAll("button, input[type=submit], [role=button]")).filter(visible);
    const formButtons = [];
    const actions = [];
    const seenActions = new Set();
    for (const b of btnEls) {
      const name = clean(b.getAttribute("aria-label") || b.textContent || b.value);
      if (!name || name.length > 60) continue;
      const enabled = !(b.disabled || b.getAttribute("aria-disabled") === "true");
      const inDialog = Boolean(b.closest && b.closest("dialog, [role=dialog], [role=alertdialog]"));
      const isSubmit = b.type === "submit" || actionRe.test(name);
      if ((b.closest && b.closest("form")) || b.type === "submit" || actionRe.test(name)) {
        if (!formButtons.some((x) => x.name === name)) formButtons.push({ name, enabled });
      }
      if ((isSubmit || inDialog) && !seenActions.has(name) && actions.length < 12) {
        seenActions.add(name);
        actions.push({ name, enabled });
      }
    }
    const seenAlerts = new Set();
    const alerts = [];
    Array.from(document.querySelectorAll("[role=alert], [aria-live=assertive], .invalid-feedback, .form-error")).forEach((el) => {
      if (!visible(el) || alerts.length >= 8) return;
      const t = clean(el.innerText || el.textContent).slice(0, 200);
      if (t && !seenAlerts.has(t)) { seenAlerts.add(t); alerts.push(t); }
    });
    const dialogs = Array.from(document.querySelectorAll("dialog, [role=dialog], [role=alertdialog]"))
      .filter((el) => {
        if (!visible(el)) return false;
        if (el.tagName === "DIALOG" && !el.open && !el.hasAttribute("open")) return false;
        return true;
      })
      .slice(0, 5)
      .map((el) => {
        const heading = el.querySelector("h1, h2, h3, [role=heading]");
        return {
          label: clean(el.getAttribute("aria-label") || (heading && heading.textContent) || ""),
          text: clean(el.innerText || el.textContent).slice(0, 200),
        };
      });
    return {
      url: typeof location !== "undefined" && location.href ? String(location.href) : "",
      title: clean(document.title || ""),
      headings,
      jsonLdTypes: (col.jsonLd || []).map((j) => j.type),
      forms: { fields, missing, invalid, buttons: formButtons.slice(0, 8) },
      collections: { tables: col.tables || [], pagination: col.pagination || null },
      alerts,
      dialogs,
      actions,
    };
  }

  // Runs in the page: the text of its status and alert areas, as one string.
  const _FORM_MESSAGES = "() => Array.from(document.querySelectorAll('[role=status], [role=alert], [aria-live]'))"
    + ".map((el) => el.isConnected && el.getClientRects().length ? el.innerText.trim() : '').join('\\n')";

  // Runs in the page (serialized by page.eval): captures a compact semantic snapshot
  // of transient UI state in one fast pass for deterministic post-action deltas.
  function _capturePageState() {
    const collapse = (t) => String(t ?? "").replace(/\s+/g, " ").trim();
    const visible = (el) => {
      if (!el || !el.isConnected || !el.getClientRects || !el.getClientRects().length) return false;
      if (typeof getComputedStyle === "function") {
        const st = getComputedStyle(el);
        if (st && (st.visibility === "hidden" || st.display === "none")) return false;
      }
      return true;
    };
    const addUnique = (list, seen, raw, cap, maxLen = 240) => {
      const t = collapse(raw).slice(0, maxLen);
      if (t && !seen.has(t) && list.length < cap) {
        seen.add(t);
        list.push(t);
      }
    };
    const textOf = (el) => collapse(el.innerText || el.textContent || "");

    const alerts = [];
    const seenAlerts = new Set();
    document.querySelectorAll("[role=alert], [role=status], [aria-live]").forEach((el) => {
      if (visible(el)) addUnique(alerts, seenAlerts, el.innerText || el.textContent, 8, 240);
    });

    const errors = [];
    const seenErrors = new Set();
    document.querySelectorAll("input, select, textarea").forEach((el) => {
      if (!visible(el)) return;
      if ((el.willValidate && el.validity && !el.validity.valid) || el.getAttribute("aria-invalid") === "true") {
        const lbl = el.labels && el.labels[0] ? (el.labels[0].innerText || el.labels[0].textContent) : "";
        const name = collapse(lbl || el.getAttribute("aria-label") || el.name || el.id || el.tagName.toLowerCase());
        const msg = collapse(el.validationMessage || "invalid");
        addUnique(errors, seenErrors, `${name}: ${msg}`, 8, 240);
      }
    });
    document.querySelectorAll(".error, .invalid-feedback, .field-error, .form-error, [data-error]").forEach((el) => {
      if (visible(el)) addUnique(errors, seenErrors, el.innerText || el.textContent, 8, 240);
    });

    const dialogs = [];
    const seenDialogs = new Set();
    document.querySelectorAll("dialog[open], [role=dialog], [role=alertdialog]").forEach((el) => {
      if (!visible(el)) return;
      let label = el.getAttribute("aria-label") || "";
      if (!label) {
        const by = el.getAttribute("aria-labelledby");
        if (by) label = by.split(/\s+/).map((id) => {
          const target = document.getElementById(id);
          return target ? textOf(target) : "";
        }).join(" ");
      }
      if (!collapse(label)) {
        const heading = el.querySelector && el.querySelector("h1, h2, h3, h4, [role=heading]");
        if (heading) label = textOf(heading);
      }
      if (!collapse(label)) label = el.id || textOf(el).slice(0, 80);
      addUnique(dialogs, seenDialogs, label, 4, 120);
    });

    const buttons = {};
    let btnCount = 0;
    document.querySelectorAll("button, input[type=submit], [role=button]").forEach((el) => {
      if (btnCount >= 48 || !visible(el) || el.getAttribute("role") === "tab") return;
      const label = collapse(el.getAttribute("aria-label") || el.innerText || el.textContent || el.value || "");
      if (!label || Object.prototype.hasOwnProperty.call(buttons, label)) return;
      buttons[label] = { disabled: Boolean(el.disabled || el.getAttribute("aria-disabled") === "true") };
      btnCount++;
    });

    let activeTab = "";
    const tabs = document.querySelectorAll('[role=tab][aria-selected="true"]');
    for (let i = 0; i < tabs.length; i++) {
      if (visible(tabs[i])) {
        activeTab = textOf(tabs[i]);
        break;
      }
    }

    const headings = [];
    const seenHeadings = new Set();
    document.querySelectorAll("h1, h2, h3").forEach((el) => {
      if (visible(el)) addUnique(headings, seenHeadings, el.innerText || el.textContent, 12, 160);
    });

    const options = [];
    const seenOptions = new Set();
    document.querySelectorAll("[role=option], [role=radio]").forEach((el) => {
      if (visible(el)) {
        addUnique(options, seenOptions, el.getAttribute("aria-label") || el.innerText || el.textContent || el.value, 24, 160);
      }
    });

    return {
      url: typeof location !== "undefined" ? String(location.href || "") : "",
      title: String(document.title || ""),
      alerts,
      errors,
      dialogs,
      buttons,
      activeTab,
      headings,
      options,
    };
  }

  // Pure diff running in QuickJS between two _capturePageState snapshots.
  function _diffPageState(before, after) {
    const b = before || {};
    const a = after || {};
    const out = {};
    let changed = false;

    const added = (prev, next, cap) => {
      const pSet = new Set(Array.isArray(prev) ? prev : []);
      const res = (Array.isArray(next) ? next : []).filter((x) => !pSet.has(x));
      return cap !== undefined ? res.slice(0, cap) : res;
    };

    const bUrl = b.url || "";
    const aUrl = a.url || "";
    if (bUrl !== aUrl) {
      out.url = { from: bUrl, to: aUrl };
      changed = true;
    }

    const alerts = added(b.alerts, a.alerts);
    if (alerts.length) { out.alerts = alerts; changed = true; }

    const errors = added(b.errors, a.errors);
    if (errors.length) { out.errors = errors; changed = true; }

    const clearedErrors = added(a.errors, b.errors);
    if (clearedErrors.length) { out.cleared_errors = clearedErrors; changed = true; }

    const bBtns = (b.buttons && typeof b.buttons === "object") ? b.buttons : {};
    const aBtns = (a.buttons && typeof a.buttons === "object") ? a.buttons : {};
    const enabled = [];
    const disabled = [];
    const appearedButtons = [];
    for (const label of Object.keys(aBtns)) {
      const hasPrev = Object.prototype.hasOwnProperty.call(bBtns, label);
      const nowDis = Boolean(aBtns[label] && aBtns[label].disabled);
      if (!hasPrev) {
        if (appearedButtons.length < 12) appearedButtons.push(label);
      } else {
        const wasDis = Boolean(bBtns[label] && bBtns[label].disabled);
        if (wasDis && !nowDis) enabled.push(label);
        else if (!wasDis && nowDis) disabled.push(label);
      }
    }
    if (enabled.length) { out.enabled = enabled; changed = true; }
    if (disabled.length) { out.disabled = disabled; changed = true; }
    if (appearedButtons.length) { out.appeared_buttons = appearedButtons; changed = true; }

    const appearedOptions = added(b.options, a.options, 12);
    if (appearedOptions.length) { out.appeared_options = appearedOptions; changed = true; }

    const dialogsOpened = added(b.dialogs, a.dialogs);
    if (dialogsOpened.length) { out.dialogs_opened = dialogsOpened; changed = true; }

    const dialogsClosed = added(a.dialogs, b.dialogs);
    if (dialogsClosed.length) { out.dialogs_closed = dialogsClosed; changed = true; }

    const bTab = b.activeTab || "";
    const aTab = a.activeTab || "";
    if (aTab && aTab !== bTab) { out.active_tab = aTab; changed = true; }

    const headings = added(b.headings, a.headings, 6);
    if (headings.length) { out.headings = headings; changed = true; }

    return changed ? { changed: true, ...out } : { changed: false };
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

  async function _answerDialog(page, res) {
    const info = res && res.receipt && res.receipt.dialog;
    const handlers = page._onDialog;
    if (!info || !handlers || !handlers.length) return;
    const h = handlers[0];
    if (h.once) handlers.shift();
    let answered = false, accepted = false;
    const dialog = {
      type: () => String(info.type || "dialog"),
      message: () => String(info.message || ""),
      defaultValue: () => String(info.default_prompt || info.defaultValue || ""),
      accept: async (text) => { answered = true; accepted = true; return page.dialog(true, text); },
      dismiss: async () => { answered = true; return page.dialog(false); },
    };
    await h.fn(dialog);
    res.dialog = { type: dialog.type(), message: dialog.message(), answered, accepted };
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

  // One line that is only a placeholder: "…", "Loading…", "Searching…". A bare
  // "Loading" with no ellipsis can stay for good (GitHub's folded assets).
  const _LOADING_LINE = /^[ \t]*(…|\.{3}|[a-z]+ing\b[^\n]{0,30}?(…|\.{3}))[ \t]*$/im;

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

  function _isFillFieldMeta(m) {
    return Boolean(m && !m.isReveal && m.key !== null);
  }

  function _recordFillBatchResults(batchRes, meta, filled, notFilled) {
    const bSteps = Array.isArray(batchRes?.steps) ? batchRes.steps : null;
    if (!bSteps) {
      const keys = meta.filter(_isFillFieldMeta).map((m) => m.key);
      if (batchRes?.ok !== false) {
        filled.push(...keys);
        return { failed: false, errors: [] };
      }
      const err = batchRes.error || batchRes.text || "batch failed";
      notFilled.push(...keys.map((field) => ({ field, why: err })));
      return { failed: true, errors: [err] };
    }
    let failed = false;
    const errors = [];
    for (let i = 0; i < bSteps.length; i++) {
      const st = bSteps[i];
      const m = meta[i];
      if (st?.ok === false) {
        failed = true;
        const err = st.error || st.text || "step failed";
        errors.push(err);
        if (_isFillFieldMeta(m)) notFilled.push({ field: m.key, why: err });
      } else if (_isFillFieldMeta(m)) {
        filled.push(m.key);
      }
    }
    return { failed, errors };
  }

  async function _waitForComboboxOption(page, triggerLocator, value) {
    const deadlineMs = 1500;
    const pollMs = 50;
    let elapsed = 0;
    let lastErr = "";
    while (true) {
      const optRes = await page.eval(_resolveComboboxOption, {
        triggerLocator,
        value: String(value),
        token: "loc" + (++_locSeq),
      });
      if (optRes?.locator) return optRes;
      if (!optRes?.pending) return optRes;
      lastErr = optRes.error || lastErr;
      if (elapsed >= deadlineMs) {
        return { error: lastErr || `no option "${value}"` };
      }
      await sleep(pollMs);
      elapsed += pollMs;
    }
  }

  async function _runOneComboboxOp(page, op, shown, mode) {
    let nextShown = shown;
    if (op.hit.reveal && op.hit.reveal !== nextShown) {
      await _click(page, { locator: op.hit.reveal }, mode);
      nextShown = op.hit.reveal;
    }
    if (op.hit.kind === "autocomplete") {
      await _call("type", { tab: page.id, locator: op.hit.locator, text: String(op.val), clear: true, ...mode });
    } else {
      await _click(page, { locator: op.hit.locator }, mode);
    }
    const optRes = await _waitForComboboxOption(page, op.hit.locator, op.val);
    if (!optRes?.locator) {
      return { ok: false, shown: nextShown, why: optRes?.error || `no option "${op.val}"` };
    }
    await _click(page, { locator: optRes.locator }, mode);
    return { ok: true, shown: nextShown };
  }

  async function _runComboboxOps(page, comboboxOps, opts) {
    let { shown } = opts;
    const { mode, stopOnError, filled, notFilled } = opts;
    let failed = false;
    const errors = [];
    for (const op of comboboxOps) {
      let step;
      try {
        step = await _runOneComboboxOp(page, op, shown, mode);
        shown = step.shown;
      } catch (err) {
        step = { ok: false, why: err?.message ? String(err.message) : String(err) };
      }
      if (step.ok) {
        filled.push(op.key);
        continue;
      }
      failed = true;
      notFilled.push({ field: op.key, why: step.why });
      errors.push(step.why);
      if (stopOnError) break;
    }
    return { failed, errors };
  }

  // A dialog the submit opened (a confirm before booking): answered as
  // fill's { dialog: "accept" | "dismiss" } says, else by a page.on("dialog")
  // handler, else left open and reported.
  async function _answerSubmitDialog(page, info, choice) {
    const type = String(info.type || "dialog"), message = String(info.message || "");
    if (choice !== undefined && choice !== null && choice !== "") {
      const accept = choice === true || /^(accept|ok|yes|true)$/i.test(String(choice));
      await page.dialog(accept);
      return { type, message, answered: true, accepted: accept };
    }
    const res = { receipt: { dialog: info } };
    await _answerDialog(page, res);
    if (res.dialog && res.dialog.answered) return { type, message, answered: true, accepted: res.dialog.accepted };
    return { type, message, answered: false };
  }

  function _fillSubmitStatusLine(submitOk, submit, notFilled, preBatchFailed, comboboxFailed) {
    if (submitOk) return "Clicked the submit button.";
    if (submit) return "Submit failed.";
    if (notFilled.length && !preBatchFailed && !comboboxFailed) {
      return "Did not submit, because of the fields above.";
    }
    return "Did not submit, because of the errors above.";
  }

  class Page {
    constructor(id, meta = {}) {
      this.id = id;
      this._actionEpoch = 0;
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

    goto(url) { return _navigate(this, { url: String(url) }); }
    back() { return _navigate(this, { action: "back" }); }
    forward() { return _navigate(this, { action: "forward" }); }
    reload() { return _navigate(this, { action: "reload" }); }
    async close() {
      const res = await _call("close_tab", { tab: this.id });
      _actions?.delete(this.id);
      return res;
    }

    async snapshot(opts = {}) {
      const wait = _settle(this.id);
      if (wait) await wait;
      const res = await _call("snapshot", { tab: this.id, ...opts });
      const text = (res && res.text !== undefined) ? _absorbHeader(this, res.text) : String(res);
      // Nothing to act on: answer with what the page says, saving a read().
      if (/\(Nothing on this page can be clicked or typed in\. /.test(text)) {
        const pageText = await this.read();
        try {
          const col = await this.eval(_collectionInventory);
          if (col && Array.isArray(col.tables) && col.tables.some((t) => t.rowCount > 50)) {
            const cap = 4000;
            const preview = pageText.length > cap
              ? pageText.slice(0, cap) + `\n[... ${pageText.length - cap} more chars omitted; use p.collections() or p.eval() to aggregate]`
              : pageText;
            return preview + _collectionInventoryText(col) + "\n\n(Nothing on this page can be clicked or typed in; this is its text.)";
          }
        } catch (_) { /* fall back to plain read() */ }
        return pageText + "\n\n(Nothing on this page can be clicked or typed in; this is its text.)";
      }
      // Form fields + collection/pagination/JSON-LD summary, once per page
      // (and after actions that may mutate a same-URL SPA view),
      // in a single eval call so the agent can fill or extract in one turn.
      const epoch = this._actionEpoch || 0;
      if (!opts.diff && (this._formsListed !== this.url || this._formsListedEpoch !== epoch)) {
        this._formsListed = this.url;
        this._formsListedEpoch = epoch;
        try {
          const inv = await this.eval(`(() => ({ form: (${_formInventory})(), collections: (${_collectionInventory})(), state: (${_capturePageState})() }))()`);
          if (inv && typeof inv === "object") {
            if (inv.state) this._lastState = inv.state;
            let extra = "";
            if (inv.form && Array.isArray(inv.form.fields)) extra += _formInventoryText(inv.form);
            if (inv.collections) extra += _collectionInventoryText(inv.collections);
            if (extra) return text + extra;
          }
        } catch (_) { /* the snapshot alone still answers */ }
      }
      return text;
    }

    async collections(opts = {}) {
      const pass = { extract: true };
      if (opts && typeof opts === "object") {
        if (opts.max_rows !== undefined) pass.maxRows = opts.max_rows;
        else if (opts.maxRows !== undefined) pass.maxRows = opts.maxRows;
        if (opts.format !== undefined) pass.format = opts.format;
      }
      return this.eval(_collectionInventory, pass);
    }

    async describe() {
      const res = await this.eval(`(() => ({ desc: (${_describePage})(${_collectionInventory}), state: (${_capturePageState})() }))()`);
      if (res && typeof res === "object" && "desc" in res) {
        if (res.state) this._lastState = res.state;
        return res.desc;
      }
      return res;
    }

    diff(opts = {}) {
      return this.snapshot({ ...opts, diff: true });
    }

    async changes() {
      const wait = _settle(this.id);
      if (wait) await wait;
      const after = await this.eval(_capturePageState);
      if (!this._lastState) {
        this._lastState = after;
        return { changed: false, baseline: true };
      }
      const delta = _diffPageState(this._lastState, after);
      this._lastState = after;
      return delta;
    }

    async read() {
      const wait = _settle(this.id);
      if (wait) await wait;
      const res = await _call("read", { tab: this.id });
      const text = (res && res.text !== undefined) ? _absorbHeader(this, res.text) : String(res);
      // A page still filling in ("Loading…", a lone "…") is read again once
      // the placeholder is gone, instead of answering with it.
      if (!_LOADING_LINE.test(text)) return text;
      try {
        await this.waitForFunction(
          // The page's text and its same-origin frames', as read() gives it.
          "(src) => { const re = new RegExp(src, 'im'); const has = (d, n) => { if (!d || !d.body) return false; " +
            "if (re.test(d.body.innerText || '')) return true; if (n > 3) return false; " +
            "for (const f of [...d.getElementsByTagName('iframe'), ...d.getElementsByTagName('frame')]) { let c = null; try { c = f.contentDocument; } catch (e) {} " +
            "if (has(c, n + 1)) return true; } return false; }; try { return !has(document, 0); } catch (e) { return true; } }",
          _LOADING_LINE.source,
          2500,
        );
      } catch (_) { return text; }
      const again = await _call("read", { tab: this.id });
      return (again && again.text !== undefined) ? _absorbHeader(this, again.text) : String(again);
    }

    click(target, opts = {}) {
      const tf = _parseTextFilter(target);
      if (tf && tf.base !== "button" && tf.base !== "a") return this.locator(target).click(opts);
      return _click(this, _targetArg(_pointLoc(target)), opts);
    }

    // page.on("dialog", d => d.accept()), as in Playwright: a confirm, alert
    // or prompt an action opens is handed to the handler in the same call.
    on(event, fn) {
      if (event === "dialog" && typeof fn === "function") (this._onDialog ||= []).push({ fn, once: false });
      return this;
    }
    once(event, fn) {
      if (event === "dialog" && typeof fn === "function") (this._onDialog ||= []).push({ fn, once: true });
      return this;
    }
    off(event, fn) {
      if (event === "dialog" && this._onDialog) this._onDialog = this._onDialog.filter((h) => h.fn !== fn);
      return this;
    }

    async type(target, text, opts = {}) {
      let res;
      if (text === undefined) {
        res = await _call("type", { tab: this.id, text: String(target) });
      } else {
        const tf = _parseTextFilter(target);
        if (tf && tf.base !== "button" && tf.base !== "a") return this.locator(target).type(text, opts);
        target = _loc(target);
        if (_isLocator(target)) {
          res = await _call("type", { tab: this.id, ...opts, locator: target, text: String(text) });
        } else {
          res = await _call("type", { tab: this.id, ...opts, ref: _normRef(target), text: String(text) });
        }
      }
      this._actionEpoch = (this._actionEpoch || 0) + 1;
      return res;
    }

    // fill(fields, opts): one call for a whole form. A key is a ref, a locator,
    // or else a label (aria-label, <label>, placeholder or name), resolved in
    // the page; radios and checkboxes are clicked, <select>s chosen. With
    // `submit`, it waits for the page to settle and answers with the errors
    // and status messages it shows, so the agent needs no look of its own.
    async fill(targetOrFields, textOrOpts, opts = {}) {
      if (typeof targetOrFields !== "object" || targetOrFields === null || Array.isArray(targetOrFields)) {
        if (typeof targetOrFields === "string" && textOrOpts !== undefined) {
          const tf = _parseTextFilter(targetOrFields);
          if (tf && tf.base !== "button" && tf.base !== "a") return this.locator(targetOrFields).fill(textOrOpts, opts);
          const loc = _loc(targetOrFields);
          if (!_isRef(loc) && !_isLocator(loc)) {
            const label = loc.startsWith("label=") ? loc.slice(6) : targetOrFields;
            return this.fill({ [label]: textOrOpts }, opts);
          }
        }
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
      // What the page's status and alert areas say before the submit (read
      // with the fields), so the answer waits for this submit's message.
      let priorMessages = null;
      let beforeState = null;
      if (labelled.length || submitByLabel) {
        const token = "f" + Date.now().toString(36);
        const resolveArg = {
          fields: labelled,
          submit: submitByLabel ? String(callOpts.submit) : null,
          token,
        };
        const res = await this.eval(
          `((arg) => { const out = (${_resolveFormFields.toString()})(arg); out.state = (${_capturePageState.toString()})(); return out; })(${JSON.stringify(resolveArg)})`
        );
        found = (res && res.fields) || {};
        if (res && typeof res.messages === "string") priorMessages = res.messages;
        if (res && res.state) {
          beforeState = res.state;
          this._lastState = res.state;
        }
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
      const stopOnError = callOpts.stop_on_error !== false;
      const steps = [];
      const stepMeta = [];
      const comboboxOps = [];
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
      const pushStep = (step, meta) => {
        steps.push(step);
        stepMeta.push(meta);
      };
      const reveal = (r) => {
        if (r && r !== shown) {
          pushStep({ tool: "click", args: { tab: this.id, locator: r, ...mode } }, { key: null, isReveal: true });
          shown = r;
        }
      };
      for (const [key, val] of ordered) {
        if (byLabel(key)) {
          const hit = found[key];
          if (!hit) continue;
          if (hit.kind === "combobox" || hit.kind === "autocomplete") {
            comboboxOps.push({ key, val: Array.isArray(val) ? val[0] : val, hit });
            continue;
          }
          if (hit.kind === "skip") {
            filled.push(key);
            continue;
          }
          reveal(hit.reveal);
          const target = { locator: hit.locator };
          if (hit.kind === "select") {
            pushStep({ tool: "select", args: { tab: this.id, ...target, values: (Array.isArray(val) ? val : [val]).map(String) } }, { key, isReveal: false });
          } else if (hit.kind === "click") {
            pushStep({ tool: "click", args: { tab: this.id, ...target, ...mode } }, { key, isReveal: false });
          } else {
            pushStep({ tool: "type", args: { tab: this.id, ...target, text: String(val), clear: true, ...mode } }, { key, isReveal: false });
          }
        } else if (Array.isArray(val)) {
          pushStep({ tool: "select", args: { tab: this.id, ..._targetArg(key), values: val.map(String) } }, { key, isReveal: false });
        } else {
          pushStep({ tool: "type", args: { tab: this.id, ..._targetArg(key), text: String(val), clear: true, ...mode } }, { key, isReveal: false });
        }
      }
      let res = { ok: true, text: "" };
      let preBatchFailed = false;
      const preStepErrors = [];
      if (steps.length && comboboxOps.length) {
        res = await _call("batch", {
          steps,
          ...(callOpts.stop_on_error !== undefined ? { stop_on_error: callOpts.stop_on_error } : {}),
          ...mode,
        });
        const out = _recordFillBatchResults(res, stepMeta, filled, notFilled);
        preBatchFailed = out.failed;
        preStepErrors.push(...out.errors);
        steps.length = 0;
        stepMeta.length = 0;
      }
      let comboboxFailed = false;
      if (!(preBatchFailed && stopOnError) && comboboxOps.length) {
        const comboOut = await _runComboboxOps(this, comboboxOps, {
          shown,
          mode,
          stopOnError,
          filled,
          notFilled,
        });
        comboboxFailed = comboOut.failed;
        preStepErrors.push(...comboOut.errors);
      }
      // Submitting with a field left out or a prior failure only earns a validation error.
      const submit = submitTarget !== undefined && submitTarget !== null && !preBatchFailed && !comboboxFailed && notFilled.length === 0;
      if (submit) {
        reveal(submitReveal);
        pushStep({
          tool: "click",
          args: {
            tab: this.id,
            ...(typeof submitTarget === "string" && !byLabel(submitTarget) ? _targetArg(submitTarget) : { locator: String(submitTarget) }),
            ...(callOpts.submitMode || callOpts.mode ? { mode: callOpts.submitMode ?? callOpts.mode } : {}),
          },
        }, { key: null, isReveal: false, isSubmit: true });
      }
      let batchFailed = false;
      let finalStepErrors = [];
      let submitOk = false;
      let dialog = null;
      if (steps.length) {
        res = await _call("batch", {
          steps,
          ...(callOpts.stop_on_error !== undefined ? { stop_on_error: callOpts.stop_on_error } : {}),
          ...(callOpts.then_snapshot !== undefined ? { then_snapshot: callOpts.then_snapshot } : {}),
          ...mode,
        });
        const out = _recordFillBatchResults(res, stepMeta, filled, notFilled);
        batchFailed = out.failed;
        finalStepErrors = out.errors;
        const submitIdx = stepMeta.findIndex((m) => m?.isSubmit);
        if (submitIdx >= 0) {
          submitOk = Array.isArray(res?.steps)
            ? res.steps.length > submitIdx && res.steps[submitIdx]?.ok !== false
            : res?.ok !== false;
          const info = Array.isArray(res?.steps) ? res.steps[submitIdx]?.result?.receipt?.dialog : null;
          if (submitOk && info) dialog = await _answerSubmitDialog(this, info, callOpts.dialog);
        }
      }
      if (!res || typeof res !== "object") res = { value: res };
      const failed = preBatchFailed || comboboxFailed || batchFailed;
      const stepErrors = [...preStepErrors, ...finalStepErrors];
      const keyOrder = entries.map(([key]) => key);
      // Verify clicked ARIA [role=radio] elements actually became aria-checked="true".
      const radioChecks = filled
        .map((key) => ({ key, hit: found[key] }))
        .filter(({ hit }) => hit && hit.ariaRadio && hit.kind === "click" && hit.locator && hit.locator.startsWith("css:"));
      if (radioChecks.length && !(dialog && !dialog.answered)) {
        try {
          const selectors = radioChecks.map(({ key, hit }) => ({ key, sel: hit.locator.slice(4) }));
          const results = await this.eval(
            (items) => items.map(({ key, sel }) => {
              const el = document.querySelector(sel);
              return { key, checked: Boolean(el && el.getAttribute("aria-checked") === "true") };
            }),
            selectors
          );
          if (Array.isArray(results)) {
            for (const r of results) {
              if (r && r.checked === false) {
                const idx = filled.indexOf(r.key);
                if (idx >= 0) filled.splice(idx, 1);
                notFilled.push({ field: r.key, why: "aria-checked did not become true after click" });
              }
            }
          }
        } catch (_) { /* leave original click result */ }
      }
      this._actionEpoch = (this._actionEpoch || 0) + 1;
      filled.sort((x, y) => keyOrder.indexOf(x) - keyOrder.indexOf(y));
      res.ok = !failed && notFilled.length === 0;
      res.filled = filled;
      res.submitted = submitOk;
      if (notFilled.length) res.not_filled = notFilled;
      if (dialog) res.dialog = dialog;
      let feedback = null;
      // An open dialog blocks the page: nothing can be read until it is answered.
      if ((submitOk || labelled.length || submitByLabel) && !(dialog && !dialog.answered)) {
        // After an answered dialog, the eval below waits for what the answer
        // let go on (page.dialog marks it); an explicit wait now would end first.
        if (submitOk && !dialog) {
          try { await this.waitForNetworkIdle(3000); } catch (_) { /* a page that keeps polling still answers below */ }
        }
        if (submitOk && typeof priorMessages === "string") {
          const pending = _settle(this.id);
          if (pending) await pending;
          // A message can follow a timer or a render after the network is quiet.
          try { await this.waitForFunction(`(prior) => (${_FORM_MESSAGES})() !== prior`, priorMessages, 1500); } catch (_) { /* no new message: answer with what shows */ }
        }
        feedback = await this.eval(
          `((submitted) => { const out = (${_formFeedback.toString()})(submitted); out.state = (${_capturePageState.toString()})(); return out; })(${JSON.stringify(Boolean(submitOk))})`
        );
        if (feedback?.status?.length) res.status = feedback.status;
        if (feedback && feedback.state) {
          const baseState = beforeState || this._lastState;
          this._lastState = feedback.state;
          if (baseState) {
            const delta = _diffPageState(baseState, feedback.state);
            if (delta.changed) res.changes = delta;
          }
        }
      }
      const allErrors = [...stepErrors, ...(feedback?.errors || [])];
      if (allErrors.length) res.errors = allErrors;
      // Each step's own reply is noise once every step worked.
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
        lines.push(_fillSubmitStatusLine(submitOk, submit, notFilled, preBatchFailed, comboboxFailed));
      }
      if (dialog) {
        lines.push(dialog.answered
          ? `The ${dialog.type} dialog ("${dialog.message}") was ${dialog.accepted ? "accepted" : "dismissed"}.`
          : `Open ${dialog.type} dialog: "${dialog.message}". Check the message and the user's request before accepting with await p.dialog(true) or dismissing with await p.dialog(false).`);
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

    async select(target, values, opts = {}) {
      target = _loc(target);
      const list = Array.isArray(values) ? values.map(String) : [String(values)];
      const res = _isLocator(target)
        ? await _call("select", { tab: this.id, ...opts, locator: target, values: list })
        : await _call("select", { tab: this.id, ...opts, ref: _normRef(target), values: list });
      this._actionEpoch = (this._actionEpoch || 0) + 1;
      return res;
    }

    hover(target, opts = {}) {
      const tf = _parseTextFilter(target);
      if (tf && tf.base !== "button" && tf.base !== "a") return this.locator(target).hover(opts);
      target = _pointLoc(target);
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

    async press(key, modifiers, opts = {}) {
      const params = { tab: this.id, key: String(key), ...opts };
      if (modifiers !== undefined && modifiers !== null) {
        params.modifiers = Array.isArray(modifiers) ? modifiers : [modifiers];
      }
      const res = await _call("press", params);
      this._actionEpoch = (this._actionEpoch || 0) + 1;
      return res;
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
      const o = _normalizeTimeoutOpts(opts);
      // wait({ ms }) or wait({ timeout_ms }) with nothing to wait for is a pause.
      if (o.for === undefined && o.value === undefined && o.text === undefined && o.selector === undefined) {
        const ms = o.ms !== undefined ? o.ms : o.timeout_ms;
        if (ms !== undefined) return _shareWait(this.id, sleep(ms).then(() => ({ text: `Waited ${Number(ms) || 0} ms.` })));
      }
      return _shareWait(this.id, _call("wait", { tab: this.id, ...o }));
    }

    waitForText(value, timeoutMs) { return _waitKind(this, "text", value, timeoutMs); }
    waitForSelector(selector, opts) {
      const params = { for: "selector", value: String(selector) };
      if (opts && typeof opts === "object" && opts.state !== undefined) params.state = String(opts.state);
      if (_ms(opts) !== undefined) params.timeout_ms = _ms(opts);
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
      return this.wait({ for: "watch", conditions: list, ...extra });
    }

    evaluate(fnOrExpr, arg, timeoutMs) {
      return this.eval(fnOrExpr, arg, timeoutMs);
    }

    async eval(fnOrExpr, arg, timeoutMs) {
      const wait = _settle(this.id);
      if (wait) await wait;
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
      const list = (Array.isArray(requests) ? requests : [requests])
        .map((r) => (typeof r === "string" || r instanceof URL ? { url: String(r) } : r));
      if (!list.length) return { text: "Fetched 0 requests (0 ok).", results: [], count: 0 };
      const callOpts = typeof opts === "number" ? { concurrency: opts } : (opts ?? {});
      const res = await _call("fetch", { tab: this.id, requests: list, ...callOpts });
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
      // dialog({ accept: false, promptText }) as well as dialog(false).
      if (accept && typeof accept === "object") {
        if (promptText === undefined) promptText = accept.promptText ?? accept.prompt_text ?? accept.text;
        accept = accept.accept !== undefined ? accept.accept : true;
      }
      const params = { tab: this.id, accept: Boolean(accept) };
      if (promptText !== undefined) params.prompt_text = String(promptText);
      return _call("dialog", params).then((res) => {
        // The answer lets the page go on with what opened the dialog (a
        // confirm before a submit): the next read waits for it, as after a click.
        _actions ??= new Map();
        _actions.set(this.id, { wait: null });
        return res;
      });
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

    get auth() {
      const page = this;
      return {
        list(opts = {}) {
          const o = typeof opts === "string" ? { domain: opts } : (opts ?? {});
          return _call("auth", { action: "list", tab: page.id, ...o });
        },
        status() {
          return _call("auth", { action: "status", tab: page.id });
        },
        login(id, opts = {}) {
          return _call("auth", { action: "login", id: String(id), tab: page.id, ...(opts ?? {}) });
        },
        fill(id, field, opts = {}) {
          return _call("auth", { action: "fill", id: String(id), field: String(field), tab: page.id, ...(opts ?? {}) });
        },
      };
    }

    async authState() {
      return await this.eval(() => {
        const url = String(location.href || "");
        const title = String(document.title || "");
        const path = (String(location.pathname || "") + " " + String(location.search || "")).toLowerCase();
        const isVisible = (el) => {
          if (!el || !el.isConnected) return false;
          const r = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
          if (!r || r.width <= 0 || r.height <= 0) return false;
          const st = getComputedStyle(el);
          return st.visibility !== "hidden" && st.display !== "none" && st.opacity !== "0";
        };
        const captchaSel = 'iframe[src*="turnstile"], iframe[src*="recaptcha"], iframe[src*="hcaptcha"], .cf-turnstile, .g-recaptcha, .h-captcha, [data-sitekey]';
        const captchaEl = Array.from(document.querySelectorAll(captchaSel)).find(isVisible);
        if (captchaEl) {
          return { authenticated: false, state: "captcha_required", reason: "CAPTCHA challenge detected", url, title };
        }
        const otpSel = 'input[autocomplete="one-time-code"], input[name*="otp" i], input[name*="totp" i], input[name*="2fa" i], input[name*="mfa" i], input[id*="otp" i], input[id*="totp" i]';
        const otpEl = Array.from(document.querySelectorAll(otpSel)).find(isVisible);
        if (otpEl || /\/(2fa|mfa|checkpoint)\b/.test(path)) {
          return { authenticated: false, state: "mfa_required", reason: "MFA/OTP verification required", url, title };
        }
        const pwEl = Array.from(document.querySelectorAll('input[type="password"]')).find(isVisible);
        if (pwEl) {
          return { authenticated: false, state: "login_required", reason: "Visible password input detected", url, title };
        }
        if (/\/(login|signin|sign-in|sso|oauth|challenge)\b/.test(path)) {
          return { authenticated: false, state: "login_required", reason: "Login or SSO URL cue detected", url, title };
        }
        return { authenticated: true, state: "authenticated", reason: "No login or challenge cues detected", url, title };
      });
    }

    async ensureAuth(opts = {}) {
      let st = await this.authState();
      if (st && st.authenticated) {
        return { ok: true, already_authenticated: true, ...st };
      }
      if (st && st.state === "login_required") {
        let credId = opts?.credentialId;
        if (!credId && opts?.autoLogin) {
          const listed = await this.auth.list();
          const creds = Array.isArray(listed?.credentials) ? listed.credentials : [];
          if (creds.length === 1 && creds[0]?.id) {
            credId = creds[0].id;
          }
        }
        if (credId) {
          const loginOpts = opts?.timeout_ms !== undefined ? { timeout_ms: opts.timeout_ms } : {};
          await this.auth.login(credId, loginOpts);
          st = await this.authState();
          if (st && st.authenticated) {
            return { ok: true, already_authenticated: false, logged_in: true, credential_id: credId, ...st };
          }
        }
      }
      if ((!st || !st.authenticated) && opts?.handoff !== false) {
        const kindMap = {
          captcha_required: "captcha",
          mfa_required: "mfa",
          login_required: "auth",
        };
        const kind = opts?.kind || kindMap[st?.state] || "general";
        await orbit.handOff(opts?.reason || st?.reason || "Authentication required", { kind, tab: this.id });
        const ctrl = await orbit.waitForControl(opts);
        if (!ctrl || !ctrl.resumed) {
          return { ok: false, resumed: false, ...(st || {}), control: ctrl };
        }
        st = await this.authState();
        return { ok: Boolean(st?.authenticated), already_authenticated: false, handed_off: true, ...(st || {}) };
      }
      return { ok: false, already_authenticated: false, ...(st || {}) };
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

  let _locSeq = 0;

  // Runs in the page (serialized by page.eval): evaluates a chain of locator
  // segments [{ expr, filters, index }, ...] in DOM order.
  // mode: "mark" tags list[0] with data-orbit-loc and returns its css selector (or null).
  // mode: "read" reads from the full matched list without throwing on empty sets.
  function _evalLocatorChain(arg) {
    const collapse = (t) => String(t ?? "").replace(/\s+/g, " ").trim();
    const low = (t) => collapse(t).toLowerCase();
    const visible = (el) => {
      if (!el?.isConnected || !el.getClientRects().length) return false;
      const st = getComputedStyle(el);
      return st.visibility !== "hidden" && st.display !== "none";
    };
    const implicit = {
      button: "button, input[type=button], input[type=submit], input[type=reset]",
      link: "a[href]",
      textbox: "input:not([type]), input[type=text], input[type=email], input[type=search], input[type=tel], input[type=url], input[type=password], input[type=number], textarea, [contenteditable=true]",
      checkbox: "input[type=checkbox]", radio: "input[type=radio]", combobox: "select",
      heading: "h1, h2, h3, h4, h5, h6", listitem: "li", row: "tr", cell: "td", img: "img", option: "option",
    };
    const accName = (el) => collapse(el.getAttribute("aria-label")
      || el.labels?.[0]?.textContent
      || el.getAttribute("alt") || el.getAttribute("title") || el.textContent || el.value || el.getAttribute("placeholder"));
    const matchesFilter = (el, f) => {
      const raw = el.innerText || el.textContent || "";
      return f.source !== undefined ? new RegExp(f.source, f.flags || "").test(raw) : low(raw).includes(low(f.text));
    };
    const queryText = (scope, rawText) => {
      const q = rawText.match(/^"(.*)"$/);
      const want = low(q ? q[1] : rawText);
      const hit = (el) => (q ? low(el.textContent) === want : low(el.textContent).includes(want));
      const base = scope === document && document.body ? document.body : scope;
      return Array.from(base.querySelectorAll("*")).filter((el) =>
        !/^(SCRIPT|STYLE|HEAD|TITLE)$/.test(el.tagName) && hit(el) && !Array.from(el.children).some(hit));
    };
    const queryRole = (scope, rawRole) => {
      const m = rawRole.match(/^([a-z]+)(?:\[name=(["']?)(.*)\2\])?$/);
      if (!m) return [];
      const sel = (implicit[m[1]] ? implicit[m[1]] + ", " : "") + `[role=${m[1]}]`;
      const found = Array.from(new Set(scope.querySelectorAll(sel)));
      return m[3] !== undefined ? found.filter((el) => low(accName(el)) === low(m[3])) : found;
    };
    const queryIn = (root, expr) => {
      const scope = root || document;
      if (expr.startsWith("css:")) return Array.from(scope.querySelectorAll(expr.slice(4)));
      if (expr.startsWith("text=")) return queryText(scope, expr.slice(5));
      if (expr.startsWith("role:")) return queryRole(scope, expr.slice(5));
      if (expr.startsWith("href:")) {
        const want = expr.slice(5).toLowerCase();
        return Array.from(scope.querySelectorAll("a[href]")).filter((a) => (a.getAttribute("href") || "").toLowerCase().includes(want));
      }
      return Array.from(scope.querySelectorAll(expr));
    };
    const applySeg = (roots, seg) => {
      let next = Array.from(new Set(roots.flatMap((root) => queryIn(root, seg.expr))));
      const filters = Array.isArray(seg.filters) ? seg.filters : [];
      if (filters.length > 0) {
        next = next.filter(visible).filter((el) => filters.every((f) => matchesFilter(el, f)));
      }
      if (seg.index !== undefined && seg.index !== null) {
        const idx = seg.index < 0 ? next.length + seg.index : seg.index;
        return next[idx] ? [next[idx]] : [];
      }
      return next;
    };
    const segments = Array.isArray(arg.chain) && arg.chain.length
      ? arg.chain
      : [{ expr: arg.expr, filters: arg.filters || [], index: arg.nth }];
    const list = segments.reduce(applySeg, [document]);
    if (arg.mode === "mark") {
      const hit = list[0];
      if (!hit) return null;
      hit.dataset.orbitLoc = arg.token;
      return `css:[data-orbit-loc="${arg.token}"]`;
    }
    const el = list[0];
    const readers = {
      count: () => list.length,
      visibleCount: () => list.filter(visible).length,
      allTextContents: () => list.map((node) => node.textContent),
      allInnerTexts: () => list.map((node) => node.innerText),
      isVisible: () => Boolean(el) && visible(el),
      textContent: () => el?.textContent ?? null,
      innerText: () => el?.innerText ?? null,
      inputValue: () => el?.value ?? null,
      getAttribute: () => el?.getAttribute(arg.attr) ?? null,
      isChecked: () => el ? Boolean(el.checked) || el.getAttribute("aria-checked") === "true" : null,
      isEnabled: () => el ? !el.disabled : null,
    };
    return readers[arg.what]?.() ?? null;
  }

  // Runs in the page (serialized by page.eval): resolves a combobox or
  // autocomplete option, scoping to the trigger's associated listbox(es) when
  // available and preferring exact match over partial match.
  function _resolveComboboxOption(arg) {
    const collapse = (t) => String(t ?? "").replace(/\s+/g, " ").trim();
    const low = (t) => collapse(t).toLowerCase();
    const visible = (el) => {
      const st = el?.isConnected && el.getClientRects().length ? getComputedStyle(el) : null;
      return Boolean(st && st.visibility !== "hidden" && st.display !== "none");
    };
    const collectOptions = (root) => Array.from(root.querySelectorAll("[role=option]")).filter(visible);
    const getIds = (el) => ["aria-controls", "aria-owns"].flatMap((a) => (el?.getAttribute?.(a) || "").split(/\s+/).filter(Boolean));
    const raw = arg?.triggerLocator;
    const sel = raw && raw.startsWith("css:") ? raw.slice(4) : raw;
    let trigger = null;
    if (sel) {
      try { trigger = document.querySelector(sel); } catch (_) { trigger = null; }
    }
    const ids = trigger ? Array.from(new Set([...getIds(trigger), ...getIds(trigger.closest?.("[role=combobox]"))])) : [];
    const listboxes = ids.map((id) => document.getElementById(id)).filter(Boolean);
    if (ids.length > 0 && listboxes.length === 0) {
      return { pending: true, error: "controlled listbox not mounted" };
    }
    const options = ids.length > 0 ? Array.from(new Set(listboxes.flatMap(collectOptions))) : collectOptions(document);
    if (options.length === 0) {
      return { pending: true, error: `no option "${arg?.value}"` };
    }
    const want = low(arg?.value);
    const labelOf = (el) => collapse(el.innerText || el.textContent || "");
    const describe = (list) => list.slice(0, 5).map((el) => JSON.stringify(labelOf(el))).join(", ");
    const pick = (matches, label) => {
      if (matches.length === 1) {
        matches[0].dataset.orbitLoc = arg.token;
        return { locator: `css:[data-orbit-loc="${arg.token}"]` };
      }
      return matches.length > 1 ? { error: `ambiguous ${label} "${arg?.value}" (${matches.length} matches: ${describe(matches)})` } : null;
    };
    const exact = options.filter((el) => low(labelOf(el)) === want);
    const partial = options.filter((el) => low(labelOf(el)).includes(want));
    return pick(exact, "exact match for option") || pick(partial, "option") || { error: `no option "${arg?.value}"` };
  }

  function _applySegTextFilter(seg, filter) {
    if (typeof filter === "string") {
      if (seg.expr === "css:button") { seg.expr = `role:button[name=${JSON.stringify(filter)}]`; return; }
      if (seg.expr === "css:a") { seg.expr = `role:link[name=${JSON.stringify(filter)}]`; return; }
    }
    seg.filters.push(filter);
  }

  function _buildSeg(expr, rawOpts, nth, filters = []) {
    const seg = { expr, filters: Array.isArray(filters) ? [...filters] : [], index: nth };
    if (seg.expr.startsWith("css:")) {
      const tf = _parseTextFilter(seg.expr.slice(4));
      if (tf) {
        seg.expr = "css:" + tf.base;
        seg.filters.push(tf.text);
      }
    }
    const optFilter = rawOpts.hasText !== undefined ? rawOpts.hasText : rawOpts.name;
    if (optFilter !== undefined) _applySegTextFilter(seg, optFilter);
    return seg;
  }

  class Locator {
    constructor(page, exprOrChain, opts = {}, nth = undefined, filters = []) {
      this.page = page;
      const rawOpts = opts && typeof opts === "object" ? opts : {};
      const { hasText, name, ...restOpts } = rawOpts;
      this.opts = restOpts;
      if (Array.isArray(exprOrChain)) {
        this._chain = exprOrChain.map((s) => ({ expr: s.expr, filters: [...s.filters], index: s.index }));
      } else {
        this._chain = [_buildSeg(exprOrChain, rawOpts, nth, filters)];
      }
    }
    get _last() { return this._chain.at(-1); }
    get expr() { return this._last.expr; }
    set expr(v) { this._last.expr = v; }
    get index() { return this._last.index; }
    set index(v) { this._last.index = v; }
    get _filters() { return this._last.filters; }
    set _filters(v) { this._last.filters = v; }
    _applyTextFilter(filter) {
      _applySegTextFilter(this._last, filter);
    }
    _isSimple() {
      return (
        this._chain.length === 1 &&
        this._chain[0].filters.length === 0 &&
        (this._chain[0].index === undefined || this._chain[0].index === null)
      );
    }
    _serializedChain() {
      return this._chain.map((s) => ({
        expr: s.expr,
        filters: s.filters.map((f) => (f instanceof RegExp ? { source: f.source, flags: f.flags } : { text: String(f) })),
        ...(s.index !== undefined && s.index !== null ? { index: s.index } : {}),
      }));
    }
    _describeChain() {
      return this._chain.map((s) => {
        const fs = s.filters.map((f) => (f instanceof RegExp ? `/${f.source}/` : JSON.stringify(String(f))));
        return fs.length ? `${s.expr} with text ${fs.join(", ")}` : s.expr;
      }).join(" >> ");
    }
    _cloneChain() {
      return this._chain.map((s) => ({ expr: s.expr, filters: [...s.filters], index: s.index }));
    }
    // What the click/type tools take: a label, chain or text-filtered selector is found (and marked) in the page first.
    async _target() {
      if (!this._isSimple()) {
        const chain = this._serializedChain();
        const locator = await this.page.eval(_evalLocatorChain, {
          chain,
          mode: "mark",
          token: "loc" + (++_locSeq),
        });
        if (!locator) throw new Error(`No visible element matching ${this._describeChain()}`);
        return { locator };
      }
      const expr = this.expr;
      if (expr.startsWith("label=")) {
        const label = expr.slice(6);
        const res = await this.page.eval(_resolveFormFields, {
          fields: [[label, true]], submit: null, token: "l" + Date.now().toString(36),
        });
        const hit = res && res.fields && res.fields[label];
        if (!hit) throw new Error(`No field labelled "${label}"`);
        return { locator: hit.locator };
      }
      if (_isRef(expr)) return { ref: _normRef(expr) };
      return { locator: expr, ...(this.index !== undefined ? { nth: this.index } : {}) };
    }
    async _act(tool, extra = {}, callOpts = {}) {
      return _call(tool, { tab: this.page.id, ...this.opts, ...callOpts, ...(await this._target()), ...extra });
    }
    async _read(what, attr) {
      if (!this._isSimple()) {
        return this.page.eval(_evalLocatorChain, {
          chain: this._serializedChain(),
          mode: "read",
          what,
          attr,
        });
      }
      const expr = this.expr;
      if (_isRef(expr)) throw new Error("A ref cannot be read this way; use page.eval");
      if (expr.startsWith("label=")) {
        const t = await this._target();
        return this.page.eval(_evalLocatorChain, { expr: t.locator, mode: "read", what, attr });
      }
      return this.page.eval(_evalLocatorChain, { expr, mode: "read", what, attr, nth: this.index });
    }
    locator(sub, opts = {}) {
      const rawOpts = opts && typeof opts === "object" ? opts : {};
      const { hasText, name, ...restOpts } = rawOpts;
      const chain = this._cloneChain();
      chain.push(_buildSeg(_locExpr(sub), rawOpts, undefined, []));
      return new Locator(this.page, chain, { ...this.opts, ...restOpts });
    }
    filter(opts = {}) {
      const raw = opts && typeof opts === "object" ? opts : {};
      const chain = this._cloneChain();
      const last = chain.at(-1);
      const optFilter = raw.hasText !== undefined ? raw.hasText : raw.name;
      if (optFilter !== undefined) _applySegTextFilter(last, optFilter);
      return new Locator(this.page, chain, this.opts);
    }
    nth(i) {
      const chain = this._cloneChain();
      chain.at(-1).index = i;
      return new Locator(this.page, chain, this.opts);
    }
    first() { return this.nth(0); }
    last() { return this.nth(-1); }
    async click(o = {}) {
      return _click(this.page, await this._target(), { ...this.opts, ...o });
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
      const idx = this._chain.at(-1)?.index;
      const indexed = idx !== undefined && idx !== null;
      const n = await this.count();
      if (indexed) return n > 0 ? [this] : [];
      return Array.from({ length: n }, (_, i) => this.nth(i));
    }
    async waitFor(o = {}) {
      const hidden = o.state === "hidden" || o.state === "detached";
      if (!this._isSimple()) {
        const probe = `(a) => (${_evalLocatorChain.toString()})(a) ${hidden ? "=== 0" : "> 0"}`;
        return this.page.waitForFunction(probe, { chain: this._serializedChain(), mode: "read", what: "visibleCount" }, o.timeout ?? o.timeoutMs ?? o.timeout_ms);
      }
      const t = await this._target();
      if (t.ref) return { ok: true };
      if (t.locator.startsWith("css:")) return this.page.waitForSelector(t.locator.slice(4), { ...this.opts, ...o });
      const probe = `(a) => (${_evalLocatorChain.toString()})(a) ${hidden ? "=== 0" : "> 0"}`;
      return this.page.waitForFunction(probe, { expr: t.locator, mode: "read", what: "visibleCount" }, o.timeout ?? o.timeoutMs ?? o.timeout_ms);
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
        if (opts.kind !== undefined && opts.kind !== null) {
          params.kind = String(opts.kind);
        }
        if (opts.tab !== undefined && opts.tab !== null) {
          params.tab = opts.tab instanceof Page ? opts.tab.id : String(opts.tab);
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

    waitForControl(timeoutOrOpts) {
      const params = {};
      if (typeof timeoutOrOpts === "number") {
        params.timeout_ms = timeoutOrOpts;
      } else if (timeoutOrOpts && typeof timeoutOrOpts === "object") {
        if (timeoutOrOpts.max_checks !== undefined) params.max_checks = timeoutOrOpts.max_checks;
        if (timeoutOrOpts.poll_interval_ms !== undefined) params.poll_interval_ms = timeoutOrOpts.poll_interval_ms;
        if (timeoutOrOpts.timeout_ms !== undefined) params.timeout_ms = timeoutOrOpts.timeout_ms;
      }
      return _call("wait_for_control", params);
    },

    async release(summaryOrOpts) {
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
      const res = await _call("release", params);
      _actions = undefined;
      return res;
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
          ...(o.kind ? { kind: String(o.kind) } : {}),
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

    deliver(url, payload, opts = {}) {
      const o = opts ?? {};
      const raw = __orbit_deliver(JSON.stringify({
        url: String(url),
        payload: payload ?? null,
        headers: o.headers,
        secret: o.secret,
        timeout_ms: o.timeout_ms,
        max_retries: o.max_retries,
      }));
      let res;
      try {
        res = JSON.parse(raw);
      } catch (err) {
        throw new Error(`orbit.deliver returned invalid JSON: ${err}`);
      }
      if (!res || !res.ok) {
        throw new Error((res && res.error) ? String(res.error) : "orbit.deliver failed");
      }
      return res.value;
    },

    cookiesDomains(opts = {}) {
      const o = typeof opts === "string" ? { domain: opts } : (opts ?? {});
      return _call("cookies", { action: "domains", ...o });
    },

    async context(opts = {}) {
      const o = typeof opts === "string" ? { domain: opts } : (opts ?? {});
      const [spacesRes, domainsRes, vaultRes] = await Promise.all([
        this.spaces().catch(() => null),
        this.cookiesDomains(o).catch(() => null),
        this.auth.list(o).catch(() => null),
      ]);
      const spaces = Array.isArray(spacesRes?.spaces)
        ? spacesRes.spaces
        : (Array.isArray(spacesRes) ? spacesRes : []);
      const profiles = Array.isArray(spacesRes?.profiles)
        ? spacesRes.profiles
        : Array.from(new Set(spaces.map((s) => s?.profile).filter(Boolean)));
      const domains = Array.isArray(domainsRes?.domains)
        ? domainsRes.domains
        : (Array.isArray(domainsRes) ? domainsRes : []);
      const vault = vaultRes ?? { vault_available: false, credentials: [] };
      return { spaces, profiles, domains, vault };
    },

    auth: {
      list(opts = {}) {
        const o = typeof opts === "string" ? { domain: opts } : (opts ?? {});
        return _call("auth", { action: "list", ...o });
      },
      status() {
        return _call("auth", { action: "status" });
      },
    },

    async collect(urlOrUrls, opts = {}) {
      const urls = Array.isArray(urlOrUrls) ? urlOrUrls.map(String) : [String(urlOrUrls)];
      const o = opts ?? {};
      const mode = String(o.mode || "auto");
      const authMode = String(o.auth || "detect");
      const items = [];
      for (const targetUrl of urls) {
        const openOpts = { new_tab: true };
        if (o.profile !== undefined) openOpts.profile = o.profile;
        if (o.profile_mode !== undefined) openOpts.profile_mode = o.profile_mode;
        if (o.source_space_id !== undefined) openOpts.source_space_id = o.source_space_id;
        if (o.vault !== undefined) openOpts.vault = o.vault;
        const p = await this.open(targetUrl, openOpts);
        try {
          const auth = authMode === "handoff"
            ? await p.ensureAuth(o)
            : await p.authState();
          let data;
          if (mode === "apis") {
            data = { apis: await p.apis() };
          } else if (mode === "fetch") {
            const r = await p.fetch(targetUrl);
            data = { fetch: { status: r.status, ok: r.ok, url: r.url, body: r.body } };
          } else if (mode === "page") {
            const [text, describe, collections] = await Promise.all([
              p.read(),
              p.describe().catch(() => null),
              p.collections().catch(() => null),
            ]);
            data = { text, describe, collections };
          } else {
            const [text, collections, apis] = await Promise.all([
              p.read(),
              p.collections().catch(() => null),
              p.apis().catch(() => null),
            ]);
            data = { text, collections, apis };
          }
          items.push({
            url: p.url || targetUrl,
            title: p.title || "",
            auth,
            ...data,
          });
        } finally {
          if (!o.keep_open) {
            await p.close().catch(() => {});
          }
        }
      }
      const result = { ok: true, mode, count: items.length, items };
      if (o.deliver && o.deliver.url) {
        result.delivery = this.deliver(o.deliver.url, result, o.deliver);
      }
      return result;
    },
  };
})();
