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
    get id() { return this._attrs.id || ""; },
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
  const s = sel.trim();
  if (!s) return false;
  if (s === "*") return true;
  if (s.startsWith("#")) return el.getAttribute("id") === s.slice(1);
  if (s.startsWith(".")) {
    const cls = (el.getAttribute("class") || "").split(/\s+/);
    return cls.includes(s.slice(1));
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

function installDoc(rootChildren) {
  const body = makeEl("body", {}, rootChildren);
  globalThis.getComputedStyle = (el) => ({
    visibility: el && el._hidden ? "hidden" : "visible",
    display: el && el._hidden ? "none" : "block",
  });
  globalThis.document = {
    body,
    querySelectorAll: (sel) => queryAllIn(body, sel),
    querySelector: (sel) => queryAllIn(body, sel)[0] || null,
    getElementById: (id) => queryAllIn(body, "#" + id)[0] || null,
  };
}
"##;

#[test]
fn bug_019_mixed_form_pre_batch_failure_aborts_combobox_and_submit() {
    let setup = r#"
    globalThis.__orbit_start = function(id, method, argsJson) {
        const args = JSON.parse(argsJson);
        __calls.push({ method, args });
        let value = { ok: true };
        if (method === "eval") {
            const code = args.expression || "";
            if (code.includes("_resolveFormFields")) {
                value = {
                    value: {
                        fields: {
                            "Email": { kind: "text", locator: "css:#email" },
                            "Name": { kind: "text", locator: "css:#name" },
                            "City": { kind: "combobox", locator: "css:#city" },
                        },
                        missing: [],
                        submit: "css:#save",
                        submitReveal: null,
                    }
                };
            } else if (code.includes("_resolveComboboxOption")) {
                value = { value: { locator: "css:#opt-ny" } };
            } else {
                value = { value: { errors: [], status: [] } };
            }
        } else if (method === "batch") {
            value = {
                steps: [
                    { ok: false, error: "element not interactable" },
                    { ok: true },
                ],
                text: "Step 1 failed.",
            };
        }
        __orbit_resolve(id, JSON.stringify(value));
    };
    "#;
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.fill(
            { "Email": "a@b.com", "Name": "Ada", "City": "New York" },
            { submit: "Save" }
        );
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(setup, test);
    assert_eq!(res["ok"], false);
    assert_eq!(res["submitted"], false);
    assert_eq!(res["filled"], json!(["Name"]));
    assert_eq!(res["not_filled"][0]["field"], "Email");
    let arr = calls.as_array().unwrap();
    assert!(
        !arr.iter().any(|c| c["method"] == "click"),
        "combobox or submit should not have been clicked after pre-batch failure: {arr:?}"
    );
    assert_eq!(
        arr.iter().filter(|c| c["method"] == "batch").count(),
        1,
        "submit batch must not run after pre-batch failure: {arr:?}"
    );
}

#[test]
fn bug_019_combobox_failure_stops_and_skips_submit() {
    let setup = r#"
    globalThis.__orbit_start = function(id, method, argsJson) {
        const args = JSON.parse(argsJson);
        __calls.push({ method, args });
        let value = { ok: true };
        if (method === "eval") {
            const code = args.expression || "";
            if (code.includes("_resolveFormFields")) {
                value = {
                    value: {
                        fields: {
                            "City": { kind: "autocomplete", locator: "css:#city" },
                            "State": { kind: "combobox", locator: "css:#state" },
                        },
                        missing: [],
                        submit: "css:#save",
                        submitReveal: null,
                    }
                };
            } else if (code.includes("_resolveComboboxOption")) {
                value = { value: { error: 'no option "Atlantis"' } };
            } else {
                value = { value: { errors: [], status: [] } };
            }
        } else if (method === "batch") {
            value = { steps: [{ ok: true }], text: "Done." };
        }
        __orbit_resolve(id, JSON.stringify(value));
    };
    "#;
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        globalThis.__res = await p.fill(
            { "City": "Atlantis", "State": "CA" },
            { submit: "Save" }
        );
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(setup, test);
    assert_eq!(res["ok"], false);
    assert_eq!(res["submitted"], false);
    assert_eq!(res["filled"], json!([]));
    assert_eq!(res["not_filled"][0]["field"], "City");
    let arr = calls.as_array().unwrap();
    assert_eq!(
        arr.iter().filter(|c| c["method"] == "batch").count(),
        0,
        "submit batch must not run after combobox failure"
    );
    assert!(
        !arr.iter()
            .any(|c| c["method"] == "click" && c["args"]["locator"] == "css:#state"),
        "second combobox must be skipped when stop_on_error is true"
    );
}

#[test]
fn bug_020_chained_locator_preserves_parent_text_filter_and_index() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            let value = {{ ok: true }};
            if (method === "eval") {{
                const out = (0, eval)(args.expression);
                value = {{ value: out }};
            }}
            __orbit_resolve(id, JSON.stringify(value));
        }};
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        // Bob first, Amy second
        installDoc([
            makeEl("tr", { id: "row-bob" }, [makeEl("td", {}, [], "Bob"), makeEl("button", { id: "btn-bob" }, [], "Edit")]),
            makeEl("tr", { id: "row-amy" }, [makeEl("td", {}, [], "Amy"), makeEl("button", { id: "btn-amy" }, [], "Edit")]),
        ]);
        const amy1 = await p.locator("tr", { hasText: "Amy" }).locator("button").first().getAttribute("id");

        // Swapped order: Amy first, Bob second
        installDoc([
            makeEl("tr", { id: "row-amy" }, [makeEl("td", {}, [], "Amy"), makeEl("button", { id: "btn-amy" }, [], "Edit")]),
            makeEl("tr", { id: "row-bob" }, [makeEl("td", {}, [], "Bob"), makeEl("button", { id: "btn-bob" }, [], "Edit")]),
        ]);
        const amy2 = await p.locator("tr", { hasText: "Amy" }).locator("button").first().getAttribute("id");

        // Parent .first() / .last() preserved before child .locator()
        const lastRowBtn = await p.locator("tr").last().locator("button").getAttribute("id");
        await p.locator("tr", { hasText: "Amy" }).locator("button").first().click({ settle: false });

        globalThis.__res = { amy1, amy2, lastRowBtn };
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, calls) = run_sdk_script(&setup, test);
    assert_eq!(res["amy1"], "btn-amy");
    assert_eq!(res["amy2"], "btn-amy");
    assert_eq!(res["lastRowBtn"], "btn-bob");
    let clicked = calls
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["method"] == "click")
        .unwrap();
    assert!(clicked["args"]["locator"]
        .as_str()
        .unwrap()
        .starts_with("css:[data-orbit-loc="));
}

