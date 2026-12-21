use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use orbit_agent::{
    protocol::{code, Error},
    scope::Scope as Guardrails,
};
use serde_json::{json, Value};

use crate::agent::{
    page::{describe_key_combo, InputMode, SelectorState, Trouble, Wait},
    snapshot::Scope,
    Live, PersistentTask, TaskState,
};
use crate::browser::Keep;

use super::batch::{
    parse_batch_params, partition_batch_steps, should_use_fused_batch_snapshot, BatchChunk,
};
use super::common::{
    evict_tab_lock, fast_active_tab_update, merge_tab_refs, named_tab, tab_lock,
    validate_write_path, RefEntry, RefTarget, SnapshotCacheKey, TabRefs, MAX_SNAPSHOT_VIEWS,
};
use super::eval::{eval_trouble, parse_eval_params};
use super::guardrails::check_guardrails;
use super::input::{
    classify_locate_failure, default_download_dir_override, parse_dialog_params,
    parse_drag_and_drop_params, parse_input_mode, parse_mouse_params, parse_paste_params,
    parse_press_params, parse_upload_files, parse_wait_for_download_params, DragEndpoint,
    LocateFailure,
};
use super::network::{
    format_api_endpoints_reply, parse_cookies_params, parse_fetch_params, parse_log_params,
    parse_network_params, CookiesAction, FetchParams, NetworkAction,
};
use super::snapshot::{click_reply, same_address, wants_snapshot};
use super::tabs::{
    actionable_tail, clip_read, parse_open_space_arg, should_reuse_open_tab,
    validate_open_space_combination, web_address,
};
use super::wait::parse_wait_params;
use super::workspace::{
    format_release_text, format_wait_for_control_exhausted, parse_hand_off_reason,
    parse_release_keep, parse_release_name, parse_release_present, parse_take_over_params,
    parse_wait_for_control_config, parse_wait_for_control_timeout, resolve_switch_space_target,
    update_task_on_release,
};
use super::{does, doing, hits_page_while_dialog_open};

fn locate_error(resp: Value) -> (bool, Error) {
    match classify_locate_failure("text=Learn more", &resp) {
        LocateFailure::NotFound(e) => (true, e),
        LocateFailure::Fatal(e) => (false, e),
    }
}

fn guarded(domains: Option<&[&str]>, read_only: bool) -> Guardrails {
    Guardrails {
        allowed_domains: domains
            .map(|domains| orbit_agent::scope::DomainAllowlist::parse(domains).unwrap()),
        read_only,
    }
}

#[test]
fn renderer_exception_during_locate_is_a_failure_not_a_bad_locator() {
    let (not_found, err) = locate_error(json!({ "ok": false, "error": "Illegal invocation" }));
    assert!(!not_found);
    assert_eq!(err.code, code::FAILED);
    assert!(
        err.message.contains("Illegal invocation"),
        "{}",
        err.message
    );
    assert!(!err.message.contains("Invalid locator"), "{}", err.message);

    let (_, err) = locate_error(json!({ "ok": false }));
    assert_eq!(err.code, code::FAILED);
}

#[test]
fn renderer_locate_codes_map_to_agent_errors() {
    let (not_found, err) = locate_error(json!({
        "ok": false, "code": "invalid_locator", "message": "Invalid or unsupported locator: x"
    }));
    assert!(!not_found);
    assert_eq!(err.code, code::BAD_REQUEST);
    assert_eq!(err.message, "Invalid or unsupported locator: x");

    let (_, err) = locate_error(json!({ "ok": false, "code": "invalid_selector" }));
    assert_eq!(err.code, code::BAD_REQUEST);

    let (not_found, err) = locate_error(json!({ "ok": false, "code": "not_found" }));
    assert!(not_found);
    assert_eq!(err.code, code::FAILED);

    let (not_found, err) = locate_error(json!({
        "ok": false, "code": "ambiguous", "count": 2,
        "candidates": [{ "role": "link", "name": "A" }, { "role": "link", "name": "B" }]
    }));
    assert!(!not_found);
    assert_eq!(err.code, code::FAILED);
    assert!(
        err.message.contains("matched 2 elements"),
        "{}",
        err.message
    );
}

#[test]
fn without_guardrails_every_call_goes_through() {
    let open = Guardrails::default();
    for tool in orbit_agent::tools::TOOL_METAS {
        assert!(does(tool.name) || tool.name == "script" || tool.name == "spaces");
        assert!(check_guardrails(&open, tool.name, &json!({})).is_ok());
    }
    assert!(check_guardrails(&open, "navigate", &json!({ "url": "file:///etc" })).is_ok());
    assert!(check_guardrails(&open, "fetch", &json!({ "url": "https://x.net" })).is_ok());
}

#[test]
fn read_only_refuses_acting_calls_and_batch_steps_alike() {
    let read_only = guarded(None, true);
    let refused = check_guardrails(&read_only, "click", &json!({ "ref": "e1" })).unwrap_err();
    assert_eq!(refused.code, code::REFUSED);
    assert!(check_guardrails(&read_only, "snapshot", &json!({})).is_ok());
    assert!(check_guardrails(&read_only, "navigate", &json!({ "url": "a.com" })).is_ok());
    // `batch` itself passes; `run` checks each step as it comes.
    assert!(check_guardrails(&read_only, "batch", &json!({ "steps": [] })).is_ok());
    assert!(check_guardrails(&read_only, "network", &json!({ "action": "mock" })).is_err());
    assert!(check_guardrails(&read_only, "network", &json!({})).is_ok());
    // `open` adopts its own guardrails and checks its address itself.
    assert!(check_guardrails(&read_only, "open", &json!({ "url": "x" })).is_ok());
}

#[test]
fn allowed_domains_hold_navigate_fetch_and_cdp() {
    let scoped = guarded(Some(&["example.com"]), false);
    let go = |method: &str, params: Value| check_guardrails(&scoped, method, &params);
    assert!(go("navigate", json!({ "url": "www.example.com/a" })).is_ok());
    let refused = go("navigate", json!({ "url": "evil.net" })).unwrap_err();
    assert_eq!(refused.code, code::REFUSED);
    assert!(refused.message.contains("evil.net"));
    assert!(refused.message.contains("example.com"));
    assert!(go("navigate", json!({ "action": "back" })).is_ok());
    assert!(go("navigate", json!({ "url": "file:///etc/hosts" })).is_err());
    assert!(go("fetch", json!({ "url": "/api/items" })).is_ok());
    assert!(go("fetch", json!({ "url": "https://api.example.com/x" })).is_ok());
    assert!(go("fetch", json!({ "url": "https://evil.net/x" })).is_err());
    assert!(go("fetch", json!({ "url": "//evil.net/x" })).is_err());
    assert!(go("fetch", json!({ "url": "http:evil.net/x" })).is_err());
    let cdp = |url: &str| {
        go(
            "cdp",
            json!({ "method": "Page.navigate", "params": { "url": url } }),
        )
    };
    assert!(cdp("https://example.com/").is_ok());
    assert!(cdp("https://evil.net/").is_err());
    assert!(go("click", json!({ "ref": "e1" })).is_ok());
}

