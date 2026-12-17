use std::{
    collections::HashSet,
    sync::{atomic::AtomicBool, Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::AsyncApp;
use orbit_agent::protocol::{code, Error};
use orbit_agent_core::vault::{
    generate_totp, validate_fill_origin, CompositeVault, CredentialSecret, DevFileBackend,
    KeychainBackend, OnePasswordBackend, VaultBackend, VaultScope, ZeroizingSecret,
};
use serde_json::{json, Value};

use crate::agent::page::Page;

use super::common::{
    acting_on, attach_to_act, bad_request, check_cancel, failed, off_main, opt_str, page_of,
    req_str, trouble,
};
use super::workspace::workspace_of;

static AUTH_SEALED_TABS: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

fn sealed_tabs() -> &'static Mutex<HashSet<u64>> {
    AUTH_SEALED_TABS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Returns `true` while `tab_id` is inside an active blind-fill `auth` transaction.
pub(crate) fn is_tab_auth_sealed(tab_id: u64) -> bool {
    crate::agent::lock_mutex(sealed_tabs()).contains(&tab_id)
}

/// RAII guard that seals a tab against all non-`auth` agent tools (eval,
/// snapshot, network, fast-router, etc.) for the duration of a credential reveal
/// and CDP blind-fill transaction.
struct AuthSealGuard {
    tab_id: u64,
}

impl AuthSealGuard {
    fn seal(tab_id: u64) -> Self {
        crate::agent::lock_mutex(sealed_tabs()).insert(tab_id);
        Self { tab_id }
    }
}

impl Drop for AuthSealGuard {
    fn drop(&mut self) {
        crate::agent::lock_mutex(sealed_tabs()).remove(&self.tab_id);
    }
}

fn resolve_vault_scope(connection: u64, cx: &mut AsyncApp) -> VaultScope {
    if crate::dev::disable_vault() {
        return VaultScope::Isolated;
    }
    let Some((window, space_id)) = cx.update(|cx| workspace_of(connection, cx)) else {
        return VaultScope::Isolated;
    };
    let Ok(info) = window.update(cx, |this, _, _| this.agent_space_isolation_info(space_id)) else {
        return VaultScope::Isolated;
    };
    if info.is_private || info.is_agent_window || info.is_ephemeral {
        VaultScope::Isolated
    } else if info.is_clone_space {
        VaultScope::CloneSpace {
            profile: info.profile,
            read_only_allowed: info.vault_read_only,
        }
    } else {
        VaultScope::UserProfile {
            profile: info.profile,
        }
    }
}

fn build_composite_vault() -> CompositeVault {
    let mut backends: Vec<Box<dyn VaultBackend>> = Vec::new();
    if let Some(path) = crate::dev::vault_file() {
        backends.push(Box::new(DevFileBackend::new(path)));
    }
    backends.push(Box::new(KeychainBackend::new(true)));
    backends.push(Box::new(OnePasswordBackend::new()));
    CompositeVault::new(backends)
}

fn resolve_totp_code(secret: &CredentialSecret) -> Result<Option<ZeroizingSecret>, Error> {
    if let Some(code) = &secret.totp_code {
        return Ok(Some(code.clone()));
    }
    if let Some(totp_secret) = &secret.totp_secret {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let code = generate_totp(totp_secret.expose_secret(), now_secs).map_err(failed)?;
        return Ok(Some(code));
    }
    Ok(None)
}

fn cdp_window_object_id(page: &Page) -> Result<String, Error> {
    let res = page
        .cdp_raw(
            "Runtime.evaluate",
            json!({
                "expression": "window",
                "returnByValue": false,
            }),
            Duration::from_secs(5),
        )
        .map_err(trouble)?;
    res["result"]["objectId"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| failed("Could not resolve top-level window object for blind fill."))
}

fn call_cdp_function_on(
    page: &Page,
    object_id: &str,
    function_declaration: &'static str,
    arguments: Value,
) -> Result<Value, Error> {
    let answer = page
        .cdp_raw(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": function_declaration,
                "arguments": arguments,
                "returnByValue": true,
            }),
            Duration::from_secs(10),
        )
        .map_err(trouble)?;
    if let Some(thrown) = answer.get("exceptionDetails") {
        let why = thrown["exception"]["description"]
            .as_str()
            .or(thrown["text"].as_str())
            .unwrap_or("blind fill function threw an exception");
        return Err(failed(why.to_string()));
    }
    Ok(answer["result"]["value"].clone())
}

