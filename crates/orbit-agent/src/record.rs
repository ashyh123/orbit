//! GUI workflow recorder: captures browser interactions and compiles them into
//! parameterized local QuickJS skills (`~/.sedna/skills/`).

use std::collections::HashSet;

use serde_json::{json, Value};

/// A single user interaction captured during `orbit record`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedStep {
    Navigate {
        url: String,
    },
    Click {
        locator: String,
        label: String,
    },
    Type {
        locator: String,
        field_name: String,
        value: String,
        is_secret: bool,
    },
    Select {
        locator: String,
        values: Vec<String>,
    },
}

impl RecordedStep {
    /// Serializes a recorded step to JSON for `--json` output.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Navigate { url } => json!({
                "kind": "navigate",
                "url": url,
            }),
            Self::Click { locator, label } => json!({
                "kind": "click",
                "locator": locator,
                "label": label,
            }),
            Self::Type {
                locator,
                field_name,
                value,
                is_secret,
            } => json!({
                "kind": "type",
                "locator": locator,
                "field_name": field_name,
                "value": if *is_secret { "" } else { value.as_str() },
                "is_secret": is_secret,
            }),
            Self::Select { locator, values } => json!({
                "kind": "select",
                "locator": locator,
                "values": values,
            }),
        }
    }
}