#[test]
fn bug_021_filtered_collection_reads_full_set_and_never_throws_on_empty() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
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
        installDoc([
            makeEl("li", { class: "item" }, [], "Alpha item"),
            makeEl("li", { class: "item" }, [], "Beta item"),
            makeEl("li", { class: "item" }, [], "Alpha second"),
        ]);

        const none = p.locator("li.item").filter({ hasText: "Gamma" });
        const one = p.locator("li.item").filter({ hasText: "Beta" });
        const many = p.locator("li.item").filter({ hasText: "Alpha" });

        globalThis.__res = {
            noneCount: await none.count(),
            noneAllLen: (await none.all()).length,
            noneTexts: await none.allTextContents(),
            noneInner: await none.allInnerTexts(),
            noneVisible: await none.isVisible(),
            noneText: await none.textContent(),

            oneCount: await one.count(),
            oneAllLen: (await one.all()).length,
            oneTexts: await one.allTextContents(),

            manyCount: await many.count(),
            manyAllLen: (await many.all()).length,
            manyTexts: await many.allTextContents(),
            manyInner: await many.allInnerTexts(),
        };
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    let (res, _) = run_sdk_script(&setup, test);
    assert_eq!(res["noneCount"], 0);
    assert_eq!(res["noneAllLen"], 0);
    assert_eq!(res["noneTexts"], json!([]));
    assert_eq!(res["noneInner"], json!([]));
    assert_eq!(res["noneVisible"], false);
    assert_eq!(res["noneText"], Value::Null);

    assert_eq!(res["oneCount"], 1);
    assert_eq!(res["oneAllLen"], 1);
    assert_eq!(res["oneTexts"], json!(["Beta item"]));

    assert_eq!(res["manyCount"], 2);
    assert_eq!(res["manyAllLen"], 2);
    assert_eq!(res["manyTexts"], json!(["Alpha item", "Alpha second"]));
    assert_eq!(res["manyInner"], json!(["Alpha item", "Alpha second"]));
}

