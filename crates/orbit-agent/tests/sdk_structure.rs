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
function makeEl(tag, attrs = {}, children = [], text = "", props = {}) {
  const el = {
    tagName: tag.toUpperCase(),
    _attrs: { ...attrs },
    children: [],
    parentElement: null,
    isConnected: true,
    _text: text,
    _hidden: attrs["data-hidden"] === "true",
    get id() { return this._attrs.id || ""; },
    get type() { return props.type !== undefined ? props.type : (this._attrs.type || ""); },
    get name() { return props.name !== undefined ? props.name : (this._attrs.name || ""); },
    get value() { return props.value !== undefined ? props.value : (this._attrs.value || ""); },
    get required() { return props.required !== undefined ? Boolean(props.required) : Object.prototype.hasOwnProperty.call(this._attrs, "required"); },
    get disabled() { return props.disabled !== undefined ? Boolean(props.disabled) : Object.prototype.hasOwnProperty.call(this._attrs, "disabled"); },
    get checked() { return props.checked !== undefined ? Boolean(props.checked) : Object.prototype.hasOwnProperty.call(this._attrs, "checked"); },
    get open() { return props.open !== undefined ? Boolean(props.open) : Object.prototype.hasOwnProperty.call(this._attrs, "open"); },
    get willValidate() { return Boolean(props.willValidate); },
    get validity() { return props.validity || { valid: true }; },
    get validationMessage() { return props.validationMessage || ""; },
    get labels() { return props.labels || []; },
    get options() { return props.options || []; },
    get selectedOptions() { return props.selectedOptions || []; },
    get previousElementSibling() {
      if (!this.parentElement) return null;
      const sibs = this.parentElement.children;
      const idx = sibs.indexOf(this);
      return idx > 0 ? sibs[idx - 1] : null;
    },
    get textContent() {
      if (this._text) return this._text;
      return this.children.map((c) => c.textContent).join(" ");
    },
    get innerText() {
      return this.textContent;
    },
    getAttribute(k) {
      return Object.prototype.hasOwnProperty.call(this._attrs, k) ? this._attrs[k] : null;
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
    matches(sel) {
      return matchesSelectorList(this, sel);
    },
    cloneNode(deep) {
      const kids = deep ? this.children.map((c) => c.cloneNode(true)) : [];
      return makeEl(this.tagName, { ...this._attrs }, kids, this._text, { ...props });
    },
    remove() {
      if (!this.parentElement) return;
      const idx = this.parentElement.children.indexOf(this);
      if (idx >= 0) this.parentElement.children.splice(idx, 1);
      this.parentElement = null;
    },
    get dataset() {
      const target = this;
      return new Proxy({}, {
        get(_, key) {
          const attr = "data-" + String(key).replace(/([A-Z])/g, "-$1").toLowerCase();
          return target.getAttribute(attr) ?? undefined;
        },
        set(_, key, value) {
          const attr = "data-" + String(key).replace(/([A-Z])/g, "-$1").toLowerCase();
          target.setAttribute(attr, value);
          return true;
        },
      });
    },
    getClientRects() {
      return this._hidden ? [] : [{ width: 10, height: 10 }];
    },
    closest(sel) {
      let cur = this;
      while (cur) {
        if (matchesSelectorList(cur, sel)) return cur;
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
  const s = sel.trim();
  if (!s) return false;
  if (s === "*") return true;
  if (s.startsWith("#")) return el.getAttribute("id") === s.slice(1);
  if (s.startsWith(".")) {
    const cls = (el.getAttribute("class") || "").split(/\s+/);
    return cls.includes(s.slice(1));
  }
  const attrPresence = s.match(/^\[([a-zA-Z0-9_-]+)\]$/);
  if (attrPresence) {
    return el.hasAttribute(attrPresence[1]);
  }
  const attrExact = s.match(/^\[([a-zA-Z0-9_-]+)=["']?([^"'\]]+)["']?\]$/);
  if (attrExact) {
    return el.getAttribute(attrExact[1]) === attrExact[2];
  }
  const tagAttr = s.match(/^([a-zA-Z0-9]+)\[([a-zA-Z0-9_-]+)=["']?([^"'\]]+)["']?\]$/);
  if (tagAttr) {
    return el.tagName === tagAttr[1].toUpperCase() && el.getAttribute(tagAttr[2]) === tagAttr[3];
  }
  const tagClass = s.match(/^([a-zA-Z0-9]+)\.([a-zA-Z0-9_-]+)$/);
  if (tagClass) {
    const cls = (el.getAttribute("class") || "").split(/\s+/);
    return el.tagName === tagClass[1].toUpperCase() && cls.includes(tagClass[2]);
  }
  return el.tagName === s.toUpperCase();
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
  globalThis.location = { href: opts.url || "https://example.test/orders" };
  globalThis.document = {
    title: opts.title || "Orders Page",
    body,
    querySelectorAll: (sel) => queryAllIn(body, sel),
    querySelector: (sel) => queryAllIn(body, sel)[0] || null,
    getElementById: (id) => queryAllIn(body, "#" + id)[0] || null,
  };
}
"##;

#[test]
fn first_snapshot_appends_enriched_form_and_collection_inventory_in_one_eval() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        installDoc([
            makeEl("h1", {{}}, [], "Checkout & Orders"),
            makeEl("form", {{ id: "booking" }}, [
                makeEl("input", {{
                    id: "email",
                    type: "email",
                    name: "email",
                    "aria-label": "Email",
                    placeholder: "you@example.com",
                    required: "",
                    "aria-invalid": "true",
                }}, [], "", {{
                    type: "email",
                    name: "email",
                    value: "bad",
                    required: true,
                    willValidate: true,
                    validity: {{ valid: false }},
                    validationMessage: "Enter a valid email",
                }}),
                makeEl("input", {{
                    id: "code",
                    type: "text",
                    name: "code",
                    "aria-label": "Promo code",
                    placeholder: "SAVE10",
                    pattern: "[A-Z]{{6}}",
                }}, [], "", {{ type: "text", name: "code", value: "" }}),
                makeEl("input", {{
                    id: "name",
                    type: "text",
                    name: "name",
                    "aria-label": "Full name",
                    placeholder: "Full name",
                    required: "",
                }}, [], "", {{ type: "text", name: "name", value: "", required: true }}),
                makeEl("button", {{ id: "confirm", disabled: "" }}, [], "Confirm booking", {{ disabled: true }}),
            ]),
            makeEl("h2", {{}}, [], "Recent Orders"),
            makeEl("table", {{ id: "orders" }}, [
                makeEl("thead", {{}}, [
                    makeEl("tr", {{}}, [
                        makeEl("th", {{}}, [], "Order"),
                        makeEl("th", {{}}, [], "Status"),
                        makeEl("th", {{}}, [], "Action"),
                    ]),
                ]),
                makeEl("tbody", {{}}, [
                    makeEl("tr", {{}}, [
                        makeEl("td", {{}}, [], "ORD-1"),
                        makeEl("td", {{}}, [], "Paid"),
                        makeEl("td", {{}}, [makeEl("button", {{}}, [], "View")]),
                    ]),
                    makeEl("tr", {{}}, [
                        makeEl("td", {{}}, [], "ORD-2"),
                        makeEl("td", {{}}, [], "Pending"),
                        makeEl("td", {{}}, [makeEl("button", {{}}, [], "View")]),
                    ]),
                ]),
            ]),
            makeEl("nav", {{ "aria-label": "Pagination" }}, [
                makeEl("span", {{ "aria-current": "page" }}, [], "2"),
                makeEl("span", {{}}, [], "Page 2 of 5"),
                makeEl("a", {{ rel: "next", href: "/orders?page=3" }}, [], "Next"),
            ]),
            makeEl("script", {{ type: "application/ld+json" }}, [], JSON.stringify({{
                "@context": "https://schema.org",
                "@type": "Order",
                "orderNumber": "ORD-1"
            }})),
            makeEl("script", {{ type: "application/ld+json" }}, [], "{{not-valid-json"),
        ]);
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            let value = {{ ok: true }};
            if (method === "snapshot") {{
                value = {{ text: "Orders Page\nhttps://example.test/orders\n- textbox \"Email\" [ref=e1]" }};
            }} else if (method === "eval") {{
                value = {{ value: (0, eval)(args.expression) }};
            }}
            __orbit_resolve(id, JSON.stringify(value));
        }};
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        const first = await p.snapshot();
        const second = await p.snapshot();
        globalThis.__res = { first, second };
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(&setup, test);
    let first = res["first"].as_str().unwrap();
    let second = res["second"].as_str().unwrap();

    // Enriched form inventory assertions
    assert!(
        first.contains("Form fields"),
        "missing form inventory: {first}"
    );
    assert!(first.contains("required"), "missing required: {first}");
    assert!(
        first.contains("invalid (Enter a valid email)"),
        "missing invalid validationMessage: {first}"
    );
    assert!(
        first.contains("e.g. \"you@example.com\""),
        "missing placeholder hint: {first}"
    );
    assert!(
        first.contains("pattern [A-Z]{6}"),
        "missing pattern hint: {first}"
    );
    assert!(
        !first.contains("e.g. \"Full name\""),
        "redundant placeholder matching label should be omitted: {first}"
    );
    assert!(
        first.contains("\"Confirm booking\" (disabled)"),
        "missing disabled button marker: {first}"
    );

    // Collection inventory assertions
    assert!(
        first.contains("Tables — extract rows with await p.collections"),
        "missing table summary: {first}"
    );
    assert!(
        first.contains(
            "\"Recent Orders\" #orders (2 rows, cols: Order, Status, Action, row actions)"
        ),
        "unexpected table line: {first}"
    );
    assert!(
        first.contains("Pagination: current 2, next \"Next\", Page 2 of 5"),
        "unexpected pagination line: {first}"
    );
    assert!(
        first.contains("JSON-LD: Order"),
        "missing JSON-LD summary: {first}"
    );

    // Second snapshot on same URL must NOT repeat inventory
    assert!(!second.contains("Form fields"));
    assert!(!second.contains("Tables —"));

    // First snapshot must use exactly 1 eval call (and second uses 0)
    let eval_calls = calls
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["method"] == "eval")
        .count();
    assert_eq!(eval_calls, 1, "expected exactly 1 eval call, got {calls:?}");
}