/// Parses recorded steps returned by `eval` of `window.__orbitRecordedSteps`.
pub fn parse_recorded_steps(value: &Value) -> Vec<RecordedStep> {
    let owned: Value;
    let arr = match value {
        Value::Array(items) => items.as_slice(),
        Value::String(raw) => {
            let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
                return Vec::new();
            };
            owned = parsed;
            match owned.as_array() {
                Some(items) => items.as_slice(),
                None => return Vec::new(),
            }
        }
        _ => return Vec::new(),
    };

    let mut steps = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(kind) = item.get("kind").and_then(Value::as_str) else {
            continue;
        };
        match kind {
            "navigate" => {
                if let Some(url) = item.get("url").and_then(Value::as_str) {
                    if !url.trim().is_empty() {
                        steps.push(RecordedStep::Navigate {
                            url: url.to_string(),
                        });
                    }
                }
            }
            "click" => {
                if let Some(locator) = item.get("locator").and_then(Value::as_str) {
                    if !locator.trim().is_empty() {
                        let label = item
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        steps.push(RecordedStep::Click {
                            locator: locator.to_string(),
                            label,
                        });
                    }
                }
            }
            "type" => {
                if let Some(locator) = item.get("locator").and_then(Value::as_str) {
                    if !locator.trim().is_empty() {
                        let field_name = item
                            .get("field_name")
                            .and_then(Value::as_str)
                            .unwrap_or("input")
                            .to_string();
                        let value = item
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let is_secret = item
                            .get("is_secret")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        steps.push(RecordedStep::Type {
                            locator: locator.to_string(),
                            field_name,
                            value,
                            is_secret,
                        });
                    }
                }
            }
            "select" => {
                if let Some(locator) = item.get("locator").and_then(Value::as_str) {
                    if !locator.trim().is_empty() {
                        let values = item
                            .get("values")
                            .and_then(Value::as_array)
                            .map(|vals| {
                                vals.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        steps.push(RecordedStep::Select {
                            locator: locator.to_string(),
                            values,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    steps
}

/// Deduplicates consecutive `Type` events on the same locator (keeping the final
/// value) and consecutive identical `Navigate` events.
pub fn deduplicate_steps(steps: &[RecordedStep]) -> Vec<RecordedStep> {
    let mut out: Vec<RecordedStep> = Vec::with_capacity(steps.len());
    for step in steps {
        match (out.last_mut(), step) {
            (
                Some(RecordedStep::Type {
                    locator: prev_loc,
                    field_name: prev_field,
                    value: prev_val,
                    is_secret: prev_secret,
                }),
                RecordedStep::Type {
                    locator,
                    field_name,
                    value,
                    is_secret,
                },
            ) if prev_loc == locator => {
                if !field_name.trim().is_empty() {
                    *prev_field = field_name.clone();
                }
                *prev_val = value.clone();
                *prev_secret = *prev_secret || *is_secret;
            }
            (Some(RecordedStep::Navigate { url: prev_url }), RecordedStep::Navigate { url })
                if prev_url == url => {}
            _ => out.push(step.clone()),
        }
    }
    out
}

/// Extracts unique hostnames/domains from `Navigate` steps in first-seen order.
pub fn extract_domains(steps: &[RecordedStep]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut domains = Vec::new();
    for step in steps {
        if let RecordedStep::Navigate { url } = step {
            if let Some(host) = extract_host(url) {
                if seen.insert(host.clone()) {
                    domains.push(host);
                }
            }
        }
    }
    domains
}

fn extract_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let normalized = host.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn sanitize_param_name(raw: &str, used: &mut HashSet<String>) -> String {
    let mut base = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            base.push(ch.to_ascii_lowercase());
        } else if !base.ends_with('_') {
            base.push('_');
        }
    }
    let mut base = base.trim_matches('_').to_string();
    if base.is_empty() {
        base = "input".to_string();
    }
    if base.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        base.insert(0, '_');
    }
    if matches!(
        base.as_str(),
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "let"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
            | "await"
            | "async"
            | "params"
            | "orbit"
    ) {
        base.push_str("_val");
    }

    if used.insert(base.clone()) {
        return base;
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{base}_{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

fn ensure_page_preamble(lines: &mut Vec<String>, has_page: &mut bool) {
    if !*has_page {
        lines.push("const _tabs = await orbit.tabs();".to_string());
        lines.push("let page = _tabs.find((t) => t.showing || t.active) || _tabs[0];".to_string());
        lines
            .push("if (!page) throw new Error(\"No active tab available for skill\");".to_string());
        *has_page = true;
    }
}

/// Compiles recorded steps into a QuickJS skill body compatible with
/// `orbit.skill(name, params)` (`new AsyncFunction("params", "orbit", code)`),
/// returning `(code, unique_domains)`.
pub fn compile_recorded_steps_to_skill(
    name: &str,
    description: &str,
    steps: &[RecordedStep],
) -> (String, Vec<String>) {
    let deduped = deduplicate_steps(steps);
    let domains = extract_domains(&deduped);

    let mut lines = Vec::new();
    lines.push(format!("// Recorded Orbit skill: {name}"));
    if !description.trim().is_empty() {
        lines.push(format!("// Description: {}", description.trim()));
    }
    lines.push(
        "// Signature: executed with (params, orbit) via orbit.skill(name, params)".to_string(),
    );

    let mut has_page = false;
    let mut used_params = HashSet::new();

    for step in &deduped {
        match step {
            RecordedStep::Navigate { url } => {
                let url_lit = js_str(url);
                if !has_page {
                    lines.push(format!("let page = await orbit.open({url_lit});"));
                    has_page = true;
                } else {
                    lines.push(format!("await page.goto({url_lit});"));
                }
            }
            RecordedStep::Click { locator, label } => {
                ensure_page_preamble(&mut lines, &mut has_page);
                let clean_label = label.split_whitespace().collect::<Vec<_>>().join(" ");
                if !clean_label.is_empty() {
                    lines.push(format!("// Click: {clean_label}"));
                }
                lines.push(format!("await page.click({});", js_str(locator)));
            }
            RecordedStep::Type {
                locator,
                field_name,
                value,
                is_secret,
            } => {
                ensure_page_preamble(&mut lines, &mut has_page);
                let param_key = sanitize_param_name(field_name, &mut used_params);
                let loc_lit = js_str(locator);
                if *is_secret {
                    lines.push(format!(
                        "if (params.{param_key} === undefined || params.{param_key} === null) {{"
                    ));
                    lines.push(format!(
                        "  throw new Error(\"Missing required secret param: {param_key}\");"
                    ));
                    lines.push("}".to_string());
                    lines.push(format!(
                        "await page.fill({loc_lit}, String(params.{param_key}));"
                    ));
                } else {
                    let default_lit = js_str(value);
                    lines.push(format!(
                        "await page.fill({loc_lit}, String(params.{param_key} ?? {default_lit}));"
                    ));
                }
            }
            RecordedStep::Select { locator, values } => {
                ensure_page_preamble(&mut lines, &mut has_page);
                let loc_lit = js_str(locator);
                let vals_lit = serde_json::to_string(values).unwrap_or_else(|_| "[]".to_string());
                lines.push(format!("await page.select({loc_lit}, {vals_lit});"));
            }
        }
    }

    if !has_page {
        lines.push("const _tabs = await orbit.tabs();".to_string());
        lines.push(
            "const page = _tabs.find((t) => t.showing || t.active) || _tabs[0] || null;"
                .to_string(),
        );
    }
    lines.push("return { ok: true, url: page ? (page.url ?? null) : null };".to_string());

    (lines.join("\n") + "\n", domains)
}

/// Injected into the target tab during `orbit record` to capture user actions
/// into `window.__orbitRecordedSteps` and show a subtle `"Recording…"` indicator.
pub const RECORDER_INJECT_JS: &str = r###"(function () {
  if (typeof window.__orbitRecorderStop === "function") {
    try { window.__orbitRecorderStop(); } catch (_) {}
  }

  const INDICATOR_ID = "__orbit-recorder-indicator";
  const steps = (window.__orbitRecordedSteps = []);

  function escapeAttr(s) {
    return String(s).replace(/\\/g, "\\\\").replace(/'/g, "\\'").replace(/"/g, '\\"');
  }

  function cssPath(el) {
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && parts.length < 5) {
      let sel = cur.tagName.toLowerCase();
      if (cur.id && /^[a-zA-Z_][a-zA-Z0-9_-]*$/.test(cur.id)) {
        sel += "#" + cur.id;
        parts.unshift(sel);
        break;
      }
      const name = cur.getAttribute && cur.getAttribute("name");
      if (name) {
        sel += '[name="' + escapeAttr(name) + '"]';
      } else if (cur.parentElement) {
        const siblings = Array.from(cur.parentElement.children).filter(
          (c) => c.tagName === cur.tagName
        );
        if (siblings.length > 1) {
          sel += ":nth-of-type(" + (siblings.indexOf(cur) + 1) + ")";
        }
      }
      parts.unshift(sel);
      cur = cur.parentElement;
    }
    return "css:" + parts.join(" > ");
  }

  function inferRole(el) {
    const explicit = el.getAttribute && el.getAttribute("role");
    if (explicit) return explicit.trim().toLowerCase();
    const tag = el.tagName.toLowerCase();
    if (tag === "button") return "button";
    if (tag === "a" && el.hasAttribute("href")) return "link";
    if (tag === "select") return "combobox";
    if (tag === "textarea") return "textbox";
    if (tag === "input") {
      const t = (el.type || "text").toLowerCase();
      if (t === "submit" || t === "button" || t === "reset") return "button";
      if (t === "checkbox") return "checkbox";
      if (t === "radio") return "radio";
      return "textbox";
    }
    return "";
  }

  function accessibleName(el) {
    const aria = el.getAttribute && el.getAttribute("aria-label");
    if (aria && aria.trim()) return aria.trim();
    const text = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
    if (text && text.length <= 60) return text;
    if (el.value && typeof el.value === "string" && el.type !== "password") {
      const v = el.value.trim();
      if (v && v.length <= 60) return v;
    }
    return "";
  }

  function buildLocator(el) {
    if (!el || el.nodeType !== 1) return "css:body";
    const role = inferRole(el);
    const name = accessibleName(el);
    if (role && name && ["button", "link", "textbox", "checkbox", "radio", "combobox", "menuitem", "tab"].includes(role)) {
      return "role:" + role + "[name='" + escapeAttr(name) + "']";
    }
    const aria = el.getAttribute && el.getAttribute("aria-label");
    if (aria && aria.trim()) {
      return 'css:[aria-label="' + escapeAttr(aria.trim()) + '"]';
    }
    if (el.id && /^[a-zA-Z_][a-zA-Z0-9_-]*$/.test(el.id)) {
      return "css:#" + el.id;
    }
    const text = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
    if (text && text.length <= 60 && el.children.length === 0) {
      return "text=" + text;
    }
    return cssPath(el);
  }

  function fieldNameFor(el) {
    return (
      (el.getAttribute && el.getAttribute("name")) ||
      el.id ||
      (el.getAttribute && el.getAttribute("aria-label")) ||
      (el.getAttribute && el.getAttribute("placeholder")) ||
      el.type ||
      "input"
    );
  }

  function isIndicator(el) {
    return el && typeof el.closest === "function" && Boolean(el.closest("#" + INDICATOR_ID));
  }

  function onClick(ev) {
    const target = ev.target && ev.target.closest ? ev.target.closest("button,a,input,select,textarea,[role],[onclick]") || ev.target : ev.target;
    if (!target || target.nodeType !== 1 || isIndicator(target)) return;
    steps.push({
      kind: "click",
      locator: buildLocator(target),
      label: accessibleName(target),
    });
  }

  function onInputOrChange(ev) {
    const el = ev.target;
    if (!el || el.nodeType !== 1 || isIndicator(el)) return;
    const tag = el.tagName.toLowerCase();
    if (tag === "select") {
      if (ev.type !== "change") return;
      const values = Array.from(el.selectedOptions || []).map((o) => String(o.value));
      steps.push({
        kind: "select",
        locator: buildLocator(el),
        values,
      });
      return;
    }
    if (tag === "input" || tag === "textarea") {
      const inputType = (el.type || "text").toLowerCase();
      if (["checkbox", "radio", "button", "submit", "reset", "file"].includes(inputType)) {
        return;
      }
      const isSecret = inputType === "password";
      steps.push({
        kind: "type",
        locator: buildLocator(el),
        field_name: fieldNameFor(el),
        value: isSecret ? "" : String(el.value ?? ""),
        is_secret: isSecret,
      });
    }
  }

  document.addEventListener("click", onClick, true);
  document.addEventListener("input", onInputOrChange, true);
  document.addEventListener("change", onInputOrChange, true);

  let pill = document.getElementById(INDICATOR_ID);
  if (!pill && document.documentElement) {
    pill = document.createElement("div");
    pill.id = INDICATOR_ID;
    pill.textContent = "● Recording…";
    pill.style.cssText = [
      "position:fixed",
      "top:12px",
      "right:12px",
      "z-index:2147483647",
      "padding:6px 12px",
      "border-radius:999px",
      "background:rgba(18,18,22,0.88)",
      "color:#f87171",
      "font:600 12px/1.2 -apple-system,BlinkMacSystemFont,sans-serif",
      "letter-spacing:0.01em",
      "box-shadow:0 4px 14px rgba(0,0,0,0.28)",
      "border:1px solid rgba(248,113,113,0.45)",
      "pointer-events:none",
      "user-select:none",
    ].join(";");
    document.documentElement.appendChild(pill);
  }

  window.__orbitRecorderStop = function () {
    document.removeEventListener("click", onClick, true);
    document.removeEventListener("input", onInputOrChange, true);
    document.removeEventListener("change", onInputOrChange, true);
    const el = document.getElementById(INDICATOR_ID);
    if (el && el.parentNode) el.parentNode.removeChild(el);
    delete window.__orbitRecorderStop;
    return window.__orbitRecordedSteps || [];
  };

  return { ok: true };
})();"###;

/// Stops the injected recorder, removes the on-page indicator, and returns the
/// captured `window.__orbitRecordedSteps` array.
pub const RECORDER_CLEANUP_JS: &str = r#"(function () {
  if (typeof window.__orbitRecorderStop === "function") {
    return window.__orbitRecorderStop();
  }
  return window.__orbitRecordedSteps || [];
})();"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_consecutive_type_events_on_same_locator() {
        let steps = vec![
            RecordedStep::Navigate {
                url: "https://example.com/login".to_string(),
            },
            RecordedStep::Type {
                locator: "css:#email".to_string(),
                field_name: "email".to_string(),
                value: "a".to_string(),
                is_secret: false,
            },
            RecordedStep::Type {
                locator: "css:#email".to_string(),
                field_name: "email".to_string(),
                value: "alice@example.com".to_string(),
                is_secret: false,
            },
            RecordedStep::Click {
                locator: "role:button[name='Next']".to_string(),
                label: "Next".to_string(),
            },
        ];

        let deduped = deduplicate_steps(&steps);
        assert_eq!(deduped.len(), 3);
        assert_eq!(
            deduped[1],
            RecordedStep::Type {
                locator: "css:#email".to_string(),
                field_name: "email".to_string(),
                value: "alice@example.com".to_string(),
                is_secret: false,
            }
        );
    }

    #[test]
    fn redacts_password_secrets_and_parameterizes_inputs() {
        let steps = vec![
            RecordedStep::Navigate {
                url: "https://app.example.com:8443/signin".to_string(),
            },
            RecordedStep::Type {
                locator: "css:#user".to_string(),
                field_name: "user-name".to_string(),
                value: "alice".to_string(),
                is_secret: false,
            },
            RecordedStep::Type {
                locator: "css:#pass".to_string(),
                field_name: "password".to_string(),
                value: "super-secret-123".to_string(),
                is_secret: true,
            },
            RecordedStep::Select {
                locator: "css:#region".to_string(),
                values: vec!["us-east".to_string()],
            },
            RecordedStep::Click {
                locator: "role:button[name='Sign in']".to_string(),
                label: "Sign in".to_string(),
            },
        ];

        let (code, domains) = compile_recorded_steps_to_skill("login", "Sign into app", &steps);
        assert_eq!(domains, vec!["app.example.com"]);
        assert!(
            !code.contains("super-secret-123"),
            "secret literal must never appear in compiled skill:\n{code}"
        );
        assert!(code.contains("params.user_name ?? \"alice\""));
        assert!(code.contains("params.password"));
        assert!(code.contains("await orbit.open(\"https://app.example.com:8443/signin\")"));
        assert!(code.contains("await page.select(\"css:#region\", [\"us-east\"])"));
        assert!(code.contains("await page.click(\"role:button[name='Sign in']\")"));
    }

    #[test]
    fn extracts_unique_domains_in_order() {
        let steps = vec![
            RecordedStep::Navigate {
                url: "https://One.Example.com/a".to_string(),
            },
            RecordedStep::Navigate {
                url: "https://two.example.com/b".to_string(),
            },
            RecordedStep::Navigate {
                url: "https://one.example.com/c".to_string(),
            },
        ];
        assert_eq!(
            extract_domains(&steps),
            vec!["one.example.com", "two.example.com"]
        );
    }

    #[test]
    fn parses_steps_from_json_array_or_string() {
        let json_val = json!([
            { "kind": "navigate", "url": "https://example.com" },
            { "kind": "click", "locator": "role:button[name='Go']", "label": "Go" },
            { "kind": "type", "locator": "css:#q", "field_name": "q", "value": "rust", "is_secret": false },
            { "kind": "select", "locator": "css:#sort", "values": ["asc"] }
        ]);
        let parsed = parse_recorded_steps(&json_val);
        assert_eq!(parsed.len(), 4);
        assert_eq!(
            parse_recorded_steps(&Value::String(json_val.to_string())),
            parsed
        );
    }
}