#[test]
fn bug_022_combobox_prefers_exact_match_and_scopes_to_listbox() {
    let setup = format!(
        r#"
        {MOCK_DOM_JS}
        globalThis.__orbit_start = function(id, method, argsJson) {{
            const args = JSON.parse(argsJson);
            __calls.push({{ method, args }});
            let value = {{ ok: true }};
            if (method === "eval") {{
                const out = (0, eval)(args.expression);
                if (out && out.locator && globalThis.__onSelect) {{
                    const sel = out.locator.slice(4);
                    const el = document.querySelector(sel);
                    globalThis.__onSelect(el ? el.getAttribute("id") : null);
                }}
                value = {{ value: out }};
            }}
            __orbit_resolve(id, JSON.stringify(value));
        }};
        "#
    );
    let test = r#"
    (async () => {
        const p = orbit.page("t1");
        const pick = async (value, triggerLocator, token) => {
            let selected = null;
            globalThis.__onSelect = (id) => { selected = id; };
            const res = await p.eval(`(${sdkResolveCombo})(${JSON.stringify({ triggerLocator, value, token })})`);
            return { res, selected };
        };

        // Case 1: New York before York, ask for York -> exact York
        installDoc([
            makeEl("input", { id: "city", role: "combobox", "aria-controls": "lb1" }),
            makeEl("div", { id: "lb1", role: "listbox" }, [
                makeEl("div", { id: "ny", role: "option" }, [], "New York"),
                makeEl("div", { id: "yk", role: "option" }, [], "York"),
            ]),
        ]);
        const c1 = await pick("York", "css:#city", "t1");

        // Case 2: York before New York, ask for New York -> exact New York
        installDoc([
            makeEl("input", { id: "city", role: "combobox", "aria-controls": "lb1" }),
            makeEl("div", { id: "lb1", role: "listbox" }, [
                makeEl("div", { id: "yk", role: "option" }, [], "York"),
                makeEl("div", { id: "ny", role: "option" }, [], "New York"),
            ]),
        ]);
        const c2 = await pick("New York", "css:#city", "t2");

        // Case 3: Two visible listboxes, trigger scopes to #lb2
        installDoc([
            makeEl("div", { id: "lb1", role: "listbox" }, [
                makeEl("div", { id: "opt1", role: "option" }, [], "Paris"),
            ]),
            makeEl("div", { role: "combobox", "aria-controls": "lb2" }, [
                makeEl("input", { id: "inner-trigger" }),
            ]),
            makeEl("div", { id: "lb2", role: "listbox" }, [
                makeEl("div", { id: "opt2", role: "option" }, [], "Paris"),
            ]),
        ]);
        const c3 = await pick("Paris", "css:#inner-trigger", "t3");

        // Case 4: Ambiguous partial match -> error naming candidates
        installDoc([
            makeEl("input", { id: "city", role: "combobox", "aria-controls": "lb1" }),
            makeEl("div", { id: "lb1", role: "listbox" }, [
                makeEl("div", { id: "ny", role: "option" }, [], "New York"),
                makeEl("div", { id: "nj", role: "option" }, [], "New Jersey"),
            ]),
        ]);
        const c4 = await pick("New", "css:#city", "t4");

        globalThis.__res = { c1, c2, c3, c4 };
    })().catch((e) => { globalThis.__err = String(e && e.stack || e); });
    "#;
    // Extract _resolveComboboxOption from sdk.js source cleanly via regex-free slice.
    let start = SDK_JS
        .find("function _resolveComboboxOption(arg)")
        .expect("_resolveComboboxOption present in sdk.js");
    let end = SDK_JS[start..]
        .find("\n  function _applySegTextFilter")
        .expect("end of _resolveComboboxOption")
        + start;
    let combo_fn = &SDK_JS[start..end];
    let full_setup = format!(
        "{setup}\nglobalThis.sdkResolveCombo = {};\n",
        serde_json::to_string(combo_fn).unwrap()
    );
    let (res, _) = run_sdk_script(&full_setup, test);
    assert_eq!(res["c1"]["selected"], "yk");
    assert_eq!(res["c2"]["selected"], "ny");
    assert_eq!(res["c3"]["selected"], "opt2");
    assert!(
        res["c4"]["res"]["error"]
            .as_str()
            .unwrap_or("")
            .contains("ambiguous"),
        "expected ambiguous error, got: {}",
        res["c4"]
    );
    assert!(res["c4"]["res"]["error"]
        .as_str()
        .unwrap_or("")
        .contains("New York"));
    assert!(res["c4"]["res"]["error"]
        .as_str()
        .unwrap_or("")
        .contains("New Jersey"));
}