#[test]
fn collections_extracts_rows_respecting_max_rows_pagination_and_survives_bad_jsonld() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        installDoc([
            makeEl("h2", {{}}, [], "Catalog"),
            makeEl("table", {{ id: "items" }}, [
                makeEl("thead", {{}}, [
                    makeEl("tr", {{}}, [
                        makeEl("th", {{}}, [], "SKU"),
                        makeEl("th", {{}}, [], "Name"),
                        makeEl("th", {{}}, [], "Price"),
                    ]),
                ]),
                makeEl("tbody", {{}}, [
                    makeEl("tr", {{}}, [makeEl("td", {{}}, [], "A1"), makeEl("td", {{}}, [], "Widget"), makeEl("td", {{}}, [], "$10")]),
                    makeEl("tr", {{}}, [makeEl("td", {{}}, [], "B2"), makeEl("td", {{}}, [], "Gadget"), makeEl("td", {{}}, [], "$20")]),
                    makeEl("tr", {{}}, [makeEl("td", {{}}, [], "C3"), makeEl("td", {{}}, [], "Gizmo"), makeEl("td", {{}}, [], "$30")]),
                ]),
            ]),
            makeEl("nav", {{ "aria-label": "Pagination" }}, [
                makeEl("span", {{ "aria-current": "page" }}, [], "1"),
                makeEl("a", {{ rel: "next", href: "/catalog?p=2" }}, [], "Next"),
            ]),
            makeEl("script", {{ type: "application/ld+json" }}, [], "{{broken"),
            makeEl("script", {{ type: "application/ld+json" }}, [], JSON.stringify({{
                "@graph": [
                    {{ "@type": "Product" }},
                    {{ "@type": "Product" }},
                    {{ "@type": "BreadcrumbList" }}
                ]
            }})),
        ]);
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            let value = {{ ok: true }};
            if (method === "eval") {{
                value = {{ value: (0, eval)(args.expression) }};
            }}
            __orbit_resolve(id, JSON.stringify(value));
        }};
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.collections({ maxRows: 2 });
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, _) = run_sdk_script(&setup, test);
    assert_eq!(res["tables"][0]["heading"], "Catalog");
    assert_eq!(res["tables"][0]["selector"], "#items");
    assert_eq!(res["tables"][0]["headers"], json!(["SKU", "Name", "Price"]));
    assert_eq!(res["tables"][0]["totalRows"], 3);
    assert_eq!(
        res["tables"][0]["rows"],
        json!([
            { "SKU": "A1", "Name": "Widget", "Price": "$10" },
            { "SKU": "B2", "Name": "Gadget", "Price": "$20" }
        ])
    );
    assert_eq!(res["pagination"]["current"], "1");
    assert_eq!(res["pagination"]["nextText"], "Next");
    assert_eq!(res["pagination"]["nextHref"], "/catalog?p=2");
    assert_eq!(
        res["jsonLd"],
        json!([
            { "type": "Product", "count": 2 },
            { "type": "BreadcrumbList", "count": 1 }
        ])
    );
}