#[test]
fn any_url_scheme_can_be_opened() {
    let open = |url: &str| web_address(&json!({ "url": url }));
    assert_eq!(
        open("https://example.com/a").unwrap(),
        "https://example.com/a"
    );
    assert_eq!(open("HTTP://Example.com").unwrap(), "HTTP://Example.com");
    assert_eq!(
        open("example.com/path").unwrap(),
        "https://example.com/path"
    );
    assert_eq!(open("localhost:3000").unwrap(), "http://localhost:3000");
    for allowed in [
        "file:///etc/passwd",
        "chrome://settings",
        "chrome-extension://abc/page.html",
        "javascript:alert(1)",
        "data:text/html,hi",
        "about:blank",
        "sedna://history",
        "orbit://history",
        "view-source:https://example.com/",
        "devtools://devtools/bundled/inspector.html",
        "blob:https://example.com/1234",
    ] {
        assert_eq!(open(allowed).unwrap(), allowed, "{allowed}");
    }
    assert_eq!(open("  ").unwrap_err().code, code::BAD_REQUEST);
}

#[test]
fn all_tools_are_registered_and_described() {
    for tool in orbit_agent::tools::TOOL_METAS {
        if tool.name == "script" || tool.name == "spaces" {
            continue;
        }
        assert!(does(tool.name), "missing tool {}", tool.name);
        assert_ne!(
            doing(tool.name),
            "Working",
            "missing doing() label for {}",
            tool.name
        );
    }
}

#[test]
fn every_page_hitting_tool_refuses_while_dialog_open() {
    for tool in [
        "read",
        "snapshot",
        "click",
        "type",
        "press",
        "scroll",
        "select",
        "hover",
        "wait",
        "screenshot",
        "eval",
        "fetch",
        "paste",
        "upload",
        "mouse",
        "drag_and_drop",
        "pdf",
        "navigate",
    ] {
        assert!(
            hits_page_while_dialog_open(tool, &json!({})),
            "{tool} should refuse while a JS dialog is open"
        );
    }
    assert!(hits_page_while_dialog_open(
        "cookies",
        &json!({ "action": "export_state" })
    ));
    assert!(hits_page_while_dialog_open(
        "cookies",
        &json!({ "action": "import_state" })
    ));
    assert!(!hits_page_while_dialog_open("cookies", &json!({})));
    for allowed in [
        "dialog",
        "tabs",
        "close_tab",
        "release",
        "spaces",
        "downloads",
        "wait_for_download",
        "hand_off",
        "wait_for_control",
        "task",
        "switch_space",
        "take_over",
        "console",
        "network",
        "set_audio_muted",
        "open",
        "batch",
        "script",
    ] {
        assert!(
            !hits_page_while_dialog_open(allowed, &json!({})),
            "{allowed} must remain allowed while a JS dialog is open"
        );
    }
}

#[test]
fn a_tab_is_named_by_its_number() {
    assert_eq!(named_tab(&json!({ "tab": "t14" })).unwrap(), Some(14));
    assert_eq!(named_tab(&json!({ "tab": "w2-t7" })).unwrap(), Some(7));
    assert_eq!(named_tab(&json!({})).unwrap(), None);
    assert_eq!(
        named_tab(&json!({ "tab": "seven" })).unwrap_err().code,
        code::BAD_REQUEST
    );
}

#[test]
fn phase1_tools_are_registered_and_described() {
    for tool in [
        "batch",
        "eval",
        "fetch",
        "console",
        "network",
        "dialog",
        "paste",
        "hand_off",
        "wait_for_control",
    ] {
        assert!(does(tool), "missing tool {tool}");
        assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
    }
}

