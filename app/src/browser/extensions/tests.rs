//! Unit tests for runtime extensions and extension windows.

use std::fs;

use base64::Engine as _;
use gpui::{point, px, size, Bounds, Pixels, WindowId};
use serde_json::{json, Value};

use super::toolbar::{names_list, select_toolbar_indices, shown_pins};
use super::types::*;
use super::windows::{
    window_placement, window_title, WINDOW_DEFAULT_HEIGHT, WINDOW_DEFAULT_WIDTH, WINDOW_MAX,
    WINDOW_MIN,
};
use super::*;
use crate::browser::{SIDEBAR_PAD_X, TITLEBAR_HEIGHT};
use crate::extensions::{access::Access, Info};

#[test]
fn only_the_first_few_pins_that_are_here_show() {
    let pinned: Vec<String> = ["a", "gone", "b", "c", "d", "e", "f"]
        .map(String::from)
        .into();
    let shown = shown_pins(&pinned, |key| key != "gone");
    assert_eq!(shown, ["a", "b", "c", "d", "e"]);
    assert_eq!(shown.len(), MAX_PINNED);
    assert!(shown_pins(&pinned, |_| false).is_empty());
}

#[test]
fn manage_entry_includes_pinned_state() {
    let info = Info {
        dir: PathBuf::from("/tmp/ext-one"),
        name: "One".into(),
        version: "1.0".into(),
        description: "Desc".into(),
        enabled: true,
        icon: None,
        popup: None,
        side_panel: None,
        options: None,
        abilities: Vec::new(),
        reach: Vec::new(),
        access: Access::default(),
        commands: Vec::new(),
        oauth2: None,
    };
    assert_eq!(manage_entry(&info, true)["pinned"], Value::Bool(true));
    assert_eq!(manage_entry(&info, false)["pinned"], Value::Bool(false));
}

fn tab(id: i64, active: bool, title: &str) -> Value {
    json!({ "id": id, "windowId": 1, "active": active, "title": title, "url": "https://a/" })
}

fn snapshot(tabs: Vec<Value>) -> Snapshot {
    Snapshot {
        tabs,
        windows: vec![json!({ "id": 1 })],
        focused: 1,
    }
}

