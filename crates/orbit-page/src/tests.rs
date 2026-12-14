use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use gpui_cef::devtools::Event;
use orbit_agent_core::{input::pointer::interpolate_drag_points, snapshot};
use serde_json::{json, Value};

use crate::{
    eval::*, events::*, input::*, locate::*, network::*, session::*, snapshot::*, wait::*, *,
};

fn input(attributes: &[&str]) -> Value {
    json!({ "nodeName": "INPUT", "backendNodeId": 7, "attributes": attributes })
}

#[test]
fn passwords_cards_and_codes_are_secret() {
    assert!(is_secret_field(&input(&["type", "password"])));
    assert!(is_secret_field(&input(&[
        "type",
        "text",
        "autocomplete",
        "cc-number"
    ])));
    assert!(is_secret_field(&input(&[
        "autocomplete",
        "section-pay CC-CSC"
    ])));
    assert!(is_secret_field(&input(&["autocomplete", "one-time-code"])));
    assert!(is_secret_field(&input(&[
        "type",
        "text",
        "autocomplete",
        "new-password"
    ])));
}

#[test]
fn other_fields_are_not() {
    assert!(!is_secret_field(&input(&[
        "type",
        "text",
        "autocomplete",
        "email"
    ])));
    assert!(!is_secret_field(&input(&[])));
    // Named like a card field, but not an input.
    let div = json!({ "nodeName": "DIV", "attributes": ["autocomplete", "cc-number"] });
    assert!(!is_secret_field(&div));
}

#[test]
fn a_part_of_the_tree_keeps_only_what_is_under_it() {
    let nodes = vec![
        json!({ "nodeId": "1", "childIds": ["2", "5"], "backendDOMNodeId": 10 }),
        json!({ "nodeId": "2", "parentId": "1", "childIds": ["3"], "backendDOMNodeId": 20 }),
        json!({ "nodeId": "3", "parentId": "2", "childIds": [], "backendDOMNodeId": 30 }),
        json!({ "nodeId": "5", "parentId": "1", "childIds": [], "backendDOMNodeId": 50 }),
    ];
    let part = snapshot::filter_subtree(&nodes, 20);
    let ids: Vec<_> = part
        .iter()
        .map(|node| node["nodeId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["2", "3"]);
    assert!(part[0].get("parentId").is_none());
    assert!(snapshot::filter_subtree(&nodes, 99).is_empty());
}

#[test]
fn keys_have_names_and_characters() {
    let enter = Key::named("Enter").unwrap();
    assert_eq!((enter.virtual_key, enter.text.as_deref()), (13, Some("\r")));
    let a = Key::named("a").unwrap();
    assert_eq!(
        (a.code.as_str(), a.virtual_key, a.text.as_deref()),
        ("KeyA", 65, Some("a"))
    );
    assert!(Key::named("ArrowDown").unwrap().text.is_none());
    assert!(Key::named("NoSuchKey").is_none());
    assert!(Key::named("").is_none());
}

#[test]
fn an_element_that_has_gone_is_told_apart() {
    assert_eq!(
        gone_or_failed("No node with given id found".into()),
        Trouble::Gone
    );
    assert_eq!(
        gone_or_failed("Node is detached from document".into()),
        Trouble::Gone
    );
    assert_eq!(
        gone_or_failed("something else".into()),
        Trouble::Failed("something else".into())
    );
}

#[test]
fn tab_state_sees_requested_main_frame_navigations() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };
    // Unknown main frame: nothing counts as the page moving.
    assert!(!st.apply_event(&ev(
        "Page.frameRequestedNavigation",
        json!({ "frameId": "main", "url": "https://a.test/x", "disposition": "currentTab" })
    )));
    assert_eq!(st.nav_seq, 0);

    st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "main", "loaderId": "L1", "url": "https://a.test/form" } }),
    ));
    assert_eq!(st.main_url.as_deref(), Some("https://a.test/form"));
    let before = st.nav_seq;

    // Subframes and new-tab dispositions are not this page navigating.
    assert!(!st.apply_event(&ev(
        "Page.frameRequestedNavigation",
        json!({ "frameId": "sub", "url": "https://b.test/", "disposition": "currentTab" })
    )));
    assert!(!st.apply_event(&ev(
        "Page.frameRequestedNavigation",
        json!({ "frameId": "main", "url": "https://b.test/", "disposition": "newTab" })
    )));
    assert_eq!(st.nav_seq, before);
    assert!(st.pending_nav.is_none());

    // A form POST shows up as a main-frame document request with a new loader.
    st.apply_event(&ev(
        "Network.requestWillBeSent",
        json!({
            "requestId": "L2", "loaderId": "L2", "frameId": "main", "type": "Document",
            "request": { "url": "https://a.test/post", "method": "POST" }
        }),
    ));
    assert!(st.nav_seq > before);
    assert_eq!(st.pending_nav.as_deref(), Some("https://a.test/post"));

    st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "main", "loaderId": "L2", "url": "https://a.test/post" } }),
    ));
    assert!(st.pending_nav.is_none());
    assert_eq!(st.loader_id.as_deref(), Some("L2"));

    // A script navigation that never commits ends when the main frame stops.
    assert!(st.apply_event(&ev(
        "Page.frameRequestedNavigation",
        json!({ "frameId": "main", "url": "https://a.test/dl", "reason": "scriptInitiated" })
    )));
    assert!(st.pending_nav.is_some());
    st.apply_event(&ev(
        "Page.frameStoppedLoading",
        json!({ "frameId": "main" }),
    ));
    assert!(st.pending_nav.is_none());
}

