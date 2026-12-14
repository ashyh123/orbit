#![cfg(feature = "script")]

use serde_json::{json, Value};

const SDK_JS: &str = include_str!("../src/script/sdk.js");

fn run_sdk_script(setup_js: &str, test_js: &str) -> (Value, Value) {
    let rt = rquickjs::Runtime::new().unwrap();
    let ctx = rquickjs::Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        ctx.eval::<(), _>(
            r#"
            globalThis.__calls = [];
            globalThis.__err = "";
            globalThis.__res = null;
            globalThis.__orbit_sleep = function(id) { __orbit_resolve(id, ""); };
            globalThis.__orbit_log = function() {};
            globalThis.__orbit_fs = function() { return '{"ok":true}'; };
            globalThis.__orbit_skill = function() { return '{"ok":true,"value":{}}'; };
            globalThis.__orbit_env = function() { return undefined; };
            globalThis.__orbit_cwd = function() { return "/"; };
            "#,
        )
        .unwrap();
        ctx.eval::<(), _>(setup_js).unwrap();
        ctx.eval::<(), _>(SDK_JS).unwrap();
        ctx.eval::<(), _>(test_js).unwrap();
    });
    ctx.with(|ctx| ctx.drain_jobs()).unwrap();
    ctx.with(|ctx| {
        let err = ctx
            .eval::<String, _>("String(globalThis.__err || '')")
            .unwrap();
        assert_eq!(err, "", "unexpected async JS error: {err}");
        let res: Value = serde_json::from_str(
            &ctx.eval::<String, _>("JSON.stringify(globalThis.__res)")
                .unwrap(),
        )
        .unwrap();
        let calls: Value = serde_json::from_str(
            &ctx.eval::<String, _>("JSON.stringify(globalThis.__calls)")
                .unwrap(),
        )
        .unwrap();
        (res, calls)
    })
}

const MOCK_DOM_JS: &str = r##"
function makeEl(tag, attrs = {}, children = [], text = "") {
  const el = {
    tagName: tag.toUpperCase(),
    _attrs: { ...attrs },
    children: [],
    parentElement: null,
    isConnected: true,
    _text: text,
    _hidden: attrs["data-hidden"] === "true",
    disabled: Boolean(attrs.disabled),
    willValidate: Boolean(attrs.willValidate),
    validity: attrs.validity || { valid: true },
    validationMessage: attrs.validationMessage || "",
    labels: attrs.labels || [],
    name: attrs.name || "",
    value: attrs.value || "",
    type: attrs.type || "",
    get id() { return this._attrs.id || ""; },
    get textContent() {
      if (this._text) return this._text;
      return this.children.map((c) => c.textContent).join(" ");
    },
    get innerText() {
      return this.textContent;
    },
    getAttribute(k) {
      return Object.prototype.hasOwnProperty.call(this._attrs, k) ? String(this._attrs[k]) : null;
    },
    setAttribute(k, v) {
      this._attrs[k] = String(v);
    },
    removeAttribute(k) {
      delete this._attrs[k];
    },
    hasAttribute(k) {
      return Object.prototype.hasOwnProperty.call(this._attrs, k);
    },
    getClientRects() {
      return this._hidden ? [] : [{ width: 10, height: 10 }];
    },
    closest(sel) {
      let cur = this;
      while (cur) {
        if (matchesSimple(cur, sel)) return cur;
        cur = cur.parentElement;
      }
      return null;
    },
    querySelectorAll(sel) {
      return queryAllIn(this, sel);
    },
    querySelector(sel) {
      return queryAllIn(this, sel)[0] || null;
    },
  };
  for (const ch of children) {
    ch.parentElement = el;
    el.children.push(ch);
  }
  return el;
}

function matchesSimple(el, sel) {
  let s = sel.trim();
  if (!s) return false;
  if (s === "*") return true;
  if (s.startsWith("#")) return el.getAttribute("id") === s.slice(1);
  if (s.startsWith(".")) {
    const cls = (el.getAttribute("class") || "").split(/\s+/);
    return cls.includes(s.slice(1));
  }
  const attrParts = [];
  s = s.replace(/\[([a-zA-Z0-9_-]+)(?:=["']?([^"'\]]+)["']?)?\]/g, (_, k, v) => {
    attrParts.push([k, v]);
    return "";
  });
  if (s) {
    const tagClass = s.match(/^([a-zA-Z0-9]+)\.([a-zA-Z0-9_-]+)$/);
    if (tagClass) {
      const cls = (el.getAttribute("class") || "").split(/\s+/);
      if (el.tagName !== tagClass[1].toUpperCase() || !cls.includes(tagClass[2])) return false;
    } else if (el.tagName !== s.toUpperCase()) {
      return false;
    }
  }
  for (const [k, v] of attrParts) {
    if (v === undefined) {
      if (!el.hasAttribute(k)) return false;
    } else if (el.getAttribute(k) !== v) {
      return false;
    }
  }
  return true;
}

function matchesSelectorList(el, sel) {
  return sel.split(",").some((part) => matchesSimple(el, part));
}