fn names(events: &[(&'static str, Value)]) -> Vec<&'static str> {
    events.iter().map(|(name, _)| *name).collect()
}

#[test]
fn a_new_tab_is_created_and_then_activated() {
    let old = snapshot(vec![tab(1, true, "a")]);
    let new = snapshot(vec![tab(1, false, "a"), tab(2, true, "b")]);
    assert_eq!(
        names(&changes(&old, &new)),
        ["tabs.onCreated", "tabs.onActivated"]
    );
}

#[test]
fn a_title_change_says_what_changed() {
    let old = snapshot(vec![tab(1, true, "a")]);
    let new = snapshot(vec![tab(1, true, "b")]);
    let events = changes(&old, &new);
    assert_eq!(names(&events), ["tabs.onUpdated"]);
    assert_eq!(events[0].1[0], 1);
    assert_eq!(events[0].1[1], json!({ "title": "b" }));
}

#[test]
fn a_closed_tab_is_removed() {
    let old = snapshot(vec![tab(1, true, "a"), tab(2, false, "b")]);
    let new = snapshot(vec![tab(1, true, "a")]);
    let events = changes(&old, &new);
    assert_eq!(names(&events), ["tabs.onRemoved"]);
    assert_eq!(events[0].1[1]["isWindowClosing"], false);
}

#[test]
fn nothing_changed_is_no_events() {
    let same = snapshot(vec![tab(1, true, "a")]);
    assert!(changes(&same, &same).is_empty());
}

#[test]
fn badge_colors_come_in_every_shape() {
    assert_eq!(badge_color(&json!([1, 2, 3, 4])), Some(0x01020304));
    assert_eq!(badge_color(&json!("#ff0000")), Some(0xff0000ff));
    assert_eq!(badge_color(&json!("#f00")), Some(0xff0000ff));
    assert_eq!(badge_color(&json!("red")), None);
}

#[test]
fn a_call_is_read_whatever_was_sent() {
    assert_eq!(
        parse_call(r#"{"id":"a:1","method":"state","args":[1]}"#),
        Some(Call {
            id: "a:1".into(),
            method: "state".into(),
            args: vec![json!(1)],
        })
    );
    // Without its arguments, as anything posting to the channel can send.
    assert_eq!(
        parse_call(r#"{"id":"a","method":"action.set"}"#)
            .unwrap()
            .args,
        Vec::<Value>::new()
    );
    assert_eq!(
        parse_call(r#"{"id":"a","method":"x","args":"nope"}"#)
            .unwrap()
            .args,
        Vec::<Value>::new()
    );
    assert_eq!(parse_call("not json"), None);
    assert_eq!(parse_call(r#"{"method":"state"}"#), None);
    assert_eq!(parse_call(r#"{"id":1,"method":"state"}"#), None);
    assert_eq!(parse_call(r#"{"id":"a"}"#), None);
    assert_eq!(parse_call("[]"), None);
    let long = format!(
        r#"{{"id":"{}","method":"state"}}"#,
        "x".repeat(MAX_CALL_ID + 1)
    );
    assert_eq!(parse_call(&long), None);
}

#[test]
fn names_read_as_a_sentence() {
    crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
        let names =
            |list: &[&str]| names_list(&list.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(names(&["1Password"]), "1Password");
        assert_eq!(names(&["A", "B"]), "A and B");
        assert_eq!(names(&["A", "B", "C"]), "A, B and C");
    });
}

#[test]
fn a_badge_color_stays_a_color() {
    assert_eq!(badge_color(&json!([999, 0, 0, 9999])), Some(0xff0000ff));
}

#[test]
fn toolbar_extensions_auto_surface_installed_or_prefer_pinned() {
    assert_eq!(select_toolbar_indices(0, |_| false, 5), Vec::<usize>::new());
    assert_eq!(select_toolbar_indices(3, |_| false, 5), vec![0, 1, 2]);
    assert_eq!(select_toolbar_indices(7, |_| false, 5), vec![0, 1, 2, 3, 4]);
    assert_eq!(
        select_toolbar_indices(6, |i| i == 2 || i == 4, 5),
        vec![2, 4]
    );
}

#[test]
fn set_icon_rejects_path_traversal_and_resolves_inside_extension_dir() {
    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(TINY_PNG_B64)
        .unwrap();
    let root = std::env::temp_dir().join(format!("orbit-ext-icon-test-{}", std::process::id()));
    let ext_dir = root.join("ext");
    let icons_dir = ext_dir.join("icons");
    fs::create_dir_all(&icons_dir).unwrap();
    fs::write(icons_dir.join("active.png"), &png_bytes).unwrap();
    fs::write(root.join("secret.png"), &png_bytes).unwrap();

    assert!(decode_extension_icon_path(&ext_dir, "icons/active.png").is_some());
    assert!(decode_extension_icon_path(&ext_dir, "/icons/active.png").is_some());
    assert!(decode_extension_icon_path(&ext_dir, "../secret.png").is_none());
    assert!(decode_extension_icon_path(&ext_dir, "icons/../../secret.png").is_none());
    assert!(decode_extension_icon_path(&ext_dir, "..\\secret.png").is_none());
    assert!(decode_extension_icon_path(&ext_dir, "icons/missing.png").is_none());
    assert!(decode_extension_icon_path(&ext_dir, "").is_none());

    fs::remove_dir_all(&root).ok();
}

#[test]
fn set_icon_decodes_png_data_url_and_caps_at_128_kib() {
    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let valid = format!("data:image/png;base64,{TINY_PNG_B64}");
    assert!(decode_icon_data_url(&valid).is_some());

    assert!(decode_icon_data_url("data:image/svg+xml;base64,PHN2Zz4=").is_none());
    assert!(decode_icon_data_url("data:image/png;base64,not-valid-b64!").is_none());

    let oversized =
        base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_ICON_DATA_BYTES + 1]);
    assert!(decode_icon_data_url(&format!("data:image/png;base64,{oversized}")).is_none());
}

#[test]
fn windows_update_parses_and_clamps_bounds_focus_and_state() {
    let current = Bounds {
        origin: point(px(100.), px(200.)),
        size: size(px(500.), px(600.)),
    };
    let clamped = windows::parse_window_update(
        &json!({
            "focused": true,
            "state": "normal",
            "left": -99999,
            "top": 99999,
            "width": 50,
            "height": 99999
        }),
        current,
    );
    assert!(clamped.focus);
    assert_eq!(clamped.state, Some(windows::WindowStateUpdate::Normal));
    assert_eq!(clamped.origin, Some(point(px(-3840.), px(2160.))));
    assert_eq!(clamped.size, Some(size(px(200.), px(2160.))));

    let partial = windows::parse_window_update(
        &json!({
            "state": "fullscreen",
            "width": 1280
        }),
        current,
    );
    assert!(!partial.focus);
    assert_eq!(partial.state, Some(windows::WindowStateUpdate::Fullscreen));
    assert_eq!(partial.origin, None);
    assert_eq!(partial.size, Some(size(px(1280.), px(600.))));

    let non_finite = windows::parse_window_update(
        &json!({
            "state": "minimized",
            "width": "bad",
            "left": null
        }),
        current,
    );
    assert_eq!(
        non_finite.state,
        Some(windows::WindowStateUpdate::Minimized)
    );
    assert_eq!(non_finite.origin, None);
    assert_eq!(non_finite.size, None);
}

#[test]
fn action_clicked_args_omits_missing_tab_and_wraps_present_tab() {
    assert_eq!(action_clicked_args(None), None);
    let tab = json!({ "id": 42, "windowId": 1 });
    assert_eq!(action_clicked_args(Some(tab.clone())), Some(json!([tab])));
}

#[test]
fn optional_tab_event_args_omits_tab_when_none_and_includes_when_some() {
    let first = json!("open-panel");
    assert_eq!(
        optional_tab_event_args(first.clone(), None),
        json!(["open-panel"])
    );

    let tab = json!({ "id": 7, "windowId": 2 });
    assert_eq!(
        optional_tab_event_args(first, Some(tab.clone())),
        json!(["open-panel", tab])
    );
}

fn test_anchor(
    anchor_x: f32,
    anchor_y: f32,
    align_right: bool,
    work_area: Bounds<Pixels>,
) -> PopupAnchor {
    PopupAnchor {
        anchor_x: px(anchor_x),
        anchor_y: px(anchor_y),
        align_right,
        display_id: None,
        work_area,
    }
}

#[test]
fn compute_popup_bounds_right_edge_window() {
    // 1280x832 window on 1440x900 display, 316x476 popup right-aligned to toolbar.
    let work_area = Bounds {
        origin: point(px(0.), px(25.)),
        size: size(px(1440.), px(832.)),
    };
    let anchor = test_anchor(
        1280. - SIDEBAR_PAD_X,
        25. + TITLEBAR_HEIGHT + 4.,
        true,
        work_area,
    );
    let bounds = compute_popup_bounds(anchor, size(px(316.), px(476.)));
    assert_eq!(bounds.size, size(px(316.), px(476.)));
    assert_eq!(bounds.origin.x, px(1280. - SIDEBAR_PAD_X - 316.));
    assert_eq!(bounds.origin.y, px(25. + TITLEBAR_HEIGHT + 4.));
}

#[test]
fn compute_popup_bounds_extensions_popover_anchor() {
    let work_area = Bounds {
        origin: point(px(0.), px(25.)),
        size: size(px(1280.), px(800.)),
    };
    let anchor = test_anchor(
        1280. - SIDEBAR_PAD_X,
        25. + TITLEBAR_HEIGHT + 4.,
        true,
        work_area,
    );
    let bounds = compute_popup_bounds(anchor, size(px(360.), px(420.)));
    assert!(f32::from(bounds.origin.x) >= POPUP_MARGIN);
    assert!(f32::from(bounds.origin.x + bounds.size.width) <= 1280. - POPUP_MARGIN);
    assert_eq!(bounds.origin.x, px(1280. - SIDEBAR_PAD_X - 360.));
}

#[test]
fn compute_popup_bounds_dynamic_expand_and_shrink() {
    let work_area = Bounds {
        origin: point(px(0.), px(25.)),
        size: size(px(1440.), px(850.)),
    };
    let anchor = test_anchor(1270., 67., true, work_area);

    let initial = compute_popup_bounds(anchor, size(px(316.), px(300.)));
    assert_eq!(initial.size, size(px(316.), px(300.)));
    assert_eq!(initial.origin.x, px(1270. - 316.));

    let expanded = compute_popup_bounds(anchor, size(px(600.), px(500.)));
    assert_eq!(expanded.size, size(px(600.), px(500.)));
    assert_eq!(expanded.origin.x, px(1270. - 600.));

    let shrunk = compute_popup_bounds(anchor, size(px(316.), px(240.)));
    assert_eq!(shrunk.size, size(px(316.), px(240.)));
    assert_eq!(shrunk.origin.x, px(1270. - 316.));
}

#[test]
fn compute_popup_bounds_bottom_and_dock_clamping() {
    // Dock takes bottom 70px -> work_area bottom is 830.
    let work_area = Bounds {
        origin: point(px(0.), px(25.)),
        size: size(px(1440.), px(805.)),
    };
    // Remaining below y=500 is 830 - 8 - 500 = 322 (>= 160), so height clamps to 322 without shifting y.
    let anchor_mid = test_anchor(1200., 500., true, work_area);
    let clamped = compute_popup_bounds(anchor_mid, size(px(360.), px(500.)));
    assert_eq!(clamped.origin.y, px(500.));
    assert_eq!(clamped.size.height, px(322.));

    // Remaining below y=750 is 830 - 8 - 750 = 72 (< 160), so y shifts upward within work_area.
    let anchor_low = test_anchor(1200., 750., true, work_area);
    let shifted = compute_popup_bounds(anchor_low, size(px(360.), px(400.)));
    assert!(f32::from(shifted.origin.y) >= 25. + POPUP_MARGIN);
    assert!(f32::from(shifted.origin.y + shifted.size.height) <= 830. - POPUP_MARGIN);
    assert!(f32::from(shifted.size.height) >= POPUP_MIN_USABLE_HEIGHT);
}

#[test]
fn compute_popup_bounds_narrow_and_short_screen() {
    let work_area = Bounds {
        origin: point(px(0.), px(25.)),
        size: size(px(320.), px(220.)),
    };
    let anchor = test_anchor(310., 60., true, work_area);
    let bounds = compute_popup_bounds(anchor, size(px(500.), px(500.)));
    assert_eq!(bounds.size.width, px(320. - 2. * POPUP_MARGIN));
    assert!(f32::from(bounds.size.height) <= 220. - 2. * POPUP_MARGIN);
    assert!(f32::from(bounds.origin.x) >= POPUP_MARGIN);
    assert!(f32::from(bounds.origin.y) >= 25. + POPUP_MARGIN);
}

#[test]
fn compute_popup_bounds_nonzero_visible_bounds_origin() {
    // Secondary display or left-side Dock: visible_bounds.origin = (70, 38).
    let work_area = Bounds {
        origin: point(px(70.), px(38.)),
        size: size(px(1200.), px(780.)),
    };
    let anchor = test_anchor(90., 70., true, work_area);
    let bounds = compute_popup_bounds(anchor, size(px(300.), px(200.)));
    assert_eq!(bounds.origin.x, px(70. + POPUP_MARGIN));
    assert_eq!(bounds.origin.y, px(70.));
}

#[test]
fn compute_popup_bounds_fullscreen_display_bounds() {
    // Fullscreen uses display.bounds() starting at (0, 0).
    let work_area = Bounds {
        origin: point(px(0.), px(0.)),
        size: size(px(1440.), px(900.)),
    };
    let anchor = test_anchor(1440. - SIDEBAR_PAD_X, TITLEBAR_HEIGHT + 4., true, work_area);
    let bounds = compute_popup_bounds(anchor, size(px(360.), px(500.)));
    assert_eq!(bounds.origin.x, px(1440. - SIDEBAR_PAD_X - 360.));
    assert_eq!(bounds.origin.y, px(TITLEBAR_HEIGHT + 4.));
}

#[test]
fn compute_popup_bounds_scales_with_zoom_factor() {
    let work_area = Bounds {
        origin: point(px(0.), px(25.)),
        size: size(px(1440.), px(832.)),
    };
    let anchor = test_anchor(1270., 67., true, work_area);
    let zoom = 1.5_f32;
    let bounds = compute_popup_bounds(anchor, size(px(300. * zoom), px(200. * zoom)));
    assert_eq!(bounds.size, size(px(450.), px(300.)));
    assert_eq!(bounds.origin.x, px(1270. - 450.));
}

#[test]
fn popup_matches_window_checks_window_id() {
    let first = WindowId::from(1);
    let second = WindowId::from(2);
    assert!(!popup_matches_window(None, first));
    assert!(popup_matches_window(Some(first), first));
    assert!(!popup_matches_window(Some(second), first));
    assert!(popup_matches_window(Some(second), second));
}

fn screen() -> Bounds<Pixels> {
    Bounds {
        origin: point(px(0.), px(0.)),
        size: size(px(1600.), px(1000.)),
    }
}

#[test]
fn a_window_goes_where_it_asked_while_that_is_on_a_screen() {
    let data = json!({ "left": 100, "top": 50, "width": 360, "height": 620 });
    let placed = window_placement(&data, None, &[screen()]);
    assert_eq!(placed.origin, point(px(100.), px(50.)));
    assert_eq!(placed.size, size(px(360.), px(620.)));
}

#[test]
fn a_window_cannot_hide_off_every_screen() {
    let around = Bounds {
        origin: point(px(200.), px(100.)),
        size: size(px(1000.), px(800.)),
    };
    let data = json!({ "left": 99999, "top": -99999, "width": 400, "height": 400 });
    let placed = window_placement(&data, Some(around), &[screen()]);
    assert_eq!(placed.origin, point(px(500.), px(300.)));
}

#[test]
fn a_window_is_clamped_to_stay_fully_inside_its_screen() {
    // Requested origin is inside the screen, but width/height would extend
    // past the right and bottom edges.
    let data = json!({ "left": 1400, "top": 800, "width": 400, "height": 400 });
    let placed = window_placement(&data, None, &[screen()]);
    assert_eq!(placed.origin, point(px(1200.), px(600.)));
    assert_eq!(placed.size, size(px(400.), px(400.)));

    // Secondary monitor with non-zero origin.
    let secondary = Bounds {
        origin: point(px(1600.), px(100.)),
        size: size(px(1200.), px(800.)),
    };
    let data = json!({ "left": 2600, "top": 700, "width": 400, "height": 400 });
    let placed = window_placement(&data, None, &[screen(), secondary]);
    assert_eq!(placed.origin, point(px(2400.), px(500.)));
    assert_eq!(placed.size, size(px(400.), px(400.)));

    // Centered fallback near an edge is also clamped inside the screen.
    let around_edge = Bounds {
        origin: point(px(1300.), px(700.)),
        size: size(px(500.), px(500.)),
    };
    let placed = window_placement(
        &json!({ "width": 400, "height": 400 }),
        Some(around_edge),
        &[screen()],
    );
    assert_eq!(placed.origin, point(px(1200.), px(600.)));
}

#[test]
fn a_window_stays_a_usable_size() {
    let tiny = window_placement(&json!({ "width": 1, "height": -5 }), None, &[]);
    assert_eq!(tiny.size, size(px(WINDOW_MIN), px(WINDOW_MIN)));
    let huge = window_placement(&json!({ "width": 1e9, "height": 1e9 }), None, &[]);
    assert_eq!(huge.size, size(px(WINDOW_MAX), px(WINDOW_MAX)));
    let any = window_placement(&Value::Null, None, &[]);
    assert_eq!(
        any.size,
        size(px(WINDOW_DEFAULT_WIDTH), px(WINDOW_DEFAULT_HEIGHT))
    );
}

#[test]
fn a_window_on_the_web_says_which_site_it_shows() {
    assert_eq!(
        window_title("https://evil.example/login", "Sign in to Google"),
        "evil.example: Sign in to Google"
    );
    assert_eq!(window_title("https://a.com/x", ""), "a.com");
    assert_eq!(
        window_title("chrome-extension://abc/notification.html", "MetaMask"),
        "MetaMask"
    );
}