#[test]
fn same_document_seq_counts_only_main_frame_within_document_navs() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };
    st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "main", "loaderId": "L1", "url": "https://a.test/" } }),
    ));
    assert_eq!(st.same_document_seq, 0);

    // A subframe changing its hash does not move the counter.
    st.apply_event(&ev(
        "Page.navigatedWithinDocument",
        json!({ "frameId": "sub", "url": "https://b.test/#x" }),
    ));
    assert_eq!(st.same_document_seq, 0);

    // The main frame going back within its document does, and keeps the loader.
    assert!(st.apply_event(&ev(
        "Page.navigatedWithinDocument",
        json!({ "frameId": "main", "url": "https://a.test/#y" }),
    )));
    assert_eq!(st.same_document_seq, 1);
    assert_eq!(st.loader_id.as_deref(), Some("L1"));
    assert_eq!(st.main_url.as_deref(), Some("https://a.test/#y"));

    // A cross-document navigation moves nav_seq but not the counter.
    let nav_before = st.nav_seq;
    st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "main", "loaderId": "L2", "url": "https://a.test/next" } }),
    ));
    assert!(st.nav_seq > nav_before);
    assert_eq!(st.same_document_seq, 1);
}

#[test]
fn an_iframe_stopping_does_not_end_the_page_load() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };
    st.main_frame_id = Some("main".into());
    st.apply_event(&ev(
        "Page.frameStartedLoading",
        json!({ "frameId": "main" }),
    ));
    assert!(st.loading);
    st.apply_event(&ev("Page.frameStoppedLoading", json!({ "frameId": "ad" })));
    assert!(st.loading, "an iframe stopping is not the page stopping");
    st.apply_event(&ev(
        "Page.frameStoppedLoading",
        json!({ "frameId": "main" }),
    ));
    assert!(!st.loading);
}

#[test]
fn network_idle_skips_unread_answers_and_long_lived_requests() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };
    let ago = |ms: u64| Instant::now() - Duration::from_millis(ms);
    let start = Instant::now();

    // A fetch answered whose body the page never reads: no loadingFinished.
    st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({ "requestId": "r1", "request": { "url": "https://a.test/consent", "method": "POST" } }),
        ));
    st.apply_event(&ev(
            "Network.responseReceived",
            json!({ "requestId": "r1", "response": { "url": "https://a.test/consent", "status": 200 } }),
        ));
    assert!(st.network_idle_from(start).is_none(), "just answered");
    st.inflight.get_mut("r1").unwrap().answered = Some(ago(600));
    assert!(
        st.network_idle_from(start).is_some(),
        "answered a while ago"
    );

    // A long poll from before the wait, never answered.
    st.inflight.insert(
        "poll".into(),
        Inflight {
            since: ago(5_000),
            answered: None,
        },
    );
    assert!(st.network_idle_from(start).is_some());
    // The same request started just now still holds the wait.
    st.inflight.get_mut("poll").unwrap().since = Instant::now();
    assert!(st.network_idle_from(start).is_none());
    st.apply_event(&ev(
        "Network.loadingFinished",
        json!({ "requestId": "poll" }),
    ));
    let from = st.network_idle_from(start).unwrap();
    assert!(
        from.elapsed() < Duration::from_millis(100),
        "quiet counts from the last finish"
    );
}

#[test]
fn tab_state_tracks_events_and_caps_logs() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };

    assert!(st.apply_event(&ev("Page.frameStartedLoading", json!({}))));
    assert!(st.loading);

    // Subframe navigation should not bump nav_seq.
    assert!(!st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "sub", "parentId": "main", "loaderId": "sub-1" } })
    )));
    assert_eq!(st.nav_seq, 0);

    // Main frame navigation bumps nav_seq and loader_id.
    assert!(st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "main", "loaderId": "L1" } })
    )));
    assert_eq!(st.nav_seq, 1);
    assert_eq!(st.loader_id.as_deref(), Some("L1"));

    assert!(st.apply_event(&ev("Page.navigatedWithinDocument", json!({}))));
    assert_eq!(st.nav_seq, 2);
    // No main frame id on the event: not counted as same-document.
    assert_eq!(st.same_document_seq, 0);

    assert!(st.apply_event(&ev("Page.loadEventFired", json!({}))));
    assert!(!st.loading);
    assert_eq!(st.load_seq, 1);

    // Favicon is ignored for inflight tracking.
    st.apply_event(&ev(
            "Network.requestWillBeSent",
            json!({ "requestId": "r0", "request": { "url": "https://a.test/favicon.ico", "method": "GET" } }),
        ));
    assert!(st.inflight.is_empty());

    st.apply_event(&ev(
        "Network.requestWillBeSent",
        json!({ "requestId": "r1", "request": { "url": "https://a.test/api", "method": "POST" } }),
    ));
    assert!(st.inflight.contains_key("r1"));

    st.apply_event(&ev(
            "Network.responseReceived",
            json!({ "requestId": "r1", "response": { "url": "https://a.test/api", "status": 201, "mimeType": "application/json" } }),
        ));
    assert_eq!(st.network_logs.len(), 1);
    assert_eq!(st.network_logs[0]["method"], "POST");
    assert_eq!(st.network_logs[0]["status"], 201);

    st.apply_event(&ev("Network.loadingFinished", json!({ "requestId": "r1" })));
    assert!(st.inflight.is_empty());

    // Dialog lifecycle & file chooser counter.
    st.apply_event(&ev(
        "Page.javascriptDialogOpening",
        json!({ "type": "confirm", "message": "Sure?", "defaultPrompt": "" }),
    ));
    assert_eq!(
        st.pending_dialog.as_ref().unwrap()["message"],
        json!("Sure?")
    );
    st.apply_event(&ev("Page.javascriptDialogClosed", json!({})));
    assert!(st.pending_dialog.is_none());

    st.apply_event(&ev("Page.fileChooserOpened", json!({})));
    assert_eq!(st.file_chooser_count, 1);

    // Console cap at MAX_LOGS.
    for i in 0..(MAX_LOGS + 10) {
        st.apply_event(&ev(
                "Runtime.consoleAPICalled",
                json!({ "type": "log", "args": [{ "value": format!("msg-{i}") }], "timestamp": i as f64 }),
            ));
    }
    assert_eq!(st.console_logs.len(), MAX_LOGS);
    assert_eq!(st.console_logs.front().unwrap()["text"], "msg-10");
}