function queryAllIn(root, sel) {
  const out = [];
  const walk = (node) => {
    for (const ch of node.children || []) {
      if (matchesSelectorList(ch, sel)) out.push(ch);
      walk(ch);
    }
  };
  walk(root);
  return out;
}

function installDoc(rootChildren, opts = {}) {
  const body = makeEl("body", {}, rootChildren);
  globalThis.getComputedStyle = (el) => ({
    visibility: el && el._hidden ? "hidden" : "visible",
    display: el && el._hidden ? "none" : "block",
  });
  globalThis.location = { href: opts.url || "https://example.com/start" };
  globalThis.document = {
    title: opts.title || "Test Page",
    body,
    querySelectorAll: (sel) => queryAllIn(body, sel),
    querySelector: (sel) => queryAllIn(body, sel)[0] || null,
    getElementById: (id) => queryAllIn(body, "#" + id)[0] || null,
  };
}
"##;

#[test]
fn default_click_makes_zero_extra_eval_calls() {
    let setup = r#"
    globalThis.__orbit_start = function(id, method, argsJson) {
        const args = JSON.parse(argsJson);
        __calls.push({ method, args });
        __orbit_resolve(id, JSON.stringify({ ok: true, text: "Clicked e1." }));
    };
    "#;
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.click("e1");
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(setup, test);
    assert_eq!(res["ok"], true);
    assert!(
        res.get("changes").is_none(),
        "default click must not attach changes"
    );
    let arr = calls.as_array().unwrap();
    assert_eq!(arr.len(), 1, "expected exactly 1 call, got {arr:?}");
    assert_eq!(arr[0]["method"], "click");
    assert!(arr[0]["args"].get("changes").is_none());
}

#[test]
fn click_with_changes_reports_ui_deltas() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        let step = 0;
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            if (method === "eval") {{
                const out = (0, eval)(args.expression);
                __orbit_resolve(id, JSON.stringify({{ value: out }}));
                return;
            }}
            if (method === "click") {{
                step++;
                installDoc([
                    makeEl("h1", {{}}, [], "Schedule"),
                    makeEl("h2", {{}}, [], "Available Slots"),
                    makeEl("button", {{ role: "tab", "aria-selected": "false" }}, [], "Details"),
                    makeEl("button", {{ role: "tab", "aria-selected": "true" }}, [], "Times"),
                    makeEl("button", {{ id: "submit" }}, [], "Continue"),
                    makeEl("button", {{ id: "slot1" }}, [], "10:00 AM"),
                    makeEl("div", {{ role: "option" }}, [], "Morning"),
                ], {{ url: "https://example.com/times", title: "Times" }});
                __orbit_resolve(id, JSON.stringify({{ ok: true, text: "Clicked e1." }}));
                return;
            }}
            __orbit_resolve(id, JSON.stringify({{ ok: true }}));
        }};
        installDoc([
            makeEl("h1", {{}}, [], "Schedule"),
            makeEl("button", {{ role: "tab", "aria-selected": "true" }}, [], "Details"),
            makeEl("button", {{ id: "submit", disabled: true }}, [], "Continue"),
        ], {{ url: "https://example.com/details", title: "Details" }});
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.click("e1", { changes: true });
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(&setup, test);
    let delta = &res["changes"];
    assert_eq!(delta["changed"], true);
    assert_eq!(
        delta["url"],
        json!({ "from": "https://example.com/details", "to": "https://example.com/times" })
    );
    assert_eq!(delta["enabled"], json!(["Continue"]));
    assert_eq!(delta["appeared_buttons"], json!(["10:00 AM"]));
    assert_eq!(delta["appeared_options"], json!(["Morning"]));
    assert_eq!(delta["active_tab"], "Times");
    assert_eq!(delta["headings"], json!(["Available Slots"]));
    assert!(delta.get("alerts").is_none());
    assert!(delta.get("errors").is_none());

    let arr = calls.as_array().unwrap();
    let click_call = arr.iter().find(|c| c["method"] == "click").unwrap();
    assert!(
        click_call["args"].get("changes").is_none(),
        "changes option must not leak into click RPC args"
    );
}