const JS_BLIND_FILL_FIELD: &str = r#"function(expectedOrigin, field, selector, secretValue) {
    if (window.top !== window) {
        return { ok: false, error: "Refusing to fill outside top-level window." };
    }
    if (location.origin !== expectedOrigin) {
        return { ok: false, error: "Origin changed before credential fill." };
    }
    const isVisible = (el) => {
        if (!el || el.disabled || el.readOnly) return false;
        const style = getComputedStyle(el);
        if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") return false;
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
    };
    const setNativeValue = (el, val) => {
        const proto = el.tagName === "TEXTAREA"
            ? HTMLTextAreaElement.prototype
            : HTMLInputElement.prototype;
        const desc = Object.getOwnPropertyDescriptor(proto, "value");
        if (desc && typeof desc.set === "function") {
            desc.set.call(el, val);
        } else {
            el.value = val;
        }
        el.dispatchEvent(new Event("input", { bubbles: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
    };
    let target = null;
    if (selector) {
        target = document.querySelector(selector);
    } else if (field === "password") {
        target = Array.from(document.querySelectorAll('input[type="password"]')).find(isVisible) || null;
    } else if (field === "totp") {
        target = Array.from(document.querySelectorAll(
            'input[autocomplete="one-time-code"], input[name*="otp" i], input[name*="totp" i], input[name*="code" i], input[id*="otp" i], input[id*="totp" i]'
        )).find(isVisible) || null;
    } else if (field === "username") {
        target = Array.from(document.querySelectorAll(
            'input[autocomplete="username"], input[type="email"], input[name*="user" i], input[name*="email" i], input[name*="login" i], input[type="text"]'
        )).find(isVisible) || null;
    }
    if (!target) {
        return { ok: false, error: "Could not find visible input for field: " + field };
    }
    target.focus();
    setNativeValue(target, secretValue);
    return {
        ok: true,
        filled: [field],
        url: location.href,
        title: document.title || ""
    };
}"#;

const JS_BLIND_LOGIN: &str = r#"function(expectedOrigin, username, password, totpCode) {
    if (window.top !== window) {
        return { ok: false, error: "Refusing to login outside top-level window." };
    }
    if (location.origin !== expectedOrigin) {
        return { ok: false, error: "Origin changed before credential login." };
    }
    const isVisible = (el) => {
        if (!el || el.disabled || el.readOnly) return false;
        const style = getComputedStyle(el);
        if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") return false;
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
    };
    const setNativeValue = (el, val) => {
        const proto = el.tagName === "TEXTAREA"
            ? HTMLTextAreaElement.prototype
            : HTMLInputElement.prototype;
        const desc = Object.getOwnPropertyDescriptor(proto, "value");
        if (desc && typeof desc.set === "function") {
            desc.set.call(el, val);
        } else {
            el.value = val;
        }
        el.dispatchEvent(new Event("input", { bubbles: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
    };

    const filled = [];
    const pwEl = Array.from(document.querySelectorAll('input[type="password"]')).find(isVisible) || null;
    const scopeRoot = (pwEl && pwEl.form) ? pwEl.form : document;

    const userEl = Array.from(scopeRoot.querySelectorAll(
        'input[autocomplete="username"], input[type="email"], input[name*="user" i], input[name*="email" i], input[name*="login" i], input[type="text"]'
    )).find((el) => el !== pwEl && isVisible(el)) || null;

    if (userEl && username) {
        userEl.focus();
        setNativeValue(userEl, username);
        filled.push("username");
    }
    if (pwEl && password) {
        pwEl.focus();
        setNativeValue(pwEl, password);
        filled.push("password");
    }
    if (totpCode) {
        const otpEl = Array.from(scopeRoot.querySelectorAll(
            'input[autocomplete="one-time-code"], input[name*="otp" i], input[name*="totp" i], input[id*="otp" i], input[id*="totp" i]'
        )).find((el) => el !== userEl && el !== pwEl && isVisible(el)) || null;
        if (otpEl) {
            otpEl.focus();
            setNativeValue(otpEl, totpCode);
            filled.push("totp");
        }
    }

    if (filled.length === 0) {
        return { ok: false, error: "No visible login fields found on page." };
    }

    const form = (pwEl && pwEl.form) || (userEl && userEl.form) || document.querySelector("form");
    let submitted = false;
    if (form) {
        const submitBtn = Array.from(form.querySelectorAll(
            'button[type="submit"], input[type="submit"], button:not([type])'
        )).find(isVisible);
        if (submitBtn) {
            submitBtn.click();
            submitted = true;
        } else if (typeof form.requestSubmit === "function") {
            form.requestSubmit();
            submitted = true;
        }
    }
    if (!submitted) {
        const submitBtn = Array.from(document.querySelectorAll(
            'button[type="submit"], input[type="submit"]'
        )).find(isVisible);
        if (submitBtn) {
            submitBtn.click();
            submitted = true;
        } else {
            const target = pwEl || userEl;
            if (target) {
                target.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
                target.dispatchEvent(new KeyboardEvent("keypress", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
                target.dispatchEvent(new KeyboardEvent("keyup", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
                submitted = true;
            }
        }
    }

    return {
        ok: true,
        submitted,
        filled,
        url: location.href,
        title: document.title || ""
    };
}"#;

const JS_POST_SUBMIT_PROBE: &str = r#"function(initialUrl) {
    const isVisible = (el) => {
        if (!el) return false;
        const style = getComputedStyle(el);
        if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") return false;
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0;
    };
    const url = location.href;
    const title = document.title || "";
    const urlChanged = url !== initialUrl;
    const hasPasswordField = Array.from(document.querySelectorAll('input[type="password"]')).some(isVisible);
    const hasOtpField = Array.from(document.querySelectorAll(
        'input[autocomplete="one-time-code"], input[name*="otp" i], input[name*="totp" i], input[id*="otp" i], input[id*="totp" i]'
    )).some(isVisible);
    const bodyText = (document.body && document.body.innerText ? document.body.innerText : "").slice(0, 4000).toLowerCase();

    let handoffReason = null;
    if (document.querySelector('iframe[src*="recaptcha" i], iframe[src*="hcaptcha" i], iframe[src*="turnstile" i], .g-recaptcha, .h-captcha, .cf-turnstile')) {
        handoffReason = "CAPTCHA challenge detected after submit.";
    } else if (bodyText.includes("passkey") || bodyText.includes("security key") || bodyText.includes("webauthn")) {
        handoffReason = "Passkey or hardware security key prompt detected.";
    } else if (hasOtpField || bodyText.includes("two-factor") || bodyText.includes("2fa") || bodyText.includes("verification code") || bodyText.includes("authenticator")) {
        handoffReason = "Multi-factor authentication challenge detected.";
    }

    return {
        url,
        title,
        urlChanged,
        hasPasswordField,
        handoffReason
    };
}"#;

pub(super) async fn auth_tool(
    connection: u64,
    params: &Value,
    cancel: Option<Arc<AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Value, Error> {
    let action = req_str(params, "action")?;
    let scope = resolve_vault_scope(connection, cx);

    match action {
        "status" => {
            let result = off_main(cx, move || {
                let vault = build_composite_vault();
                Ok(vault.list(&scope, None))
            })
            .await?;
            let payload = json!({
                "vault_available": result.vault_available,
                "scope": result.scope,
                "can_persist": result.can_persist,
                "backends": result.backends,
            });
            let text =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            Ok(json!({
                "vault_available": result.vault_available,
                "scope": result.scope,
                "can_persist": result.can_persist,
                "backends": result.backends,
                "text": text,
            }))
        }
        "list" => {
            if !scope.can_list() {
                let payload = json!({
                    "vault_available": false,
                    "scope": scope.scope_label(),
                    "can_persist": false,
                    "credentials": [],
                });
                let text =
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                return Ok(json!({
                    "vault_available": false,
                    "scope": scope.scope_label(),
                    "can_persist": false,
                    "credentials": [],
                    "text": text,
                }));
            }
            let domain = opt_str(params, "domain")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let result = off_main(cx, move || {
                let vault = build_composite_vault();
                Ok(vault.list(&scope, domain.as_deref()))
            })
            .await?;
            let payload = json!({
                "vault_available": result.vault_available,
                "scope": result.scope,
                "can_persist": result.can_persist,
                "backends": result.backends,
                "credentials": result.credentials,
            });
            let text =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            Ok(json!({
                "vault_available": result.vault_available,
                "scope": result.scope,
                "can_persist": result.can_persist,
                "backends": result.backends,
                "credentials": result.credentials,
                "text": text,
            }))
        }
        "fill" | "login" => {
            if !scope.can_fill() {
                return Err(Error::new(
                    code::REFUSED,
                    format!(
                        "Credential {action} is refused in {} scope.",
                        scope.scope_label()
                    ),
                ));
            }
            let cred_id = opt_str(params, "id")
                .or_else(|| opt_str(params, "credential_id"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| bad_request("`id` is required."))?;

            let field = if action == "fill" {
                let f = req_str(params, "field")?;
                match f {
                    "username" | "password" | "totp" => Some(f.to_string()),
                    other => {
                        return Err(bad_request(format!(
                            "{other:?} is not valid for `field`. Use \"username\", \"password\", or \"totp\"."
                        )));
                    }
                }
            } else {
                None
            };
            let selector = opt_str(params, "selector")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let timeout_ms = params
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(10_000)
                .clamp(500, 60_000);

            let ph = page_of(connection, params, cancel.as_ref(), cx).await?;
            let live = acting_on(connection, ph.tab, cancel.as_ref(), cx)?;
            let _seal = AuthSealGuard::seal(ph.tab);
            let allow_localhost_http = crate::dev::vault_file().is_some();
            let is_login = action == "login";

            off_main(cx, move || {
                check_cancel(cancel.as_ref())?;
                let page = attach_to_act(&ph.target, ph.ffi.clone(), &live)?;
                let real_url = page.address().map_err(failed)?;

                let vault = build_composite_vault();
                let secret = vault
                    .reveal(&scope, &cred_id, &real_url, allow_localhost_http)
                    .map_err(|err| {
                        if err.contains("forbidden")
                            || err.contains("disallowed")
                            || err.contains("mismatch")
                            || err.contains("scheme")
                        {
                            Error::new(code::REFUSED, err)
                        } else {
                            failed(err)
                        }
                    })?;

                let expected_origin =
                    validate_fill_origin(&real_url, &secret.handle.domain, allow_localhost_http)
                        .map_err(|err| Error::new(code::REFUSED, err))?;

                let obj_id = cdp_window_object_id(&page)?;

                if !is_login {
                    let field_name = field.as_deref().unwrap_or("password");
                    let totp_secret =
                        if field_name == "totp" {
                            Some(resolve_totp_code(&secret)?.ok_or_else(|| {
                                failed("No TOTP secret configured for credential.")
                            })?)
                        } else {
                            None
                        };
                    let val_str = match field_name {
                        "username" => secret.username.expose_secret(),
                        "password" => secret.password.expose_secret(),
                        "totp" => totp_secret
                            .as_ref()
                            .map(ZeroizingSecret::expose_secret)
                            .unwrap_or_default(),
                        _ => "",
                    };
                    let res = call_cdp_function_on(
                        &page,
                        &obj_id,
                        JS_BLIND_FILL_FIELD,
                        json!([
                            { "value": expected_origin },
                            { "value": field_name },
                            { "value": selector },
                            { "value": val_str },
                        ]),
                    )?;
                    drop(totp_secret);
                    drop(secret);

                    if !res["ok"].as_bool().unwrap_or(false) {
                        let msg = res["error"]
                            .as_str()
                            .unwrap_or("Blind fill failed on page.");
                        return Err(failed(msg.to_string()));
                    }
                    let url = res["url"].as_str().unwrap_or(&real_url).to_string();
                    let title = res["title"].as_str().unwrap_or_default().to_string();
                    let payload = json!({
                        "ok": true,
                        "logged_in": false,
                        "filled": res["filled"],
                        "url": url,
                        "title": title,
                    });
                    let text = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string());
                    return Ok(json!({
                        "ok": true,
                        "logged_in": false,
                        "filled": res["filled"],
                        "url": url,
                        "title": title,
                        "text": text,
                    }));
                }

                let totp_opt = resolve_totp_code(&secret)?;
                let totp_arg = totp_opt
                    .as_ref()
                    .map(|c| Value::String(c.expose_secret().to_string()))
                    .unwrap_or(Value::Null);

                let fill_res = call_cdp_function_on(
                    &page,
                    &obj_id,
                    JS_BLIND_LOGIN,
                    json!([
                        { "value": expected_origin },
                        { "value": secret.username.expose_secret() },
                        { "value": secret.password.expose_secret() },
                        { "value": totp_arg },
                    ]),
                )?;
                drop(totp_opt);
                drop(secret);

                if !fill_res["ok"].as_bool().unwrap_or(false) {
                    let msg = fill_res["error"]
                        .as_str()
                        .unwrap_or("Blind login failed on page.");
                    return Err(failed(msg.to_string()));
                }

                let filled = fill_res["filled"].clone();
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut final_url = fill_res["url"].as_str().unwrap_or(&real_url).to_string();
                let mut final_title = fill_res["title"].as_str().unwrap_or_default().to_string();
                let mut logged_in = false;
                let mut needs_handoff = false;
                let mut handoff_reason: Option<String> = None;

                while Instant::now() < deadline {
                    check_cancel(cancel.as_ref())?;
                    live.check()?;
                    thread::sleep(Duration::from_millis(150));

                    let Ok(probe_obj) = cdp_window_object_id(&page) else {
                        continue;
                    };
                    let Ok(probe) = call_cdp_function_on(
                        &page,
                        &probe_obj,
                        JS_POST_SUBMIT_PROBE,
                        json!([{ "value": real_url }]),
                    ) else {
                        continue;
                    };

                    if let Some(u) = probe["url"].as_str() {
                        final_url = u.to_string();
                    }
                    if let Some(t) = probe["title"].as_str() {
                        final_title = t.to_string();
                    }
                    if let Some(reason) = probe["handoffReason"].as_str() {
                        needs_handoff = true;
                        handoff_reason = Some(reason.to_string());
                        break;
                    }
                    let url_changed = probe["urlChanged"].as_bool().unwrap_or(false);
                    let has_pw = probe["hasPasswordField"].as_bool().unwrap_or(true);
                    if url_changed || !has_pw {
                        logged_in = true;
                        break;
                    }
                }

                let mut out = json!({
                    "ok": true,
                    "logged_in": logged_in,
                    "filled": filled,
                    "url": final_url,
                    "title": final_title,
                });
                if needs_handoff {
                    out["needs_handoff"] = json!(true);
                    if let Some(ref reason) = handoff_reason {
                        out["handoff_reason"] = json!(reason);
                    }
                }
                let text = serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string());
                out["text"] = json!(text);
                Ok(out)
            })
            .await
        }
        other => Err(bad_request(format!(
            "{other:?} is not valid for `action`. Use \"status\", \"list\", \"fill\", or \"login\"."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_seal_guard_seals_and_unseals_tab() {
        let tab_id = 987_654_321;
        assert!(!is_tab_auth_sealed(tab_id));
        {
            let _guard = AuthSealGuard::seal(tab_id);
            assert!(is_tab_auth_sealed(tab_id));
        }
        assert!(!is_tab_auth_sealed(tab_id));
    }
}