#[test]
fn viewport_info_partitions_visible_above_and_below() {
    let snap = json!({
        "documents": [{
            "nodes": { "backendNodeId": [10, 20, 30, 40] },
            "layout": {
                "nodeIndex": [0, 1, 2, 3],
                "bounds": [
                    [0.0, 50.0, 100.0, 40.0],    // above (y+h = 90 <= 200)
                    [0.0, 250.0, 100.0, 40.0],   // visible (intersects [200, 800])
                    [0.0, 850.0, 100.0, 40.0],   // below (y = 850 >= 800)
                    [0.0, 300.0, 0.0, 0.0]       // zero-sized (ignored)
                ]
            }
        }]
    });
    let ax_nodes = vec![
        json!({ "backendDOMNodeId": 10 }),
        json!({ "backendDOMNodeId": 20 }),
        json!({ "backendDOMNodeId": 30 }),
        json!({ "backendDOMNodeId": 40 }),
    ];
    let vp = compute_viewport_info(&snap, &ax_nodes, 0.0, 200.0, 1000.0, 600.0, 2000.0)
        .expect("viewport info");
    assert!(vp.visible_nodes.contains(&20));
    assert!(!vp.visible_nodes.contains(&10));
    assert!(!vp.visible_nodes.contains(&30));
    assert!(!vp.visible_nodes.contains(&40));
    assert_eq!(vp.above_count, 1);
    assert_eq!(vp.below_count, 1);
    assert_eq!(vp.scroll_y, 200);
    assert_eq!(vp.viewport_height, 600);
    assert_eq!(vp.page_height, 2000);

    // Empty layout falls back to None.
    let empty = json!({ "documents": [{ "nodes": { "backendNodeId": [] }, "layout": { "nodeIndex": [], "bounds": [] } }] });
    assert!(compute_viewport_info(&empty, &ax_nodes, 0.0, 0.0, 1000.0, 600.0, 600.0).is_none());
}

#[test]
fn dead_session_errors_are_recognized() {
    assert!(is_session_dead_error("the page went away"));
    assert!(is_session_dead_error("Session with given id not found"));
    assert!(is_session_dead_error("Target closed"));
    assert!(!is_session_dead_error("No node with given id"));
}

#[test]
fn tab_state_tracks_oopif_child_frames() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };

    // Non-iframe targets (e.g. worker) are ignored.
    assert!(!st.apply_event(&ev(
        "Target.attachedToTarget",
        json!({
            "sessionId": "S-worker",
            "targetInfo": { "type": "worker", "url": "https://a.test/w.js", "title": "" }
        }),
    )));
    assert!(st.child_frames.is_empty());

    // Iframe target is tracked by sessionId.
    assert!(st.apply_event(&ev(
        "Target.attachedToTarget",
        json!({
            "sessionId": "S-iframe-1",
            "targetInfo": {
                "targetId": "T-iframe-1",
                "type": "iframe",
                "url": "https://embed.example/form",
                "title": "Payment"
            }
        }),
    )));
    assert_eq!(st.child_frames.len(), 1);
    assert_eq!(
        st.child_frames.get("S-iframe-1"),
        Some(&ChildFrame {
            target_id: "T-iframe-1".to_string(),
            url: "https://embed.example/form".to_string(),
            title: "Payment".to_string(),
        })
    );
    assert_eq!(
        st.resolve_oopif_session("main", "https://embed.example/form"),
        None
    );
    assert_eq!(
        st.resolve_oopif_session("T-iframe-1", ""),
        Some("S-iframe-1".to_string())
    );
    assert_eq!(
        st.resolve_oopif_session("cef-frame-42", "https://embed.example/form"),
        Some("S-iframe-1".to_string())
    );
    assert_eq!(
        st.resolve_oopif_session("cef-frame-42", "https://embed.example/form/#section"),
        Some("S-iframe-1".to_string())
    );
    assert_eq!(
        st.resolve_oopif_session("cef-frame-99", "https://other.example/"),
        None
    );

    // Detaching removes the child frame.
    assert!(st.apply_event(&ev(
        "Target.detachedFromTarget",
        json!({ "sessionId": "S-iframe-1" }),
    )));
    assert!(st.child_frames.is_empty());
}

#[test]
fn detach_and_evict_missing_target_does_not_panic() {
    Page::detach_and_evict("nonexistent-target-id-for-unit-test");
}

#[test]
fn user_eval_params_ask_v8_to_terminate_at_the_timeout() {
    let params = user_eval_params("while(true){}", Duration::from_millis(1500));
    assert_eq!(params["expression"], "while(true){}");
    assert_eq!(params["timeout"].as_u64(), Some(1500));
    assert_eq!(params["awaitPromise"], true);
    assert_eq!(params["returnByValue"], true);
    let tiny = user_eval_params("1", Duration::from_micros(10));
    assert_eq!(tiny["timeout"].as_u64(), Some(1));
}

#[test]
fn eval_errors_are_classified_as_terminated_or_timed_out() {
    assert!(is_terminated_error("Execution was terminated"));
    assert!(!is_terminated_error("Runtime.evaluate timed out"));
    assert!(is_timeout_error("Runtime.evaluate timed out"));
    assert!(!is_timeout_error("Execution was terminated"));
    assert!(!is_timeout_error("Target closed"));
}