#[test]
fn batch_validates_steps_and_rejects_nesting() {
    assert_eq!(
        parse_batch_params(&json!({})).unwrap_err().code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_batch_params(&json!({ "steps": [] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_batch_params(&json!({ "steps": [{ "args": {} }] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_batch_params(&json!({ "steps": [{ "tool": "" }] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_batch_params(&json!({ "steps": [{ "tool": "batch", "args": {} }] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_batch_params(&json!({ "steps": [{ "tool": "click", "args": [1, 2] }] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );

    let parsed = parse_batch_params(&json!({
        "steps": [
            { "tool": "click" },
            { "tool": "type", "args": null },
            { "tool": "press", "args": { "key": "Enter" } }
        ],
        "stop_on_error": false,
        "then_snapshot": true,
    }))
    .unwrap();
    assert!(!parsed.stop_on_error);
    assert!(parsed.then_snapshot);
    assert_eq!(parsed.steps.len(), 3);
    assert_eq!(parsed.steps[0], ("click".into(), json!({})));
    assert_eq!(parsed.steps[1], ("type".into(), json!({})));
    assert_eq!(parsed.steps[2], ("press".into(), json!({ "key": "Enter" })));
}

#[test]
fn phase1_and_phase2_param_validation_and_clamping() {
    // eval
    assert_eq!(
        parse_eval_params(&json!({ "expression": "   " }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    let (expr, dur) = parse_eval_params(&json!({ "expression": "1+1" })).unwrap();
    assert_eq!(expr, "1+1");
    assert_eq!(dur, Duration::from_millis(10_000));
    assert_eq!(
        parse_eval_params(&json!({ "expression": "1", "timeout_ms": 5 }))
            .unwrap()
            .1,
        Duration::from_millis(100)
    );
    assert_eq!(
        parse_eval_params(&json!({ "expression": "1", "timeout_ms": 999_999 }))
            .unwrap()
            .1,
        Duration::from_millis(60_000)
    );

    // fetch
    assert_eq!(
        parse_fetch_params(&json!({ "url": "  " }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    match parse_fetch_params(&json!({
        "url": "  https://api.example.com/v1  ",
        "save_as": "",
    }))
    .unwrap()
    {
        FetchParams::Single {
            url,
            method,
            headers,
            body,
            save_as,
        } => {
            assert_eq!(url, "https://api.example.com/v1");
            assert_eq!(method, "GET");
            assert_eq!(headers, json!({}));
            assert_eq!(body, None);
            assert_eq!(save_as, None);
        }
        other => panic!("expected Single, got {other:?}"),
    }

    // console & network log params
    assert_eq!(parse_log_params(&json!({})), (false, 50));
    assert_eq!(
        parse_log_params(&json!({ "clear": true, "limit": 0 })),
        (true, 1)
    );
    assert_eq!(parse_log_params(&json!({ "limit": 999 })), (false, 200));

    // dialog
    assert_eq!(parse_dialog_params(&json!({})), (true, None));
    assert_eq!(
        parse_dialog_params(&json!({ "accept": false, "prompt_text": "hi" })),
        (false, Some("hi".into()))
    );

    // paste
    assert_eq!(
        parse_paste_params(&json!({})).unwrap_err().code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_paste_params(&json!({ "text": "", "html": "<b>hi</b>" })).unwrap(),
        ("".into(), Some("<b>hi</b>".into()))
    );

    // hand_off
    assert_eq!(
        parse_hand_off_reason(&json!({ "reason": "  " }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_hand_off_reason(&json!({ "reason": "  Solve CAPTCHA  " })).unwrap(),
        "Solve CAPTCHA"
    );

    // wait_for_control
    assert_eq!(
        parse_wait_for_control_timeout(&json!({})),
        Duration::from_millis(300_000)
    );
    assert_eq!(
        parse_wait_for_control_timeout(&json!({ "timeout_ms": 10 })),
        Duration::from_millis(1_000)
    );
    assert_eq!(
        parse_wait_for_control_timeout(&json!({ "timeout_ms": 10_000_000 })),
        Duration::from_millis(600_000)
    );
}

#[test]
fn wait_for_control_config_defaults_and_clamping() {
    let default = parse_wait_for_control_config(&json!({}));
    assert_eq!(default.max_checks, Some(20));
    assert_eq!(default.poll_interval, Duration::from_secs(1));
    assert_eq!(default.timeout, Duration::from_millis(300_000));

    let low = parse_wait_for_control_config(&json!({
        "max_checks": 0,
        "poll_interval_ms": 10,
    }));
    assert_eq!(low.max_checks, Some(1));
    assert_eq!(low.poll_interval, Duration::from_millis(100));

    let high = parse_wait_for_control_config(&json!({
        "max_checks": 999,
        "poll_interval_ms": 99_999,
    }));
    assert_eq!(high.max_checks, Some(300));
    assert_eq!(high.poll_interval, Duration::from_secs(10));

    let timeout_only = parse_wait_for_control_config(&json!({
        "timeout_ms": 5_000,
    }));
    assert_eq!(timeout_only.max_checks, None);
    assert_eq!(timeout_only.poll_interval, Duration::from_secs(1));
    assert_eq!(timeout_only.timeout, Duration::from_millis(5_000));

    let combined = parse_wait_for_control_config(&json!({
        "max_checks": 5,
        "timeout_ms": 15_000,
        "poll_interval_ms": 500,
    }));
    assert_eq!(combined.max_checks, Some(5));
    assert_eq!(combined.poll_interval, Duration::from_millis(500));
    assert_eq!(combined.timeout, Duration::from_millis(15_000));
}

#[test]
fn take_over_is_registered_and_validates_params() {
    assert!(does("take_over"));
    assert_eq!(doing("take_over"), "Taking over window");

    assert_eq!(
        parse_take_over_params(&json!({})).unwrap_err().code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_take_over_params(&json!({ "reason": "   \n\t  " }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    let parsed = parse_take_over_params(&json!({
        "reason": "  Inspect\n\tthe   open\tpage  ",
        "space": "  ",
    }))
    .unwrap();
    assert_eq!(parsed.reason, "Inspect the open page");
    assert_eq!(parsed.space_filter, None);
    assert_eq!(parsed.window_number, None);
    assert_eq!(parsed.tab_id, None);

    let long_reason = "a".repeat(250);
    let capped = parse_take_over_params(&json!({
        "reason": long_reason,
        "space": "  Personal  ",
        "space_id": "  42  ",
        "window_id": "w2",
        "tab_id": "t7",
    }))
    .unwrap();
    assert_eq!(capped.reason.chars().count(), 200);
    assert_eq!(capped.space_filter.as_deref(), Some("42"));
    assert_eq!(capped.window_number, Some(2));
    assert_eq!(capped.tab_id, Some(7));

    assert_eq!(
        parse_take_over_params(&json!({ "reason": "Test", "window_id": "bad" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_take_over_params(&json!({ "reason": "Test", "tab_id": "bad" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn release_keep_parses_all_variants_and_legacy_close() {
    assert!(matches!(parse_release_keep(&json!({})), Ok(Keep::None)));
    assert!(matches!(
        parse_release_keep(&json!({ "close": true })),
        Ok(Keep::None)
    ));
    assert!(matches!(
        parse_release_keep(&json!({ "close": false })),
        Ok(Keep::All)
    ));
    assert!(matches!(
        parse_release_keep(&json!({ "keep": "all" })),
        Ok(Keep::All)
    ));
    assert!(matches!(
        parse_release_keep(&json!({ "keep": "ALL" })),
        Ok(Keep::All)
    ));
    assert!(matches!(
        parse_release_keep(&json!({ "keep": [] })),
        Ok(Keep::None)
    ));
    match parse_release_keep(&json!({ "keep": ["t4", "w1-t12"] })).unwrap() {
        Keep::Tabs(set) => {
            assert_eq!(set.len(), 2);
            assert!(set.contains(&4));
            assert!(set.contains(&12));
        }
        _ => panic!("expected Keep::Tabs"),
    }
    assert_eq!(
        parse_release_keep(&json!({ "keep": "none" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_release_keep(&json!({ "keep": ["not-a-tab"] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn parse_release_present_defaults_to_notify_and_validates_values() {
    use crate::browser::DeliverPresent;
    assert_eq!(
        parse_release_present(&json!({})).unwrap(),
        DeliverPresent::Notify
    );
    assert_eq!(
        parse_release_present(&json!({ "present": "NOTIFY" })).unwrap(),
        DeliverPresent::Notify
    );
    assert_eq!(
        parse_release_present(&json!({ "present": "switch" })).unwrap(),
        DeliverPresent::Switch
    );
    assert_eq!(
        parse_release_present(&json!({ "present": "silent" })).unwrap(),
        DeliverPresent::Silent
    );
    assert_eq!(
        parse_release_present(&json!({ "present": "loud" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_release_present(&json!({ "present": 42 }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn parse_release_name_trims_and_ignores_blank() {
    assert_eq!(parse_release_name(&json!({})).unwrap(), None);
    assert_eq!(parse_release_name(&json!({ "name": "   " })).unwrap(), None);
    assert_eq!(
        parse_release_name(&json!({ "name": "  Order Review  " })).unwrap(),
        Some("Order Review".to_string())
    );
    assert_eq!(
        parse_release_name(&json!({ "name": 123 }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn format_release_text_distinguishes_disposed_delivered_and_detached() {
    assert_eq!(format_release_text(false, true, &[]), "Done. Space closed.");
    assert_eq!(
        format_release_text(false, false, &[4]),
        "Done. Space handed to the person (kept t4)."
    );
    assert_eq!(
        format_release_text(true, false, &[]),
        "Done. Detached from space."
    );
}

#[test]
fn phase7a_tools_are_registered_and_described() {
    for tool in [
        "upload",
        "downloads",
        "wait_for_download",
        "mouse",
        "drag_and_drop",
    ] {
        assert!(does(tool), "missing tool {tool}");
        assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
    }
}

#[test]
fn upload_validates_files_and_allows_empty_clear() {
    assert_eq!(
        parse_upload_files(&json!({})).unwrap_err().code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_upload_files(&json!({ "files": [] })).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        parse_upload_files(&json!({ "files": [""] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_upload_files(&json!({ "files": ["/nonexistent-orbit-upload-test-file.txt"] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    // Directory is rejected as non-file.
    let dir = std::env::temp_dir();
    assert_eq!(
        parse_upload_files(&json!({ "files": [dir.to_string_lossy()] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    // Existing regular file succeeds and is canonicalized.
    let file = dir.join(format!("orbit-upload-test-{}.txt", std::process::id()));
    std::fs::write(&file, b"hello").unwrap();
    let parsed = parse_upload_files(&json!({ "files": [file.to_string_lossy()] })).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        parsed[0],
        std::fs::canonicalize(&file).unwrap().to_string_lossy()
    );
    let _ = std::fs::remove_file(&file);
}

#[test]
fn wait_for_download_validates_save_as_and_clamps_timeout() {
    let (dur, since, save) = parse_wait_for_download_params(&json!({})).unwrap();
    assert_eq!(dur, Duration::from_millis(30_000));
    assert_eq!(since, None);
    assert_eq!(save, None);

    let (dur_low, _, _) = parse_wait_for_download_params(&json!({ "timeout_ms": 5 })).unwrap();
    assert_eq!(dur_low, Duration::from_millis(100));
    let (dur_high, since, save) = parse_wait_for_download_params(&json!({
        "timeout_ms": 999_999,
        "since_key": 7,
        "save_as": "/tmp/report.csv",
    }))
    .unwrap();
    assert_eq!(dur_high, Duration::from_millis(110_000));
    assert_eq!(since, Some(7));
    assert_eq!(save, Some(PathBuf::from("/tmp/report.csv")));

    for bad in ["", "   "] {
        assert_eq!(
            parse_wait_for_download_params(&json!({ "save_as": bad }))
                .unwrap_err()
                .code,
            code::BAD_REQUEST,
            "expected BAD_REQUEST for save_as={bad:?}"
        );
    }
    let (_, _, save_rel) =
        parse_wait_for_download_params(&json!({ "save_as": "../escape.txt" })).unwrap();
    assert_eq!(save_rel, Some(PathBuf::from("../escape.txt")));
}

#[test]
fn press_combo_shortcut_and_actions() {
    // Browser-like combos are accepted.
    let (k, mods, act) = parse_press_params(&json!({ "key": "Meta+w" })).unwrap();
    assert_eq!(k, "w");
    assert_eq!(mods, vec!["meta"]);
    assert_eq!(act, "press");

    let (k, mods, act) = parse_press_params(&json!({ "key": "ControlOrMeta+Tab" })).unwrap();
    assert_eq!(k, "Tab");
    assert_eq!(mods, vec!["meta"]);
    assert_eq!(act, "press");

    // Invalid action
    assert_eq!(
        parse_press_params(&json!({ "key": "Enter", "action": "hold" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    // Allowed combos & actions
    let (k, mods, act) =
        parse_press_params(&json!({ "key": "Shift+ArrowDown", "action": "down" })).unwrap();
    assert_eq!(k, "ArrowDown");
    assert_eq!(mods, vec!["shift"]);
    assert_eq!(act, "down");

    let (k, mods, act) = parse_press_params(&json!({ "key": "ControlOrMeta+a" })).unwrap();
    assert_eq!(k, "a");
    assert_eq!(mods, vec!["meta"]);
    assert_eq!(act, "press");
    assert_eq!(describe_key_combo(&k, &mods), "Meta+A");
}

#[test]
fn mouse_and_drag_and_drop_param_parsing() {
    assert_eq!(
        parse_mouse_params(&json!({ "action": "nope", "x": 1, "y": 2 }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_mouse_params(&json!({ "action": "click", "x": 1 }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_mouse_params(&json!({ "action": "click", "x": 10, "y": 20, "button": "side" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    let m = parse_mouse_params(&json!({
        "action": "wheel",
        "x": 120.5,
        "y": 240.0,
        "delta_x": -10,
        "delta_y": 300,
        "modifiers": ["shift"],
    }))
    .unwrap();
    assert_eq!(m.action, "wheel");
    assert_eq!((m.x, m.y), (120.5, 240.0));
    assert_eq!(m.button, "left");
    assert_eq!((m.delta_x, m.delta_y), (-10.0, 300.0));
    assert_eq!(m.modifiers, vec!["shift"]);

    // drag_and_drop
    assert_eq!(
        parse_drag_and_drop_params(&json!({ "source_ref": "e1" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_drag_and_drop_params(&json!({ "source_x": 10, "target_ref": "e2" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    let d = parse_drag_and_drop_params(&json!({
        "source_ref": "@e1",
        "target_x": 300,
        "target_y": 400,
        "steps": 999,
    }))
    .unwrap();
    assert_eq!(d.source, DragEndpoint::Ref("e1".into()));
    assert_eq!(d.target, DragEndpoint::Coords(300.0, 400.0));
    assert_eq!(d.steps, 50);
}

#[test]
fn phase7b_7c_tools_are_registered_and_described() {
    for tool in ["cdp", "cookies", "pdf", "set_audio_muted", "task"] {
        assert!(does(tool), "missing tool {tool}");
        assert_ne!(doing(tool), "Working", "missing doing() label for {tool}");
    }
}

#[test]
fn validate_write_path_allows_any_non_empty_path() {
    assert_eq!(validate_write_path("").unwrap_err().code, code::BAD_REQUEST);
    assert_eq!(
        validate_write_path("   ").unwrap_err().code,
        code::BAD_REQUEST
    );
    for path in [
        "../escape.pdf",
        "/tmp/../etc/passwd",
        "/etc/hosts",
        "/private/etc/hosts",
        "/System/Library/test.pdf",
        "/usr/local/bin/evil",
        "/bin/sh",
        "/sbin/reboot",
        "/tmp/orbit-safe-output.pdf",
    ] {
        assert_eq!(
            validate_write_path(path).unwrap(),
            PathBuf::from(path),
            "expected Ok for {path}"
        );
    }
}

#[test]
fn parse_wait_params_supports_selector_states_and_function() {
    let w = parse_wait_params(&json!({
        "for": "selector",
        "value": "#ready",
        "state": "visible",
        "timeout_ms": 5000,
    }))
    .unwrap();
    assert_eq!(w.what, Wait::SelectorState(SelectorState::Visible));
    assert_eq!(w.value, "#ready");
    assert_eq!(w.timeout, Duration::from_millis(5000));

    let w_det = parse_wait_params(&json!({
        "for": "selector",
        "value": "#gone",
        "state": "detached",
    }))
    .unwrap();
    assert_eq!(w_det.what, Wait::SelectorState(SelectorState::Detached));

    let w_fn = parse_wait_params(&json!({
        "for": "function",
        "value": "(x) => x === 42",
        "arg": 42,
    }))
    .unwrap();
    assert_eq!(w_fn.what, Wait::Function);
    assert_eq!(w_fn.arg, json!(42));

    assert_eq!(
        parse_wait_params(&json!({
            "for": "selector",
            "value": "#a",
            "state": "bogus",
        }))
        .unwrap_err()
        .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_wait_params(&json!({ "for": "function" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn parse_cookies_params_validates_all_actions() {
    assert_eq!(
        parse_cookies_params(&json!({ "action": "get", "urls": ["https://example.com"] })).unwrap(),
        CookiesAction::Get {
            urls: Some(vec!["https://example.com".into()])
        }
    );
    assert_eq!(
        parse_cookies_params(&json!({
            "action": "set",
            "cookies": [{ "name": "sid", "value": "abc", "url": "https://example.com" }]
        }))
        .unwrap(),
        CookiesAction::Set {
            cookies: vec![json!({ "name": "sid", "value": "abc", "url": "https://example.com" })]
        }
    );
    assert_eq!(
        parse_cookies_params(&json!({
            "action": "delete",
            "name": "sid",
            "domain": "example.com"
        }))
        .unwrap(),
        CookiesAction::Delete {
            name: "sid".into(),
            url: None,
            domain: Some("example.com".into()),
            path: None,
        }
    );
    assert_eq!(
        parse_cookies_params(&json!({ "action": "clear" })).unwrap(),
        CookiesAction::Clear
    );
    assert_eq!(
        parse_cookies_params(&json!({ "action": "export_state" })).unwrap(),
        CookiesAction::ExportState
    );
    assert_eq!(
        parse_cookies_params(&json!({
            "action": "import_state",
            "state": { "cookies": [], "origins": [] }
        }))
        .unwrap(),
        CookiesAction::ImportState {
            state: json!({ "cookies": [], "origins": [] })
        }
    );
    assert_eq!(
        parse_cookies_params(&json!({ "action": "delete" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_cookies_params(&json!({ "action": "unknown" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn parse_network_params_handles_all_actions() {
    assert_eq!(
        parse_network_params(&json!({})).unwrap(),
        NetworkAction::List {
            clear: false,
            limit: 50
        }
    );
    assert_eq!(
        parse_network_params(&json!({ "action": "body", "request_id": "req-42" })).unwrap(),
        NetworkAction::Body {
            request_id: "req-42".into()
        }
    );
    assert_eq!(
        parse_network_params(&json!({ "action": "har", "save_as": "/tmp/out.har" })).unwrap(),
        NetworkAction::Har {
            save_as: Some(PathBuf::from("/tmp/out.har"))
        }
    );
    assert_eq!(
        parse_network_params(&json!({ "action": "har", "save_as": "/etc/out.har" })).unwrap(),
        NetworkAction::Har {
            save_as: Some(PathBuf::from("/etc/out.har"))
        }
    );
    assert_eq!(
        parse_network_params(&json!({ "action": "block", "urls": ["*/ads/*"] })).unwrap(),
        NetworkAction::Block {
            urls: vec!["*/ads/*".into()]
        }
    );
    let mocked = parse_network_params(&json!({
        "action": "mock",
        "rules": [{
            "url_pattern": "*/api/*",
            "status": 200,
            "headers": { "Content-Type": "application/json" },
            "body": "{\"ok\":true}"
        }]
    }))
    .unwrap();
    match mocked {
        NetworkAction::Mock { rules } => {
            assert_eq!(rules.len(), 1);
            assert_eq!(rules[0].url_pattern, "*/api/*");
            assert_eq!(rules[0].status, 200);
            assert_eq!(rules[0].body, "{\"ok\":true}");
            assert_eq!(
                rules[0].headers,
                vec![("Content-Type".into(), "application/json".into())]
            );
        }
        other => panic!("expected Mock, got {other:?}"),
    }
    assert_eq!(
        parse_network_params(&json!({ "action": "clear_rules" })).unwrap(),
        NetworkAction::ClearRules
    );
}

#[test]
fn task_registry_lifecycle_transitions() {
    let mut reg: super::super::TaskRegistry<u64> = super::super::TaskRegistry::default();
    reg.insert(PersistentTask {
        task_id: "t-persist".into(),
        label: "Persist".into(),
        window: 1,
        space_id: 99,
        state: TaskState::Active,
        owner_connection: Some(10),
        hand_off_reason: None,
        scope: Guardrails::default(),
    });
    assert_eq!(reg.len(), 1);
    assert!(reg.contains("t-persist"));
    {
        let t = reg.get_mut("t-persist").unwrap();
        t.owner_connection = None;
        t.state = TaskState::Detached;
    }
    assert_eq!(reg.get("t-persist").unwrap().state, TaskState::Detached);
    {
        let t = reg.get_mut("t-persist").unwrap();
        t.state = TaskState::HandedOff;
        t.hand_off_reason = Some("Complete 2FA".into());
    }
    assert_eq!(reg.get("t-persist").unwrap().state, TaskState::HandedOff);
    assert_eq!(
        reg.get("t-persist").unwrap().hand_off_reason.as_deref(),
        Some("Complete 2FA")
    );
    let removed = reg.remove("t-persist").unwrap();
    assert_eq!(removed.space_id, 99);
    assert_eq!(reg.len(), 0);
}

#[test]
fn per_tab_lock_serializes_same_tab_and_allows_different_tabs() {
    let lock_a1 = tab_lock(900_001);
    let lock_a2 = tab_lock(900_001);
    let lock_b = tab_lock(900_002);

    assert!(Arc::ptr_eq(&lock_a1, &lock_a2));
    assert!(!Arc::ptr_eq(&lock_a1, &lock_b));

    let guard_a = lock_a1.try_lock().expect("first lock on tab A succeeds");
    assert!(
        lock_a2.try_lock().is_none(),
        "second lock on same tab A must block/fail try_lock"
    );
    let guard_b = lock_b
        .try_lock()
        .expect("concurrent lock on different tab B succeeds");

    drop(guard_a);
    drop(guard_b);
    assert!(lock_a2.try_lock().is_some());

    evict_tab_lock(900_001);
    evict_tab_lock(900_002);
    let lock_a3 = tab_lock(900_001);
    assert!(!Arc::ptr_eq(&lock_a1, &lock_a3));
    evict_tab_lock(900_001);
}

#[test]
fn live_cancel_flag_causes_check_to_return_cancelled() {
    let cancel = Arc::new(AtomicBool::new(false));
    let live = Live::new().with_cancel(Arc::clone(&cancel));
    assert!(live.check().is_ok());
    assert!(live.cancel_flag().is_some());
    cancel.store(true, Ordering::SeqCst);
    let err = live.check().unwrap_err();
    assert_eq!(err.code, code::REFUSED);
    assert_eq!(err.message, "Cancelled.");
}

#[test]
fn resolve_switch_space_target_validates_before_mutating() {
    let sample = || {
        vec![crate::prefs::SavedSpace {
            id: 7,
            name: " Work ".to_string(),
            icon: String::new(),
            theme: crate::style::SpaceTheme {
                colors: Vec::new(),
                intensity: 0.0,
                grain: false,
            },
            pins: Vec::new(),
            favorites: Vec::new(),
            folders: Vec::new(),
            pins_collapsed: false,
            keep_warm: false,
            profile: None,
        }]
    };
    let panic_loader = || -> Vec<crate::prefs::SavedSpace> {
        panic!("load_spaces should not run for empty or Agents targets");
    };

    assert_eq!(
        resolve_switch_space_target("   ", panic_loader)
            .err()
            .expect("empty space should fail")
            .code,
        code::BAD_REQUEST
    );
    assert!(resolve_switch_space_target("Agents", panic_loader)
        .expect("Agents should resolve")
        .is_none());
    assert_eq!(
        resolve_switch_space_target("work", sample)
            .expect("case-insensitive name should match")
            .expect("should resolve to space")
            .id,
        7
    );
    assert_eq!(
        resolve_switch_space_target("7", sample)
            .expect("numeric id should match")
            .expect("should resolve to space")
            .id,
        7
    );
    assert_eq!(
        resolve_switch_space_target("missing", sample)
            .err()
            .expect("unknown space should fail")
            .code,
        code::REFUSED
    );
}

fn tab_refs(
    document: &str,
    view: SnapshotCacheKey,
    text: &str,
    refs: &[(&str, u32, &str)],
) -> TabRefs {
    let mut nodes = HashMap::new();
    let mut renderer_refs = HashMap::new();
    for &(id, node_id, called) in refs {
        nodes.insert(
            id.to_string(),
            RefEntry {
                called: called.to_string(),
                target: RefTarget::Renderer {
                    frame_id: "main".to_string(),
                    node_id,
                    frame_offset: (0.0, 0.0),
                },
            },
        );
        renderer_refs.insert(("main".to_string(), node_id), id.to_string());
    }
    TabRefs {
        document: document.to_string(),
        nodes,
        node_to_ref: HashMap::new(),
        renderer_refs,
        next_ref: refs.len() + 1,
        last_texts: HashMap::from([(view, text.to_string())]),
        cached_epoch: 0,
        cached_key: None,
        cached_heading: String::new(),
        cached_ref_count: refs.len(),
        cached_folded: 0,
    }
}

fn full_view() -> SnapshotCacheKey {
    (true, Scope::Full, None, None, false, false, 65536)
}

fn header_view() -> SnapshotCacheKey {
    (
        true,
        Scope::Viewport,
        Some(".vector-header-end".to_string()),
        None,
        false,
        false,
        65536,
    )
}

#[test]
fn scoped_snapshot_keeps_refs_from_earlier_snapshot_of_same_document() {
    let full = tab_refs(
        "doc1",
        full_view(),
        "full text",
        &[
            ("e1", 1, "the link \"Home\""),
            ("e40", 40, "the link \"C\""),
        ],
    );
    let mut scoped = tab_refs(
        "doc1",
        header_view(),
        "header text",
        &[
            ("e1", 1, "the link \"Main page\""),
            ("e3", 3, "the button \"Search\""),
        ],
    );
    scoped.next_ref = 4;
    let merged = merge_tab_refs(Some(full), scoped);

    let mut ids: Vec<&str> = merged.nodes.keys().map(String::as_str).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["e1", "e3", "e40"]);
    assert_eq!(merged.nodes["e1"].called, "the link \"Main page\"");
    assert_eq!(
        merged
            .renderer_refs
            .get(&("main".to_string(), 40))
            .map(String::as_str),
        Some("e40")
    );
    assert_eq!(merged.next_ref, 4);
    // The response counts only what this snapshot saw.
    assert_eq!(merged.cached_ref_count, 2);
    // `diff: true` on each view compares with that same view.
    assert_eq!(merged.last_texts[&full_view()], "full text");
    assert_eq!(merged.last_texts[&header_view()], "header text");
}

#[test]
fn next_ref_keeps_the_highest_number_seen() {
    let mut full = tab_refs("doc1", full_view(), "a", &[("e1", 1, "x")]);
    full.next_ref = 41;
    let scoped = tab_refs("doc1", header_view(), "b", &[("e3", 3, "y")]);
    assert_eq!(merge_tab_refs(Some(full), scoped).next_ref, 41);
}

#[test]
fn snapshot_of_new_document_resets_the_ref_table() {
    let old = tab_refs("doc1", full_view(), "old", &[("e40", 40, "the link")]);
    let fresh = tab_refs("doc2", full_view(), "new", &[("e1", 1, "the button")]);
    let merged = merge_tab_refs(Some(old), fresh);
    assert!(!merged.nodes.contains_key("e40"));
    assert!(merged.nodes.contains_key("e1"));
    assert!(!merged.renderer_refs.contains_key(&("main".to_string(), 40)));
    assert_eq!(merged.next_ref, 2);
    assert_eq!(merged.last_texts.len(), 1);
    assert_eq!(merged.last_texts[&full_view()], "new");
}

#[test]
fn first_snapshot_is_taken_as_is() {
    let fresh = tab_refs("doc1", full_view(), "t", &[("e1", 1, "x")]);
    let merged = merge_tab_refs(None, fresh);
    assert_eq!(merged.nodes.len(), 1);
}

#[test]
fn remembered_view_texts_stay_bounded() {
    let mut prev = tab_refs("doc1", full_view(), "t", &[]);
    for i in 0..MAX_SNAPSHOT_VIEWS {
        prev.last_texts.insert(
            (
                true,
                Scope::Subtree,
                Some(format!("#s{i}")),
                None,
                false,
                false,
                64 * 1024,
            ),
            String::new(),
        );
    }
    let fresh = tab_refs("doc1", header_view(), "h", &[]);
    let merged = merge_tab_refs(Some(prev), fresh);
    assert!(merged.last_texts.len() <= MAX_SNAPSHOT_VIEWS);
    assert_eq!(merged.last_texts[&header_view()], "h");
}

#[test]
fn open_read_is_clipped_and_lists_what_to_act_on() {
    assert_eq!(clip_read("abc", 5), "abc");
    let clipped = clip_read("abcdefgh", 3);
    assert!(
        clipped.starts_with("abc\n… (5 more characters."),
        "{clipped}"
    );
    let snap =
        "Title\nhttps://x\n\n- button \"Reject all\" [ref=e2]\n- link \"Next\" [url=/p2, ref=e3]\n";
    assert_eq!(
            actionable_tail(snap),
            "\n\nTo click or type in (in a `script`: p.click(\"e1\")):\n- button \"Reject all\" [ref=e2]\n- link \"Next\" [url=/p2, ref=e3]"
        );
    assert_eq!(
        actionable_tail("Title\n(Nothing on this page can be clicked)"),
        ""
    );
    let many: String = (0..400)
        .map(|i| format!("- link \"Page {i}\" [ref=e{i}]\n"))
        .collect();
    assert_eq!(
        actionable_tail(&many),
        "\n\n(400 things to click or type in: take a `snapshot` to see them.)"
    );
}

#[test]
fn same_address_ignores_only_a_trailing_slash() {
    assert!(same_address("https://example.com/", "https://example.com"));
    assert!(same_address(
        "http://127.0.0.1:9/t/shop",
        "http://127.0.0.1:9/t/shop"
    ));
    assert!(!same_address(
        "http://127.0.0.1:9/t/shop?page=2",
        "http://127.0.0.1:9/t/shop"
    ));
    assert!(!same_address(
        "https://example.com/a",
        "https://example.com/b"
    ));
}

#[test]
fn click_reply_reports_navigation_and_skips_nudge_with_snapshot() {
    assert_eq!(
        click_reply("the button \"Go\"", None, false),
        "Clicked the button \"Go\". Take a new snapshot to see what changed."
    );
    assert_eq!(
        click_reply("the button \"Go\"", Some("https://a.test/post"), false),
        "Clicked the button \"Go\". The page went to https://a.test/post. Take a new snapshot."
    );
    assert_eq!(
        click_reply("the button \"Go\"", Some("https://a.test/post"), true),
        "Clicked the button \"Go\". The page went to https://a.test/post."
    );
    assert_eq!(
        click_reply("the button \"Go\"", None, true),
        "Clicked the button \"Go\"."
    );
    assert!(wants_snapshot(&json!({ "then_snapshot": true })));
    assert!(!wants_snapshot(&json!({ "then_snapshot": "yes" })));
    assert!(!wants_snapshot(&json!({})));
}

#[test]
fn parse_open_space_arg_accepts_string_or_u64() {
    assert_eq!(parse_open_space_arg(&json!({})).unwrap(), None);
    assert_eq!(
        parse_open_space_arg(&json!({ "space": null })).unwrap(),
        None
    );
    assert_eq!(
        parse_open_space_arg(&json!({ "space": "  Work  " })).unwrap(),
        Some("Work".to_string())
    );
    assert_eq!(
        parse_open_space_arg(&json!({ "space": 42 })).unwrap(),
        Some("42".to_string())
    );
    assert_eq!(
        parse_open_space_arg(&json!({ "space": "   " }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_open_space_arg(&json!({ "space": -1 }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_open_space_arg(&json!({ "space": true }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
}

#[test]
fn validate_open_space_combination_rejects_conflicting_args() {
    assert!(validate_open_space_combination(None, Some("t1"), Some("ephemeral"), true).is_ok());
    assert!(validate_open_space_combination(Some("Agents"), None, Some("ephemeral"), true).is_ok());
    assert!(validate_open_space_combination(Some("Work"), None, None, false).is_ok());

    let err = validate_open_space_combination(Some("Work"), Some("t1"), None, false).unwrap_err();
    assert_eq!(err.code, code::BAD_REQUEST);

    let err =
        validate_open_space_combination(Some("Work"), None, Some("ephemeral"), false).unwrap_err();
    assert_eq!(err.code, code::BAD_REQUEST);

    let err = validate_open_space_combination(Some("Work"), None, None, true).unwrap_err();
    assert_eq!(err.code, code::BAD_REQUEST);
}

#[test]
fn format_release_text_distinguishes_claimed_and_task_spaces() {
    assert_eq!(format_release_text(false, true, &[]), "Done. Space closed.");
    assert_eq!(
        format_release_text(false, false, &[]),
        "Done. Space handed to the person."
    );
    assert_eq!(
        format_release_text(false, false, &[3, 5]),
        "Done. Space handed to the person (kept t3, t5)."
    );
    assert_eq!(
        format_release_text(true, false, &[]),
        "Done. Detached from space."
    );
    assert_eq!(
        format_release_text(true, false, &[7]),
        "Done. Detached from space (kept t7)."
    );
}

#[test]
fn parse_input_mode_accepts_known_values_and_rejects_others() {
    assert_eq!(parse_input_mode(&json!({})).unwrap(), InputMode::Auto);
    assert_eq!(
        parse_input_mode(&json!({ "mode": null })).unwrap(),
        InputMode::Auto
    );
    assert_eq!(
        parse_input_mode(&json!({ "mode": "auto" })).unwrap(),
        InputMode::Auto
    );
    assert_eq!(
        parse_input_mode(&json!({ "mode": "trusted" })).unwrap(),
        InputMode::Trusted
    );
    assert_eq!(
        parse_input_mode(&json!({ "mode": "fast" })).unwrap(),
        InputMode::Fast
    );
    assert_eq!(
        parse_input_mode(&json!({ "mode": "bogus" }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_input_mode(&json!({ "mode": 42 })).unwrap_err().code,
        code::BAD_REQUEST
    );
}

#[test]
fn partition_batch_steps_coalesces_tx_and_preserves_trusted_clicks() {
    let open = Guardrails::default();
    let steps = vec![
        (
            "type".to_string(),
            json!({ "ref": "e1", "text": "Alice", "clear": true }),
        ),
        (
            "select".to_string(),
            json!({ "locator": "css:#role", "values": ["admin"] }),
        ),
        ("scroll".to_string(), json!({ "ref": "e2" })),
        ("click".to_string(), json!({ "ref": "e3" })),
        (
            "click".to_string(),
            json!({ "locator": "css:#fast", "mode": "fast" }),
        ),
        (
            "type".to_string(),
            json!({ "locator": "css:#note", "text": "hi" }),
        ),
    ];
    let chunks = partition_batch_steps(
        &steps,
        Some(1),
        InputMode::Auto,
        false,
        &open,
        |_tab, _r| Some(String::new()),
    );
    assert_eq!(
        chunks,
        vec![
            BatchChunk::Tx {
                step_indices: vec![0, 1, 2],
                tab: 1,
                frame_id: String::new(),
                fuse_snapshot: false,
            },
            BatchChunk::Sequential(3),
            BatchChunk::Tx {
                step_indices: vec![4, 5],
                tab: 1,
                frame_id: String::new(),
                fuse_snapshot: false,
            },
        ]
    );
}

#[test]
fn partition_batch_steps_splits_tabs_and_cdp_refs() {
    let open = Guardrails::default();
    let steps = vec![
        (
            "type".to_string(),
            json!({ "tab": "t1", "ref": "e1", "text": "a" }),
        ),
        (
            "type".to_string(),
            json!({ "tab": "t1", "ref": "e2", "text": "b" }),
        ),
        (
            "type".to_string(),
            json!({ "tab": "t2", "ref": "e3", "text": "c" }),
        ),
        (
            "type".to_string(),
            json!({ "tab": "t2", "ref": "cdp1", "text": "d" }),
        ),
        (
            "type".to_string(),
            json!({ "tab": "t2", "ref": "e4", "text": "e" }),
        ),
    ];
    let chunks = partition_batch_steps(&steps, Some(1), InputMode::Auto, false, &open, |_, r| {
        if r == "cdp1" {
            None
        } else {
            Some("main".to_string())
        }
    });
    assert_eq!(
        chunks,
        vec![
            BatchChunk::Tx {
                step_indices: vec![0, 1],
                tab: 1,
                frame_id: "main".to_string(),
                fuse_snapshot: false,
            },
            BatchChunk::Sequential(2),
            BatchChunk::Sequential(3),
            BatchChunk::Sequential(4),
        ]
    );
}

#[test]
fn partition_batch_steps_fuses_then_snapshot_only_on_final_main_chunk() {
    let open = Guardrails::default();
    let single_main = vec![(
        "type".to_string(),
        json!({ "locator": "css:#name", "text": "Ada" }),
    )];
    assert_eq!(
        partition_batch_steps(
            &single_main,
            Some(1),
            InputMode::Auto,
            true,
            &open,
            |_, _| Some("main".to_string()),
        ),
        vec![BatchChunk::Tx {
            step_indices: vec![0],
            tab: 1,
            frame_id: String::new(),
            fuse_snapshot: true,
        }]
    );

    let single_subframe = vec![("type".to_string(), json!({ "ref": "e1", "text": "Ada" }))];
    assert_eq!(
        partition_batch_steps(
            &single_subframe,
            Some(1),
            InputMode::Auto,
            true,
            &open,
            |_, _| Some("subframe-1".to_string()),
        ),
        vec![BatchChunk::Sequential(0)]
    );
}

#[test]
fn partition_batch_steps_respects_read_only_guardrails() {
    let read_only = guarded(None, true);
    let steps = vec![
        (
            "type".to_string(),
            json!({ "locator": "css:#name", "text": "Ada" }),
        ),
        (
            "select".to_string(),
            json!({ "locator": "css:#role", "values": ["user"] }),
        ),
        (
            "click".to_string(),
            json!({ "locator": "css:#fast", "mode": "fast" }),
        ),
    ];
    assert_eq!(
        partition_batch_steps(
            &steps,
            Some(1),
            InputMode::Fast,
            true,
            &read_only,
            |_, _| Some("main".to_string()),
        ),
        vec![
            BatchChunk::Sequential(0),
            BatchChunk::Sequential(1),
            BatchChunk::Sequential(2),
        ]
    );
}

#[test]
fn parse_network_apis_parses_filter_and_clamps_limit() {
    assert_eq!(
        parse_network_params(&json!({ "action": "apis" })).unwrap(),
        NetworkAction::Apis {
            filter: None,
            limit: 50,
        }
    );
    assert_eq!(
        parse_network_params(&json!({
            "action": "apis",
            "filter": "  /api/items  ",
            "limit": 999,
        }))
        .unwrap(),
        NetworkAction::Apis {
            filter: Some("/api/items".into()),
            limit: 200,
        }
    );
    assert_eq!(
        parse_network_params(&json!({
            "action": "apis",
            "filter": "   ",
            "limit": 0,
        }))
        .unwrap(),
        NetworkAction::Apis {
            filter: None,
            limit: 1,
        }
    );

    let reply = format_api_endpoints_reply(vec![json!({
        "method": "GET",
        "origin": "http://127.0.0.1:8000",
        "template": "/api/items",
        "count": 2,
        "pagination_params": ["page", "limit"],
        "auth_headers": ["x-csrf-token"],
        "graphql_op": "ListItems",
    })]);
    let text = reply["text"].as_str().unwrap();
    assert!(text.contains("GET http://127.0.0.1:8000/api/items (2x;"));
    assert!(text.contains("op=ListItems"));
    assert!(text.contains("pagination=[page,limit]"));
    assert!(text.contains("auth=[x-csrf-token]"));
    assert_eq!(reply["apis"].as_array().unwrap().len(), 1);
}

#[test]
fn parse_fetch_requests_validates_and_enforces_allowed_domains() {
    assert_eq!(
        parse_fetch_params(&json!({ "requests": [] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );
    assert_eq!(
        parse_fetch_params(&json!({ "requests": [{ "method": "GET" }] }))
            .unwrap_err()
            .code,
        code::BAD_REQUEST
    );

    match parse_fetch_params(&json!({
            "requests": [
                { "url": "/api/items?page=1" },
                { "url": "https://api.example.com/v2", "method": "POST", "headers": { "x-a": "1" }, "body": "{}" }
            ],
            "concurrency": 99
        }))
        .unwrap()
        {
            FetchParams::Batch {
                requests,
                concurrency,
            } => {
                assert_eq!(requests.len(), 2);
                assert_eq!(requests[0].url, "/api/items?page=1");
                assert_eq!(requests[0].method, "GET");
                assert_eq!(requests[1].method, "POST");
                assert_eq!(requests[1].body.as_deref(), Some("{}"));
                assert_eq!(concurrency, 16);
            }
            other => panic!("expected Batch, got {other:?}"),
        }

    let scoped = guarded(Some(&["example.com"]), false);
    assert!(check_guardrails(
        &scoped,
        "fetch",
        &json!({
            "requests": [
                { "url": "/api/items?page=1" },
                { "url": "https://api.example.com/v2" }
            ]
        })
    )
    .is_ok());
    let refused = check_guardrails(
        &scoped,
        "fetch",
        &json!({
            "requests": [
                { "url": "https://api.example.com/v2" },
                { "url": "https://evil.net/steal" }
            ]
        }),
    )
    .unwrap_err();
    assert_eq!(refused.code, code::REFUSED);
    assert!(refused.message.contains("evil.net"));
}

#[test]
fn parse_wait_watch_validates_conditions() {
    let w = parse_wait_params(&json!({
        "for": "watch",
        "conditions": [
            { "kind": "network", "value": "page=2" },
            { "kind": "selector", "value": "#ready", "state": "visible" },
            { "kind": "attribute", "value": "#btn", "attribute": "disabled", "expected": "false" }
        ],
        "timeout_ms": 2500
    }))
    .unwrap();
    let conditions = w.conditions.unwrap();
    assert_eq!(conditions.len(), 3);
    assert_eq!(conditions[0].kind, "network");
    assert_eq!(conditions[0].value, "page=2");
    assert_eq!(conditions[1].state.as_deref(), Some("visible"));
    assert_eq!(conditions[2].attribute.as_deref(), Some("disabled"));
    assert_eq!(conditions[2].expected.as_deref(), Some("false"));
    assert_eq!(w.timeout, Duration::from_millis(2500));

    for bad in [
        json!({ "for": "watch" }),
        json!({ "for": "watch", "conditions": [] }),
        json!({ "for": "watch", "conditions": [{ "kind": "bogus", "value": "x" }] }),
        json!({ "for": "watch", "conditions": [{ "kind": "network", "value": "  " }] }),
        json!({ "for": "watch", "conditions": [{ "kind": "selector", "value": "#a", "state": "bogus" }] }),
        json!({ "for": "watch", "conditions": [{ "kind": "attribute", "value": "#a" }] }),
    ] {
        assert_eq!(
            parse_wait_params(&bad).unwrap_err().code,
            code::BAD_REQUEST,
            "expected BAD_REQUEST for {bad}"
        );
    }
}

#[test]
fn fast_active_tab_update_guards_explicit_non_active_tab() {
    // Unnamed calls always update fast_router.active_tab.
    assert_eq!(fast_active_tab_update(None, 5, Some(5)), Some(5));
    assert_eq!(fast_active_tab_update(None, 5, None), Some(5));

    // Explicit `tab` matching the space's active tab (e.g. open -> arrive) updates.
    assert_eq!(fast_active_tab_update(Some(7), 7, Some(7)), Some(7));

    // Explicit `tab` targeting a background/non-active tab must NOT overwrite active_tab.
    assert_eq!(fast_active_tab_update(Some(9), 9, Some(7)), None);
    assert_eq!(fast_active_tab_update(Some(9), 9, None), None);
}

#[test]
fn eval_trouble_maps_cancellation_to_refused() {
    let active_cancel = AtomicBool::new(true);
    let err = eval_trouble(Trouble::Failed("timeout".into()), &active_cancel);
    assert_eq!(err.code, code::REFUSED);
    assert_eq!(err.message, "Cancelled.");

    let not_cancelled = AtomicBool::new(false);
    let msg_cancelled = eval_trouble(Trouble::Failed("Cancelled.".into()), &not_cancelled);
    assert_eq!(msg_cancelled.code, code::REFUSED);

    let ordinary = eval_trouble(Trouble::Failed("ReferenceError".into()), &not_cancelled);
    assert_eq!(ordinary.code, code::FAILED);
}

#[test]
fn fused_batch_snapshot_falls_back_when_iframes_present() {
    assert!(should_use_fused_batch_snapshot(true, 0));
    assert!(!should_use_fused_batch_snapshot(true, 1));
    assert!(!should_use_fused_batch_snapshot(false, 0));
}

#[test]
fn default_download_dir_override_always_ends_with_separator() {
    let dir = default_download_dir_override();
    assert!(
        dir.to_string_lossy().ends_with(std::path::MAIN_SEPARATOR),
        "fallback download override must be treated as a directory: {}",
        dir.display()
    );
}

#[test]
fn wait_for_control_exhausted_signals_stop_without_retry() {
    let by_checks = format_wait_for_control_exhausted(20, Some(20));
    assert_eq!(by_checks["resumed"], json!(false));
    assert_eq!(by_checks["should_stop"], json!(true));
    assert_eq!(by_checks["checks"], json!(20));
    assert_eq!(by_checks["max_checks"], json!(20));
    let checks_text = by_checks["text"].as_str().unwrap();
    assert!(checks_text.contains("Control was not handed back after 20 checks."));
    assert!(checks_text.contains("Do not call wait_for_control again"));

    let by_timeout = format_wait_for_control_exhausted(7, None);
    assert_eq!(by_timeout["resumed"], json!(false));
    assert_eq!(by_timeout["should_stop"], json!(true));
    assert_eq!(by_timeout["checks"], json!(7));
    assert!(by_timeout.get("max_checks").is_none());
    let timeout_text = by_timeout["text"].as_str().unwrap();
    assert!(timeout_text.contains("Timed out waiting for the person to hand control back."));
    assert!(timeout_text.contains("Do not call wait_for_control again"));
}

#[test]
fn open_reuses_existing_tab_for_space_and_task_unless_explicitly_new_or_profiled() {
    assert!(should_reuse_open_tab(
        &json!({ "url": "https://example.com" }),
        false
    ));
    assert!(should_reuse_open_tab(
        &json!({ "url": "https://example.com", "space": "Work" }),
        false
    ));
    assert!(should_reuse_open_tab(
        &json!({ "url": "https://example.com", "task_id": "t1" }),
        false
    ));
    assert!(!should_reuse_open_tab(
        &json!({ "url": "https://example.com", "space": "Work", "new_tab": true }),
        false
    ));
    assert!(!should_reuse_open_tab(
        &json!({ "url": "https://example.com", "task_id": "t1", "new_tab": true }),
        false
    ));
    assert!(!should_reuse_open_tab(
        &json!({ "url": "https://example.com", "space": "Work", "new_tab": false }),
        false
    ));
    assert!(!should_reuse_open_tab(
        &json!({ "url": "https://example.com", "profile": "ephemeral" }),
        false
    ));
    assert!(!should_reuse_open_tab(
        &json!({ "url": "https://example.com", "space": "Work" }),
        true
    ));
}

#[test]
fn release_keeps_task_detached_when_keeping_tabs_and_removes_on_keep_none() {
    let mut registry: crate::agent::TaskRegistry<()> = crate::agent::TaskRegistry::default();
    registry.insert(PersistentTask {
        task_id: "kept-task".into(),
        label: "Kept".into(),
        window: (),
        space_id: 10,
        state: TaskState::Active,
        owner_connection: Some(3),
        hand_off_reason: None,
        scope: Guardrails::default(),
    });
    registry.insert(PersistentTask {
        task_id: "disposed-task".into(),
        label: "Disposed".into(),
        window: (),
        space_id: 20,
        state: TaskState::Active,
        owner_connection: Some(4),
        hand_off_reason: None,
        scope: Guardrails::default(),
    });

    update_task_on_release(&mut registry, "kept-task", &Keep::All);
    let kept = registry
        .get("kept-task")
        .expect("task must remain registered");
    assert_eq!(kept.state, TaskState::Detached);
    assert_eq!(kept.owner_connection, None);
    assert_eq!(kept.space_id, 10);

    update_task_on_release(&mut registry, "disposed-task", &Keep::None);
    assert!(!registry.contains("disposed-task"));
}