#[test]
fn changes_method_tracks_errors_alerts_dialogs_and_noop() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            if (method === "eval") {{
                const out = (0, eval)(args.expression);
                __orbit_resolve(id, JSON.stringify({{ value: out }}));
                return;
            }}
            __orbit_resolve(id, JSON.stringify({{ ok: true }}));
        }};
        installDoc([
            makeEl("h1", {{}}, [], "Checkout"),
            makeEl("button", {{ id: "pay" }}, [], "Pay"),
        ], {{ url: "https://example.com/checkout" }});
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        const first = await p.changes();
        const noop = await p.changes();

        installDoc([
            makeEl("h1", {}, [], "Checkout"),
            makeEl("input", {
                name: "email",
                willValidate: true,
                validity: { valid: false },
                validationMessage: "Enter a valid email",
                labels: [{ innerText: "Email" }],
            }),
            makeEl("div", { class: "field-error" }, [], "Card declined"),
            makeEl("div", { role: "alert" }, [], "Please fix errors"),
            makeEl("dialog", { open: "", "aria-label": "Confirm Payment" }),
            makeEl("button", { id: "pay", disabled: true }, [], "Pay"),
        ], { url: "https://example.com/checkout" });
        const withErr = await p.changes();

        installDoc([
            makeEl("h1", {}, [], "Checkout"),
            makeEl("button", { id: "pay" }, [], "Pay"),
        ], { url: "https://example.com/checkout" });
        const cleared = await p.changes();

        globalThis.__res = { first, noop, withErr, cleared };
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, _) = run_sdk_script(&setup, test);

    assert_eq!(res["first"], json!({ "changed": false, "baseline": true }));
    assert_eq!(res["noop"], json!({ "changed": false }));
    assert_eq!(res["noop"].as_object().unwrap().len(), 1);

    let with_err = &res["withErr"];
    assert_eq!(with_err["changed"], true);
    assert_eq!(
        with_err["errors"],
        json!(["Email: Enter a valid email", "Card declined"])
    );
    assert_eq!(with_err["alerts"], json!(["Please fix errors"]));
    assert_eq!(with_err["dialogs_opened"], json!(["Confirm Payment"]));
    assert_eq!(with_err["disabled"], json!(["Pay"]));

    let cleared = &res["cleared"];
    assert_eq!(cleared["changed"], true);
    assert_eq!(
        cleared["cleared_errors"],
        json!(["Email: Enter a valid email", "Card declined"])
    );
    assert_eq!(cleared["dialogs_closed"], json!(["Confirm Payment"]));
    assert_eq!(cleared["enabled"], json!(["Pay"]));
}

#[test]
fn navigate_clears_last_state_baseline() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            if (method === "eval") {{
                const out = (0, eval)(args.expression);
                __orbit_resolve(id, JSON.stringify({{ value: out }}));
                return;
            }}
            __orbit_resolve(id, JSON.stringify({{ ok: true, url: args.url || "https://example.com/new" }}));
        }};
        installDoc([makeEl("h1", {{}}, [], "Page 1")], {{ url: "https://example.com/1" }});
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        const first = await p.changes();
        await p.goto("https://example.com/2");
        installDoc([makeEl("h1", {}, [], "Page 2")], { url: "https://example.com/2" });
        const afterNav = await p.changes();
        globalThis.__res = { first, afterNav };
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, _) = run_sdk_script(&setup, test);
    assert_eq!(res["first"], json!({ "changed": false, "baseline": true }));
    assert_eq!(
        res["afterNav"],
        json!({ "changed": false, "baseline": true })
    );
}

#[test]
fn fill_submit_piggybacks_state_with_zero_extra_eval_calls() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            if (method === "eval") {{
                const code = args.expression || "";
                if (code.includes("_resolveFormFields")) {{
                    const out = (0, eval)(code);
                    __orbit_resolve(id, JSON.stringify({{ value: out }}));
                    return;
                }}
                if (code.includes("_formFeedback")) {{
                    // Simulate submit result updating the page
                    installDoc([
                        makeEl("h1", {{}}, [], "Saved"),
                        makeEl("div", {{ role: "status" }}, [], "Profile updated"),
                        makeEl("button", {{ id: "save" }}, [], "Save"),
                    ], {{ url: "https://example.com/saved" }});
                    const out = (0, eval)(code);
                    __orbit_resolve(id, JSON.stringify({{ value: out }}));
                    return;
                }}
                __orbit_resolve(id, JSON.stringify({{ value: null }}));
                return;
            }}
            if (method === "batch") {{
                __orbit_resolve(id, JSON.stringify({{
                    ok: true,
                    steps: [{{ ok: true }}, {{ ok: true }}],
                    text: "Done.",
                }}));
                return;
            }}
            if (method === "wait") {{
                __orbit_resolve(id, JSON.stringify({{ ok: true }}));
                return;
            }}
            __orbit_resolve(id, JSON.stringify({{ ok: true }}));
        }};
        installDoc([
            makeEl("h1", {{}}, [], "Profile"),
            makeEl("input", {{ id: "email", name: "email", "aria-label": "Email", type: "text" }}),
            makeEl("button", {{ id: "save" }}, [], "Save"),
        ], {{ url: "https://example.com/profile" }});
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.fill({ "Email": "a@b.com" }, { submit: "Save" });
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(&setup, test);
    assert_eq!(res["ok"], true);
    assert_eq!(res["submitted"], true);
    assert_eq!(res["filled"], json!(["Email"]));
    assert_eq!(res["status"], json!(["Profile updated"]));
    assert_eq!(res["changes"]["changed"], true);
    assert_eq!(
        res["changes"]["url"],
        json!({ "from": "https://example.com/profile", "to": "https://example.com/saved" })
    );
    assert_eq!(res["changes"]["alerts"], json!(["Profile updated"]));
    assert_eq!(res["changes"]["headings"], json!(["Saved"]));

    let arr = calls.as_array().unwrap();
    let eval_count = arr.iter().filter(|c| c["method"] == "eval").count();
    assert_eq!(
        eval_count, 2,
        "fill({{ submit }}) must only make 2 eval calls (zero extra round-trips), got {eval_count}"
    );
}