#[test]
fn eval_overrun_message_names_timeout_and_whether_script_was_stopped() {
    let stopped = eval_overrun_message(Duration::from_millis(1500), true);
    assert!(stopped.contains("stopped because it ran past timeout_ms (1500 ms)"));
    let pending = eval_overrun_message(Duration::from_millis(1500), false);
    assert!(pending.contains("timeout_ms (1500 ms)"));
    assert!(!pending.contains("stopped"));
}

#[test]
fn build_rect_clip_translates_frame_offset_and_scroll_and_clamps_size() {
    let clip = build_rect_clip(10.0, 20.0, 120.5, 45.0, (30.0, 40.0), 5.0, 200.0);
    assert_eq!(clip["x"].as_f64(), Some(45.0));
    assert_eq!(clip["y"].as_f64(), Some(260.0));
    assert_eq!(clip["width"].as_f64(), Some(120.5));
    assert_eq!(clip["height"].as_f64(), Some(45.0));
    assert_eq!(clip["scale"].as_i64(), Some(1));

    let tiny = build_rect_clip(0.0, 0.0, 0.25, 0.0, (0.0, 0.0), 0.0, 0.0);
    assert_eq!(tiny["width"].as_f64(), Some(1.0));
    assert_eq!(tiny["height"].as_f64(), Some(1.0));
}

#[test]
fn parse_renderer_rect_reads_valid_rect_and_rejects_missing() {
    let ok = json!({
        "ok": true,
        "x": 50.0,
        "y": 60.0,
        "rect": { "left": 10.0, "top": 20.0, "width": 80.0, "height": 80.0 }
    });
    assert_eq!(
        parse_renderer_rect(&ok).ok(),
        Some((10.0, 20.0, 80.0, 80.0))
    );

    let missing = json!({ "ok": true, "x": 50.0, "y": 60.0 });
    assert!(parse_renderer_rect(&missing).is_err());
}

#[test]
fn parse_key_combo_expands_modifiers_and_preserves_plus_and_meta() {
    assert_eq!(
        parse_key_combo("Shift+ArrowDown", &[]),
        ("ArrowDown".into(), vec!["shift".into()])
    );
    assert_eq!(
        parse_key_combo("Control+a", &[]),
        ("a".into(), vec!["control".into()])
    );
    assert_eq!(
        parse_key_combo("ControlOrMeta+a", &[]),
        ("a".into(), vec!["meta".into()])
    );
    assert_eq!(
        parse_key_combo("CtrlOrMeta+Shift+z", &["alt".into()]),
        (
            "z".into(),
            vec!["meta".into(), "shift".into(), "alt".into()]
        )
    );
    assert_eq!(
        parse_key_combo("Option+ArrowLeft", &[]),
        ("ArrowLeft".into(), vec!["alt".into()])
    );
    assert_eq!(
        parse_key_combo("Meta+w", &[]),
        ("w".into(), vec!["meta".into()])
    );
    assert_eq!(
        parse_key_combo("Command+t", &[]),
        ("t".into(), vec!["meta".into()])
    );
    // Bare "+" stays "+" and "Shift++" keeps "+" as the key.
    assert_eq!(parse_key_combo("+", &[]), ("+".into(), vec![]));
    assert_eq!(
        parse_key_combo("Shift++", &[]),
        ("+".into(), vec!["shift".into()])
    );
    // Deduplicates overlapping extra modifiers.
    assert_eq!(
        parse_key_combo("Ctrl+a", &["control".into(), "shift".into()]),
        ("a".into(), vec!["control".into(), "shift".into()])
    );
}

#[test]
fn mac_editing_commands_cover_shortcuts_without_text_inserts() {
    let held =
        |mods: &[&str]| modifiers_bitmask(&mods.iter().map(|m| m.to_string()).collect::<Vec<_>>());
    let commands = |combo: &str| {
        let (key, mods) = parse_key_combo(combo, &[]);
        mac_editing_commands(&Key::named(&key).unwrap().code, modifiers_bitmask(&mods))
    };
    assert_eq!(commands("Meta+a"), vec!["selectAll"]);
    assert_eq!(commands("ControlOrMeta+a"), vec!["selectAll"]);
    assert_eq!(commands("Meta+z"), vec!["undo"]);
    assert_eq!(commands("Meta+Shift+z"), vec!["redo"]);
    assert_eq!(commands("Meta+x"), vec!["cut"]);
    assert_eq!(commands("Meta+c"), vec!["copy"]);
    assert_eq!(commands("Meta+v"), vec!["paste"]);
    assert_eq!(commands("Meta+ArrowLeft"), vec!["moveToLeftEndOfLine"]);
    assert_eq!(
        commands("Shift+Meta+ArrowRight"),
        vec!["moveToRightEndOfLineAndModifySelection"]
    );
    assert_eq!(commands("Alt+ArrowLeft"), vec!["moveWordLeft"]);
    assert_eq!(commands("Control+a"), vec!["moveToBeginningOfParagraph"]);
    assert_eq!(commands("Control+e"), vec!["moveToEndOfParagraph"]);
    assert_eq!(commands("Backspace"), vec!["deleteBackward"]);
    // insert* commands are dropped; the rest of a list survives.
    assert!(commands("Enter").is_empty());
    assert_eq!(commands("Control+o"), vec!["moveBackward"]);
    // Unbound combos and plain letters send no commands.
    assert!(commands("a").is_empty());
    assert!(commands("Meta+w").is_empty());
    assert!(mac_editing_commands("KeyA", held(&["alt", "meta"])).is_empty());
}

#[test]
fn describe_key_combo_names_modifiers_and_key() {
    let mods = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(describe_key_combo("a", &mods(&["meta"])), "Meta+A");
    assert_eq!(
        describe_key_combo("z", &mods(&["meta", "shift"])),
        "Meta+Shift+Z"
    );
    assert_eq!(
        describe_key_combo("ArrowDown", &mods(&["shift"])),
        "Shift+ArrowDown"
    );
    assert_eq!(describe_key_combo("a", &mods(&["control"])), "Control+A");
    assert_eq!(describe_key_combo("Enter", &[]), "Enter");
    assert_eq!(describe_key_combo("a", &[]), "a");
    assert_eq!(describe_key_combo("+", &mods(&["shift"])), "Shift++");
}