#[test]
fn describe_returns_deterministic_structure_without_page_guessing() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        installDoc([
            makeEl("h1", {{}}, [], "Review Order"),
            makeEl("div", {{ role: "alert" }}, [], "Email is invalid"),
            makeEl("dialog", {{ open: "", "aria-label": "Confirm changes" }}, [
                makeEl("h2", {{}}, [], "Confirm changes"),
                makeEl("button", {{ id: "dlg-cancel" }}, [], "Cancel"),
            ], "", {{ open: true }}),
            makeEl("form", {{ id: "order-form" }}, [
                makeEl("input", {{
                    id: "email",
                    type: "email",
                    "aria-label": "Email",
                    required: "",
                    "aria-invalid": "true",
                }}, [], "", {{
                    type: "email",
                    value: "",
                    required: true,
                    willValidate: true,
                    validity: {{ valid: false }},
                    validationMessage: "Required",
                }}),
                makeEl("button", {{ id: "pay", type: "submit", disabled: "" }}, [], "Pay now", {{ type: "submit", disabled: true }}),
                makeEl("button", {{ id: "save", type: "button" }}, [], "Save draft", {{ type: "button", disabled: false }}),
            ]),
            makeEl("table", {{ id: "summary" }}, [
                makeEl("thead", {{}}, [
                    makeEl("tr", {{}}, [makeEl("th", {{}}, [], "Item"), makeEl("th", {{}}, [], "Qty")]),
                ]),
                makeEl("tbody", {{}}, [
                    makeEl("tr", {{}}, [makeEl("td", {{}}, [], "Book"), makeEl("td", {{}}, [], "1")]),
                    makeEl("tr", {{}}, [makeEl("td", {{}}, [], "Pen"), makeEl("td", {{}}, [], "2")]),
                ]),
            ]),
            makeEl("script", {{ type: "application/ld+json" }}, [], JSON.stringify({{ "@type": "CheckoutPage" }})),
        ], {{ url: "https://example.test/review", title: "Review" }});
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            let value = {{ ok: true }};
            if (method === "eval") {{
                value = {{ value: (0, eval)(args.expression) }};
            }}
            __orbit_resolve(id, JSON.stringify(value));
        }};
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.describe();
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(&setup, test);
    assert!(
        res.get("page").is_none(),
        "describe() must not guess a `page` type: {res}"
    );
    assert_eq!(res["url"], "https://example.test/review");
    assert_eq!(res["title"], "Review");
    assert_eq!(
        res["headings"][0],
        json!({ "level": 1, "text": "Review Order" })
    );
    assert_eq!(res["jsonLdTypes"], json!(["CheckoutPage"]));
    assert_eq!(res["alerts"], json!(["Email is invalid"]));
    assert_eq!(res["dialogs"][0]["label"], "Confirm changes");
    assert_eq!(res["forms"]["missing"], json!(["Email"]));
    assert_eq!(
        res["forms"]["invalid"],
        json!([{ "name": "Email", "message": "Required" }])
    );
    assert_eq!(
        res["actions"],
        json!([
            { "name": "Cancel", "enabled": true },
            { "name": "Pay now", "enabled": false },
            { "name": "Save draft", "enabled": true }
        ])
    );
    assert_eq!(res["collections"]["tables"][0]["selector"], "#summary");
    let eval_calls = calls
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["method"] == "eval")
        .count();
    assert_eq!(eval_calls, 1, "describe() should run a single eval call");
}