#[test]
fn a_session_holds_live_state_while_rules_or_a_chooser_are_in_force() {
    let mut st = TabState::new();
    assert!(!st.has_live_state());
    st.mock_rules.push(MockRule {
        url_pattern: "*".into(),
        status: 200,
        headers: Vec::new(),
        body: String::new(),
    });
    assert!(st.has_live_state());
    st.mock_rules.clear();
    st.blocks_urls = true;
    assert!(st.has_live_state());
    st.blocks_urls = false;
    st.apply_event(&Event {
        method: "Page.fileChooserOpened".into(),
        params: json!({ "mode": "selectSingle" }),
    });
    assert!(st.has_live_state());
    st.last_file_chooser = None;
    st.raw_state = true;
    assert!(st.has_live_state());
}

#[test]
fn raw_cdp_calls_that_set_or_enable_leave_state_and_reads_do_not() {
    for leaves in [
        "Fetch.enable",
        "Fetch.continueRequest",
        "Emulation.setDeviceMetricsOverride",
        "Network.setExtraHTTPHeaders",
        "Page.addScriptToEvaluateOnNewDocument",
        "Debugger.enable",
    ] {
        assert!(cdp_call_leaves_state(leaves), "{leaves}");
    }
    for not in [
        "Page.getLayoutMetrics",
        "Runtime.evaluate",
        "Fetch.disable",
        "Network.getCookies",
        "nonsense",
    ] {
        assert!(!cdp_call_leaves_state(not), "{not}");
    }
}

#[test]
fn a_page_with_no_session_holds_no_live_state() {
    assert!(!Page::has_live_state("no-such-target"));
}

#[test]
fn file_chooser_captured_and_cleared_on_main_frame_navigation() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };

    assert!(st.last_file_chooser.is_none());
    assert!(st.apply_event(&ev(
        "Page.fileChooserOpened",
        json!({ "backendNodeId": 42, "mode": "selectMultiple" }),
    )));
    assert_eq!(st.file_chooser_count, 1);
    assert_eq!(
        st.last_file_chooser,
        Some(PendingFileChooser {
            backend_node_id: Some(42),
            mode: "selectMultiple".into(),
        })
    );

    // Subframe navigation does NOT clear last_file_chooser.
    assert!(!st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "sub", "parentId": "main", "loaderId": "sub-1" } }),
    )));
    assert!(st.last_file_chooser.is_some());

    // Main-frame navigation DOES clear last_file_chooser.
    assert!(st.apply_event(&ev(
        "Page.frameNavigated",
        json!({ "frame": { "id": "main", "loaderId": "L2" } }),
    )));
    assert!(st.last_file_chooser.is_none());
}

#[test]
fn drag_interpolation_clamps_steps_and_ends_at_target() {
    let pts = interpolate_drag_points((0.0, 0.0), (100.0, 200.0), 4);
    assert_eq!(pts.len(), 4);
    assert_eq!(pts[0], (25.0, 50.0));
    assert_eq!(pts[1], (50.0, 100.0));
    assert_eq!(pts[2], (75.0, 150.0));
    assert_eq!(pts[3], (100.0, 200.0));

    // Clamps 0 -> 1 and 100 -> 50.
    let one = interpolate_drag_points((10.0, 20.0), (30.0, 40.0), 0);
    assert_eq!(one, vec![(30.0, 40.0)]);
    let fifty = interpolate_drag_points((0.0, 0.0), (50.0, 100.0), 100);
    assert_eq!(fifty.len(), 50);
    assert_eq!(*fifty.last().unwrap(), (50.0, 100.0));
}

#[test]
fn cdp_method_validation_allows_all_well_formed_methods() {
    for ok in [
        "Emulation.setGeolocationOverride",
        "DOM.getDocument",
        "CSS.getMatchedStylesForNode",
        "Page.printToPDF",
        "Network.getCookies",
        "Storage.clearCookies",
        "Performance.getMetrics",
        "Accessibility.getFullAXTree",
        "Overlay.highlightNode",
        "Input.dispatchKeyEvent",
        "Runtime.evaluate",
        "Fetch.enable",
        "Security.enable",
        "Log.enable",
        "Audits.enable",
        "Animation.setPlaybackRate",
        "Media.enable",
        "WebAudio.enable",
        "Target.getTargetInfo",
        "Browser.close",
        "Browser.getVersion",
        "SystemInfo.getInfo",
        "Extensions.loadUnpacked",
        "Memory.simulatePressureNotification",
        "HeadlessExperimental.beginFrame",
        "Tethering.bind",
        "Target.createBrowserContext",
        "Target.disposeBrowserContext",
        "Target.createTarget",
        "Target.closeTarget",
        "Target.exposeDevToolsProtocol",
        "Target.setAutoAttach",
    ] {
        assert!(
            is_cdp_method_allowed(ok).is_ok(),
            "expected `{ok}` to be allowed"
        );
    }

    // Malformed method strings are rejected.
    for bad in [
        "",
        "Page",
        ".enable",
        "Page.",
        "Page.enable.extra",
        "Page.enable ",
        "Page/enable",
        "Page.enable_now",
    ] {
        assert!(
            is_cdp_method_allowed(bad).is_err(),
            "expected malformed `{bad}` to be rejected"
        );
    }
}

#[test]
fn mock_rule_matches_supports_substring_and_glob() {
    assert!(!mock_rule_matches("", "https://example.com/api"));
    assert!(mock_rule_matches("*", "https://example.com/api"));
    assert!(mock_rule_matches(
        "/api/v1",
        "https://example.com/api/v1/users"
    ));
    assert!(!mock_rule_matches(
        "/api/v2",
        "https://example.com/api/v1/users"
    ));
    assert!(mock_rule_matches(
        "https://example.com/api/*",
        "https://example.com/api/v1/users"
    ));
    assert!(mock_rule_matches("*.png", "https://cdn.test/img/logo.png"));
    assert!(!mock_rule_matches("*.png", "https://cdn.test/img/logo.jpg"));
    assert!(mock_rule_matches(
        "*/users/*/profile",
        "https://api.test/v1/users/42/profile"
    ));
    assert!(!mock_rule_matches(
        "*/users/*/profile",
        "https://api.test/v1/users/42/settings"
    ));
}

#[test]
fn export_har_builds_valid_har_1_2_from_captured_network_logs() {
    let mut st = TabState::new();
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };

    st.apply_event(&ev(
        "Network.requestWillBeSent",
        json!({
            "requestId": "req-1",
            "type": "Fetch",
            "wallTime": 1700000000.5,
            "request": {
                "url": "https://api.example.test/items",
                "method": "POST",
                "headers": { "Content-Type": "application/json", "X-Token": "abc" },
                "postData": "{\"name\":\"orbit\"}"
            }
        }),
    ));
    st.apply_event(&ev(
        "Network.responseReceived",
        json!({
            "requestId": "req-1",
            "type": "Fetch",
            "response": {
                "url": "https://api.example.test/items",
                "status": 201,
                "mimeType": "application/json",
                "headers": { "X-Created": "1" }
            }
        }),
    ));

    let logs: Vec<Value> = st.network_logs.iter().cloned().collect();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["resource_type"], "Fetch");
    assert_eq!(logs[0]["post_data"], "{\"name\":\"orbit\"}");
    assert_eq!(logs[0]["request_headers"]["X-Token"], "abc");
    assert_eq!(logs[0]["response_headers"]["X-Created"], "1");

    let har = build_har_from_logs(&logs);
    assert_eq!(har["log"]["version"], "1.2");
    assert_eq!(har["log"]["creator"]["name"], "Orbit");
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e["startedDateTime"], "2023-11-14T22:13:20.500Z");
    assert_eq!(e["request"]["method"], "POST");
    assert_eq!(e["request"]["url"], "https://api.example.test/items");
    assert_eq!(e["request"]["postData"]["text"], "{\"name\":\"orbit\"}");
    assert_eq!(e["request"]["bodySize"], 16);
    assert_eq!(e["response"]["status"], 201);
    assert_eq!(e["response"]["content"]["mimeType"], "application/json");
    assert_eq!(e["_resourceType"], "Fetch");
}

#[test]
fn selector_state_wait_js_handles_all_four_states() {
    let sel = Value::from("#submit").to_string();
    for (state, expected_pred) in [
        (SelectorState::Attached, "Boolean(el)"),
        (SelectorState::Detached, "!el"),
        (SelectorState::Visible, "isVisible(el)"),
        (SelectorState::Hidden, "!isVisible(el)"),
    ] {
        let js = selector_state_wait_js(&sel, state, 50);
        assert!(js.contains("MutationObserver"));
        assert!(js.contains("setInterval"));
        assert!(js.contains("getBoundingClientRect"));
        assert!(js.contains("getComputedStyle"));
        assert!(
            js.contains(expected_pred),
            "state {state:?} missing predicate `{expected_pred}`"
        );
    }

    let flag = Arc::new(AtomicBool::new(false));
    assert!(!is_cancelled(None));
    assert!(!is_cancelled(Some(&flag)));
    flag.store(true, Ordering::SeqCst);
    assert!(is_cancelled(Some(&flag)));
}

#[test]
fn find_pierced_node_walks_closed_shadow_roots() {
    let doc_root = json!({
        "nodeType": 9,
        "children": [{
            "nodeType": 1,
            "localName": "div",
            "backendNodeId": 10,
            "attributes": ["id", "host"],
            "shadowRoots": [{
                "nodeType": 11,
                "shadowRootType": "closed",
                "children": [{
                    "nodeType": 1,
                    "localName": "button",
                    "backendNodeId": 42,
                    "attributes": ["id", "secret-btn", "class", "primary action"],
                    "children": [{
                        "nodeType": 3,
                        "nodeValue": "Secret Submit"
                    }]
                }]
            }]
        }]
    });

    assert_eq!(find_pierced_node(&doc_root, "css:#secret-btn"), Some(42));
    assert_eq!(find_pierced_node(&doc_root, "css:button.primary"), Some(42));
    assert_eq!(
        find_pierced_node(&doc_root, "text=\"Secret Submit\""),
        Some(42)
    );
    assert_eq!(find_pierced_node(&doc_root, "text=secret"), Some(42));
    assert_eq!(find_pierced_node(&doc_root, "css:#missing"), None);
}

#[test]
fn stop_runaway_script_returns_false_on_dead_session_and_failed_terminate() {
    let mut terminate_called = false;
    assert!(!decide_stop_runaway_script(
        true,
        || panic!("probe should not run with a pending dialog"),
        || {
            terminate_called = true;
            Ok(json!({}))
        },
    ));
    assert!(!terminate_called);

    assert!(!decide_stop_runaway_script(
        false,
        || Ok(json!(0)),
        || panic!("terminate should not run when isolate is idle"),
    ));

    for dead_or_transport in [
        "Target closed",
        "the page went away",
        "Session with given id not found",
        "Broken pipe",
    ] {
        assert!(!decide_stop_runaway_script(
            false,
            || Err(dead_or_transport.to_string()),
            || panic!("terminate should not run on {dead_or_transport}"),
        ));
    }

    assert!(!decide_stop_runaway_script(
        false,
        || Err("Runtime.evaluate timed out".to_string()),
        || Err("Target closed".to_string()),
    ));

    assert!(decide_stop_runaway_script(
        false,
        || Err("Runtime.evaluate timed out".to_string()),
        || Ok(json!({})),
    ));
}

fn main_frame(url: &str) -> Value {
    json!({ "id": "main", "loaderId": "L1", "url": url })
}

#[test]
fn seeding_recovers_a_navigation_committed_before_attach() {
    // What the 15 s `open` stalls logged: load events seen, the main-frame
    // `Page.frameNavigated` not (it fired before `Page.enable`).
    let ev = |method: &str| Event {
        method: method.to_string(),
        params: json!({}),
    };
    let mut st = TabState::new();
    st.apply_event(&ev("Page.loadEventFired"));
    st.apply_event(&ev("Page.frameStoppedLoading"));
    assert!(
        !is_arrived(&st),
        "the bug: a loaded page that never reads as arrived"
    );

    assert!(st.seed_from_page(&main_frame("http://127.0.0.1/basic"), Some("complete"), 0));
    assert!(is_arrived(&st));
    assert_eq!(st.main_frame_id.as_deref(), Some("main"));
    assert_eq!(st.loader_id.as_deref(), Some("L1"));
}

#[test]
fn seeding_mid_load_waits_for_the_load_event() {
    let mut st = TabState::new();
    st.seed_from_page(
        &main_frame("http://127.0.0.1/basic"),
        Some("interactive"),
        0,
    );
    assert!(st.loading);
    assert!(!is_arrived(&st), "known address, not yet loaded");

    st.apply_event(&Event {
        method: "Page.loadEventFired".into(),
        params: json!({}),
    });
    assert!(is_arrived(&st));
}

#[test]
fn seeding_does_not_undo_a_load_event_that_landed_meanwhile() {
    // readyState was read as "loading", but the load event got there first.
    let mut st = TabState::new();
    st.apply_event(&Event {
        method: "Page.loadEventFired".into(),
        params: json!({}),
    });
    st.seed_from_page(&main_frame("http://127.0.0.1/basic"), Some("loading"), 0);
    assert!(!st.loading);
    assert!(is_arrived(&st));
}

#[test]
fn seeding_keeps_what_events_already_set() {
    let mut st = TabState::new();
    st.main_url = Some("http://127.0.0.1/newer".into());
    st.main_frame_id = Some("main".into());
    st.loader_id = Some("L2".into());
    assert!(!st.seed_from_page(&main_frame("http://127.0.0.1/basic"), Some("complete"), 0));
    assert_eq!(st.main_url.as_deref(), Some("http://127.0.0.1/newer"));
    assert_eq!(st.loader_id.as_deref(), Some("L2"));
}

#[test]
fn arrival_and_dom_watch_spec_helpers() {
    let mut st = TabState::new();
    assert!(!is_arrived(&st));

    st.main_url = Some("about:blank".to_string());
    assert!(!is_arrived(&st));

    st.main_url = Some("https://example.test/page".to_string());
    st.loading = true;
    assert!(!is_arrived(&st));

    st.loading = false;
    assert!(is_arrived(&st));

    assert_eq!(
        dom_watch_spec(Wait::Text, "READY_40MS"),
        json!({ "kind": "text", "text": "READY_40MS" })
    );
    assert_eq!(
        dom_watch_spec(Wait::Selector, "#late-el"),
        json!({ "kind": "selector", "selector": "#late-el", "state": "attached" })
    );
    assert_eq!(
        dom_watch_spec(Wait::SelectorState(SelectorState::Visible), "#late-el"),
        json!({ "kind": "selector", "selector": "#late-el", "state": "visible" })
    );
    assert_eq!(
        dom_watch_spec(Wait::SelectorState(SelectorState::Hidden), "#late-el"),
        json!({ "kind": "selector", "selector": "#late-el", "state": "hidden" })
    );
    assert_eq!(
        dom_watch_spec(Wait::SelectorState(SelectorState::Detached), "#late-el"),
        json!({ "kind": "selector", "selector": "#late-el", "state": "detached" })
    );
}

#[test]
fn network_response_populates_api_index_and_wakes_active_watchers() {
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };
    let mut st = TabState::new();
    st.apply_event(&ev(
        "Network.requestWillBeSent",
        json!({
            "requestId": "req-1",
            "type": "Fetch",
            "request": {
                "url": "https://example.com/api/items?page=1&limit=5",
                "method": "GET",
                "headers": { "X-CSRF-Token": "secret-val" }
            }
        }),
    ));
    // No active network watchers -> returns false, but still records api_index & bumps seq.
    assert!(!st.apply_event(&ev(
        "Network.responseReceived",
        json!({
            "requestId": "req-1",
            "type": "Fetch",
            "response": {
                "url": "https://example.com/api/items?page=1&limit=5",
                "status": 200,
                "mimeType": "application/json"
            }
        })
    )));
    assert_eq!(st.network_seq, 1);
    let apis = st.api_index.list(None, 10);
    assert_eq!(apis.len(), 1);
    assert_eq!(apis[0]["template"], "/api/items");
    assert_eq!(apis[0]["auth_headers"], json!(["x-csrf-token"]));

    // Active network watcher -> apply_event returns true to wake Condvar.
    st.network_watchers = 1;
    assert!(st.apply_event(&ev(
        "Network.responseReceived",
        json!({
            "requestId": "req-2",
            "type": "Fetch",
            "response": {
                "url": "https://example.com/api/items?page=2&limit=5",
                "status": 200,
                "mimeType": "application/json"
            }
        })
    )));
    assert_eq!(st.network_seq, 2);
}

#[test]
fn wait_network_watch_matches_new_entries_and_decrements_watcher_count() {
    let ev = |method: &str, params: Value| Event {
        method: method.to_string(),
        params,
    };
    let state = Arc::new((Mutex::new(TabState::new()), Condvar::new()));
    {
        let mut st = state.0.lock().unwrap();
        st.apply_event(&ev(
            "Network.responseReceived",
            json!({
                "requestId": "old-1",
                "response": {
                    "url": "https://example.com/api/items?page=2",
                    "status": 200,
                    "mimeType": "application/json"
                }
            }),
        ));
    }

    let state_bg = state.clone();
    let handle = thread::spawn(move || {
        let mut st = state_bg.0.lock().unwrap();
        while st.network_watchers == 0 {
            drop(st);
            thread::yield_now();
            st = state_bg.0.lock().unwrap();
        }
        let wake = st.apply_event(&ev(
            "Network.responseReceived",
            json!({
                "requestId": "new-2",
                "response": {
                    "url": "https://example.com/api/items?page=2",
                    "status": 200,
                    "mimeType": "application/json"
                }
            }),
        ));
        assert!(wake);
        state_bg.1.notify_all();
    });

    let cond = WatchCondition {
        kind: "network".into(),
        value: "page=2".into(),
        state: None,
        attribute: None,
        expected: None,
    };
    let hit = wait_network_watch(
        &state,
        &[(3, &cond)],
        Instant::now() + Duration::from_secs(2),
        None,
        None,
    )
    .unwrap()
    .expect("should match new network response");

    assert_eq!(hit.matched_index, 3);
    assert_eq!(hit.kind, "network");
    assert_eq!(hit.value, "page=2");
    assert_eq!(hit.detail["status"], 200);
    assert_eq!(state.0.lock().unwrap().network_watchers, 0);
    handle.join().unwrap();
}

#[test]
fn attach_lock_serializes_same_target_and_prunes_dead_entries() {
    let target_a = "unit-test-attach-lock-target-a";
    let target_b = "unit-test-attach-lock-target-b";
    let lock_a1 = attach_lock_for(target_a);
    let lock_a2 = attach_lock_for(target_a);
    let lock_b = attach_lock_for(target_b);

    assert!(Arc::ptr_eq(&lock_a1, &lock_a2));
    assert!(!Arc::ptr_eq(&lock_a1, &lock_b));

    drop(lock_a1);
    drop(lock_a2);
    drop(lock_b);

    // Next lookup triggers `retain`, pruning released targets.
    let _fresh = attach_lock_for("unit-test-attach-lock-target-c");
    let locks = attach_locks_pool().lock().unwrap();
    assert!(!locks.contains_key(target_a));
    assert!(!locks.contains_key(target_b));
}

#[test]
fn poll_cancellable_rx_aborts_promptly_on_cancel_and_completes_when_ready() {
    let cancel = Arc::new(AtomicBool::new(true));
    let (_tx1, rx1) = mpsc::channel();
    assert!(matches!(
        poll_cancellable_rx(&rx1, &cancel, Instant::now() + Duration::from_secs(5)),
        EvalWaitOutcome::Cancelled
    ));

    let cancel2 = Arc::new(AtomicBool::new(false));
    let (tx2, rx2) = mpsc::channel();
    let cancel2_bg = Arc::clone(&cancel2);
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        cancel2_bg.store(true, Ordering::Release);
        let _keep_tx_alive = tx2;
        thread::sleep(Duration::from_millis(200));
    });
    let started = Instant::now();
    let outcome = poll_cancellable_rx(&rx2, &cancel2, Instant::now() + Duration::from_secs(5));
    assert!(matches!(outcome, EvalWaitOutcome::Cancelled));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cancel wait took too long: {:?}",
        started.elapsed()
    );
    t.join().unwrap();

    let cancel3 = AtomicBool::new(false);
    let (tx3, rx3) = mpsc::channel();
    tx3.send(Ok(json!({ "result": { "value": 42 } }))).unwrap();
    match poll_cancellable_rx(&rx3, &cancel3, Instant::now() + Duration::from_secs(5)) {
        EvalWaitOutcome::Completed(Ok(val)) => assert_eq!(val["result"]["value"], 42),
        _ => panic!("expected completed result"),
    }
}

#[test]
fn secret_field_check_covers_textarea_autocomplete() {
    let secret_textarea = json!({
        "nodeName": "TEXTAREA",
        "backendNodeId": 99,
        "attributes": ["autocomplete", "one-time-code"]
    });
    assert!(is_secret_field(&secret_textarea));
    let plain_textarea = json!({
        "nodeName": "TEXTAREA",
        "backendNodeId": 100,
        "attributes": ["autocomplete", "street-address"]
    });
    assert!(!is_secret_field(&plain_textarea));
}

#[test]
fn page_read_js_walks_same_origin_frames_and_truncates_output() {
    assert!(READ_PAGE_JS.contains("depth < 3"));
    assert!(READ_PAGE_JS.contains("getElementsByTagName('iframe')"));
    assert!(READ_PAGE_JS.contains("getElementsByTagName('frame')"));
    assert!(READ_PAGE_JS.contains("f.contentDocument"));
    assert!(READ_PAGE_JS.contains("[frame: "));

    let short = format_read_output(&json!({
        "title": "Demo",
        "url": "https://example.test",
        "text": "  top\n\nchild  "
    }));
    assert_eq!(short, "Demo\nhttps://example.test\n\ntop\n\nchild");

    let long_text = "a".repeat(MAX_READ + 25);
    let truncated = format_read_output(&json!({
        "title": "Long",
        "url": "https://example.test/long",
        "text": long_text
    }));
    assert!(truncated.contains("\n… (the page goes on; this is the first part of it)"));
    assert!(truncated.starts_with("Long\nhttps://example.test/long\n\n"));
    let body = truncated.split("\n\n").nth(1).unwrap();
    let prefix = body.split('\n').next().unwrap();
    assert_eq!(prefix.chars().count(), MAX_READ);
}
