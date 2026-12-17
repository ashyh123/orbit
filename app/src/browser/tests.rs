use super::spaces::space_switcher_overflow_edges;
use super::toolbar::{
    collapsed_toolbar_toggle_pos, sidebar_titlebar_toggle_pos, MAIN_ISLAND_TOOLBAR_PAD_X,
};
use super::*;

#[test]
fn every_space_icon_has_its_filled_art() {
    use gpui::AssetSource;
    for symbol in SPACE_SYMBOLS {
        let path = format!("icons/{}.svg", filled_symbol(symbol));
        assert!(path.ends_with("-filled.svg"), "{path}");
        let art = crate::assets::Assets.load(&path).unwrap();
        assert!(art.is_some_and(|art| art.starts_with(b"<svg")), "{path}");
    }
    // One that is not a space's own is left as it is.
    assert_eq!(filled_symbol("puzzle"), "puzzle");
}

#[test]
fn reloads_arrow_goes_out_fast_and_comes_all_the_way_back() {
    assert!(nudge(0.).abs() < 1e-5 && nudge(1.).abs() < 1e-5);
    // All the way out a third of the way through, and never past it.
    assert!((nudge(0.32) - 1.).abs() < 1e-3);
    let steps: Vec<f32> = (0..=50).map(|step| nudge(step as f32 / 50.)).collect();
    assert!(steps.iter().all(|turned| (0. ..=1.).contains(turned)));
    // Further out a tenth of the way in than a tenth from the end.
    assert!(nudge(0.1) > nudge(0.9));
}

#[test]
fn an_uploaded_icon_says_whether_it_keeps_its_colors() {
    assert_eq!(custom_icon("svg:0a1b.svg"), Some(("0a1b.svg", false)));
    assert_eq!(custom_icon("svg-color:0a1b.svg"), Some(("0a1b.svg", true)));
    assert_eq!(custom_icon("svg:../x.svg"), None);
    assert_eq!(custom_icon("home"), None);
    assert!(!is_symbol("svg-color:0a1b.svg"));
}

#[test]
fn unpinned_tabs_append_downward_while_pinned_stay_grouped() {
    let mut space = Space {
        id: 1,
        name: "Work".into(),
        icon: String::new(),
        theme: crate::style::theme_preset(0),
        tabs: Vec::new(),
        favorites: Vec::new(),
        last_active: None,
        pins_collapsed: false,
        keep_warm: false,
        folders: Vec::new(),
        profile: None,
        control: None,
        delivered_unread: false,
    };
    space.insert_tab(Tab::unloaded(1, "https://a.test".into(), "A".into(), false));
    space.insert_tab(Tab::unloaded(2, "https://b.test".into(), "B".into(), false));
    space.insert_tab(Tab::unloaded(3, "https://c.test".into(), "C".into(), false));
    let ids: Vec<u64> = space.tabs.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![1, 2, 3]);

    space.insert_tab(Tab::unloaded(
        10,
        "https://p1.test".into(),
        "P1".into(),
        true,
    ));
    space.insert_tab(Tab::unloaded(
        11,
        "https://p2.test".into(),
        "P2".into(),
        true,
    ));
    space.insert_tab(Tab::unloaded(4, "https://d.test".into(), "D".into(), false));
    let ids: Vec<u64> = space.tabs.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![10, 11, 1, 2, 3, 4]);
}

#[test]
fn sidebar_resize_handle_stays_clear_of_page_webview() {
    for width in [SIDEBAR_MIN_WIDTH, SIDEBAR_WIDTH, SIDEBAR_MAX_WIDTH] {
        let (left, hit_width) = sidebar_resize_hit_span(0., width, false);
        assert!(left > 0. && left < width);
        assert!(hit_width >= 10.);
        assert!(left + hit_width <= width + SIDEBAR_DIVIDER_GAP);

        let (float_left, float_hit_width) = sidebar_resize_hit_span(0., width, true);
        assert!(float_left > 0. && float_left < width);
        assert_eq!(float_hit_width, SIDEBAR_RESIZE_INSIDE);
        assert_eq!(float_left + float_hit_width, width);
    }
}

#[test]
fn sidebar_card_is_flush_with_window_edges() {
    let viewport_height = 900.;
    let width = SIDEBAR_WIDTH;

    assert_eq!(
        sidebar_card_rect(viewport_height, width, 1.),
        (0., 0., width, viewport_height)
    );
    assert_eq!(
        sidebar_card_rect(viewport_height, width, 0.),
        (-width, 0., width, viewport_height)
    );
    assert_eq!(
        sidebar_card_rect(viewport_height, width, 0.5),
        (-0.5 * width, 0., width, viewport_height)
    );
}

#[test]
fn sidebar_toggle_position_matches_toolbar_and_sidebar() {
    assert_eq!(
        SIDEBAR_PAD_X + (TRAFFIC_LIGHTS_WIDTH - SIDEBAR_PAD_X),
        sidebar_toggle_left(false)
    );
    assert_eq!(SIDEBAR_PAD_X, sidebar_toggle_left(true));
}

#[test]
fn inset_island_layout_and_corners() {
    assert_eq!(main_island_left(216., 0., true), MAIN_ISLAND_INSET);
    assert_eq!(main_island_left(216., 1., true), 216. + SIDEBAR_DIVIDER_GAP);
    assert_eq!(main_island_left(216., 0., false), 0.);

    assert_eq!(
        effective_traffic_lights_origin(true, false, false),
        (
            TRAFFIC_LIGHTS_ORIGIN.0 + MAIN_ISLAND_INSET,
            TRAFFIC_LIGHTS_ORIGIN.1 + MAIN_ISLAND_INSET
        )
    );
    assert_eq!(
        effective_traffic_lights_origin(true, true, false),
        TRAFFIC_LIGHTS_ORIGIN
    );
    assert_eq!(
        effective_traffic_lights_origin(true, false, true),
        TRAFFIC_LIGHTS_ORIGIN
    );
    assert_eq!(
        effective_traffic_lights_origin_for_layout(true, true, true, false),
        top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
    );
    assert_eq!(
        effective_traffic_lights_origin_for_layout(true, true, false, false),
        top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
    );
    assert_eq!(
        effective_traffic_lights_origin_for_layout(true, true, false, true),
        TRAFFIC_LIGHTS_ORIGIN
    );
    assert_eq!(
        effective_traffic_lights_origin_for_layout(true, false, false, false),
        (
            TRAFFIC_LIGHTS_ORIGIN.0 + MAIN_ISLAND_INSET,
            TRAFFIC_LIGHTS_ORIGIN.1 + MAIN_ISLAND_INSET
        )
    );

    assert_eq!(
        webview_corner_spec(true, false, false),
        (MAIN_ISLAND_RADIUS - 1., true)
    );
    assert_eq!(
        webview_corner_spec(true, false, true),
        (SPLIT_PANE_RADIUS, false)
    );
    assert_eq!(
        webview_corner_spec(false, true, false),
        (PAGE_RADIUS, false)
    );
    assert_eq!(webview_corner_spec(false, false, false), (0., false));
}

#[test]
fn chrome_visibility_normal_and_page_fullscreen_states() {
    assert_eq!(
        chrome_visibility(false, false, false, false),
        ChromeVisibility {
            show_toolbar: true,
            allow_sidebar: true,
            hide_traffic_lights: false,
        }
    );
    assert_eq!(
        chrome_visibility(false, false, false, true),
        ChromeVisibility {
            show_toolbar: true,
            allow_sidebar: true,
            hide_traffic_lights: false,
        }
    );
    // Non-native page fullscreen hides toolbar, sidebar, and traffic lights together.
    assert_eq!(
        chrome_visibility(false, false, true, false),
        ChromeVisibility {
            show_toolbar: false,
            allow_sidebar: false,
            hide_traffic_lights: true,
        }
    );
    // Once macOS native fullscreen is active, AppKit owns the auto-hiding titlebar lights.
    assert_eq!(
        chrome_visibility(false, false, true, true),
        ChromeVisibility {
            show_toolbar: false,
            allow_sidebar: false,
            hide_traffic_lights: false,
        }
    );
    assert_eq!(
        chrome_visibility(true, false, false, false),
        ChromeVisibility {
            show_toolbar: false,
            allow_sidebar: false,
            hide_traffic_lights: true,
        }
    );
    assert_eq!(
        chrome_visibility(true, false, false, true),
        ChromeVisibility {
            show_toolbar: false,
            allow_sidebar: false,
            hide_traffic_lights: false,
        }
    );
    assert_eq!(
        chrome_visibility(false, true, false, false),
        ChromeVisibility {
            show_toolbar: false,
            allow_sidebar: false,
            hide_traffic_lights: false,
        }
    );
}

#[test]
fn chrome_visibility_state_matrix_invariants() {
    for onboarding in [false, true] {
        for is_agent in [false, true] {
            for page_fullscreen in [false, true] {
                for native_fullscreen in [false, true] {
                    let vis =
                        chrome_visibility(onboarding, is_agent, page_fullscreen, native_fullscreen);
                    // AppKit fullscreen titlebar invariant.
                    if native_fullscreen {
                        assert!(
                                !vis.hide_traffic_lights,
                                "traffic lights must stay unhidden in native fullscreen: ({onboarding}, {is_agent}, {page_fullscreen}, {native_fullscreen})"
                            );
                    }
                    // Borderless non-agent windows outside native fullscreen never show traffic lights.
                    if !vis.show_toolbar && !is_agent && !native_fullscreen {
                        assert!(
                                vis.hide_traffic_lights,
                                "traffic lights must hide when toolbar is hidden outside native fullscreen: ({onboarding}, {is_agent}, {page_fullscreen}, {native_fullscreen})"
                            );
                    }
                    // Toolbar and sidebar visibility always stay in lockstep.
                    let normal = !onboarding && !is_agent && !page_fullscreen;
                    assert_eq!(vis.show_toolbar, normal);
                    assert_eq!(vis.allow_sidebar, normal);
                    // Page fullscreen always suppresses toolbar and sidebar.
                    if page_fullscreen {
                        assert!(!vis.show_toolbar);
                        assert!(!vis.allow_sidebar);
                        assert_eq!(vis.hide_traffic_lights, !native_fullscreen);
                    }
                }
            }
        }
    }
}

fn record_closed(history: &mut ClosedTabs<Tab>, url: &str, title: &str) -> ClosedTab<Tab> {
    let close_id = history.record(url.to_string(), title.to_string());
    ClosedTab {
        close_id,
        tab: Tab::unloaded(close_id.0, url.to_string(), title.to_string(), false),
        space: 1,
        favorite: false,
        index: 0,
    }
}

#[test]
fn cap_closed_retains_most_recent_entries() {
    let mut history: ClosedTabs<Tab> = ClosedTabs::default();
    for i in 0..120 {
        let tab = record_closed(
            &mut history,
            &format!("https://example.com/{i}"),
            &format!("Tab {i}"),
        );
        history.remember(UndoBatchKind::CloseTab, vec![tab]);
    }
    assert_eq!(history.entries().len(), CLOSED_KEPT);
    assert_eq!(
        history.entries().first().unwrap().url,
        "https://example.com/20"
    );
    assert_eq!(
        history.entries().last().unwrap().url,
        "https://example.com/119"
    );
}

#[test]
fn reopen_closed_strips_matching_undo_entry_so_undo_does_not_duplicate() {
    let mut history: ClosedTabs<Tab> = ClosedTabs::default();
    let tab = record_closed(&mut history, "https://example.com/a", "A");
    history.remember(UndoBatchKind::CloseTab, vec![tab]);

    let (entry, removed) = history.reopen(0).unwrap();
    assert_eq!(entry.url, "https://example.com/a");
    assert!(removed.is_some());
    assert!(!history.can_undo());
}

#[test]
fn duplicate_url_close_ids_reopen_newest_and_undo_restores_older() {
    let mut history: ClosedTabs<Tab> = ClosedTabs::default();
    let t1 = record_closed(&mut history, "https://example.com/same", "Same 1");
    let id1 = t1.close_id;
    history.remember(UndoBatchKind::CloseTab, vec![t1]);
    let t2 = record_closed(&mut history, "https://example.com/same", "Same 2");
    let id2 = t2.close_id;
    history.remember(UndoBatchKind::CloseTab, vec![t2]);

    let (reopened, removed) = history.reopen(0).unwrap();
    assert_eq!(reopened.close_id, id2);
    assert_eq!(removed.unwrap().close_id, id2);

    let batch = history.undo().unwrap();
    assert_eq!(batch.tabs.len(), 1);
    assert_eq!(batch.tabs[0].close_id, id1);
    assert!(history.entries().is_empty());
}

#[test]
fn clear_batch_reopen_one_leaves_only_remaining_for_undo() {
    let mut history: ClosedTabs<Tab> = ClosedTabs::default();
    let t1 = record_closed(&mut history, "https://example.com/one", "One");
    let id1 = t1.close_id;
    let t2 = record_closed(&mut history, "https://example.com/two", "Two");
    let id2 = t2.close_id;
    history.remember(UndoBatchKind::ClearUnpinned, vec![t1, t2]);

    let (reopened, removed) = history.reopen(0).unwrap();
    assert_eq!(reopened.close_id, id2);
    assert!(removed.is_some());

    let batch = history.undo().unwrap();
    assert_eq!(batch.kind, UndoBatchKind::ClearUnpinned);
    assert_eq!(batch.tabs.len(), 1);
    assert_eq!(batch.tabs[0].close_id, id1);
    assert!(history.entries().is_empty());
}

#[test]
fn undo_close_focus_policy_distinguishes_clear_from_single_close() {
    for (kind, count, expected) in [
        (UndoBatchKind::CloseTab, 1, true),
        (UndoBatchKind::CloseTab, 2, false),
        (UndoBatchKind::ClearUnpinned, 1, false),
        (UndoBatchKind::ClearUnpinned, 2, false),
    ] {
        let mut history: ClosedTabs<Tab> = ClosedTabs::default();
        let tabs = (0..count)
            .map(|i| record_closed(&mut history, &format!("https://example.com/{i}"), "T"))
            .collect();
        history.remember(kind, tabs);
        assert_eq!(history.undo().unwrap().should_focus(), expected);
    }
}

#[test]
fn switching_to_top_tabs_clears_sidebar_transient_state() {
    let mut peeking = true;
    let mut peek_task = Some(());
    let mut sidebar_drag = Some(());

    // Staying in Sidebar leaves transient state untouched.
    assert!(!clear_sidebar_transient_for_layout(
        crate::settings::TabBarLayout::Sidebar,
        &mut peeking,
        &mut peek_task,
        &mut sidebar_drag,
    ));
    assert!(peeking);
    assert!(peek_task.is_some());
    assert!(sidebar_drag.is_some());

    // Switching to Top clears peeking, peek_task, and sidebar_drag.
    assert!(clear_sidebar_transient_for_layout(
        crate::settings::TabBarLayout::Top,
        &mut peeking,
        &mut peek_task,
        &mut sidebar_drag,
    ));
    assert!(!peeking);
    assert!(peek_task.is_none());
    assert!(sidebar_drag.is_none());
}

#[test]
fn bounded_url_set_evicts_oldest_in_fifo_order() {
    let mut urls = BoundedUrlSet::default();
    for i in 0..(RECENT_CLEARED_URLS_CAP + 10) {
        urls.insert(format!("https://example.com/{i}"), RECENT_CLEARED_URLS_CAP);
    }
    assert_eq!(urls.len(), RECENT_CLEARED_URLS_CAP);
    assert!(!urls.contains("https://example.com/0"));
    assert!(!urls.contains("https://example.com/9"));
    assert!(urls.contains("https://example.com/10"));
    assert!(urls.contains(&format!(
        "https://example.com/{}",
        RECENT_CLEARED_URLS_CAP + 9
    )));

    // Re-inserting an existing URL does not evict anything.
    urls.insert("https://example.com/10".into(), RECENT_CLEARED_URLS_CAP);
    assert_eq!(urls.len(), RECENT_CLEARED_URLS_CAP);
    assert!(urls.contains("https://example.com/10"));

    // Removing frees a slot cleanly.
    urls.remove("https://example.com/10");
    assert!(!urls.contains("https://example.com/10"));
    assert_eq!(urls.len(), RECENT_CLEARED_URLS_CAP - 1);
}

#[test]
fn cmd9_last_sidebar_tab_handles_collapsed_folders_and_splits() {
    let mut space = Space::new(1, "Work", "", crate::style::theme_preset(0));
    space.folders.push(folders::Folder {
        id: 100,
        parent: None,
        name: "Collapsed".into(),
        collapsed: true,
    });
    let mut pinned_in_folder_1 = Tab::unloaded(1, "https://p1.test".into(), "P1".into(), true);
    pinned_in_folder_1.folder = Some(100);
    let mut pinned_in_folder_2 = Tab::unloaded(2, "https://p2.test".into(), "P2".into(), true);
    pinned_in_folder_2.folder = Some(100);
    space.tabs = vec![
        pinned_in_folder_1,
        pinned_in_folder_2,
        Tab::unloaded(3, "https://p3.test".into(), "P3".into(), true),
        Tab::unloaded(4, "https://t1.test".into(), "T1".into(), false),
        Tab::unloaded(5, "https://t2.test".into(), "T2".into(), false),
        Tab::unloaded(6, "https://t3.test".into(), "T3".into(), false),
    ];

    // Pair (4, 5) shares one sidebar row (5 is guest), and tabs 1..=2 are
    // inside a collapsed folder: tabs.len() == 6 while sidebar_order is shorter.
    let mut splits = split::Splits::default();
    splits.join(4, 5);
    let compute_order = |space: &Space, splits: &split::Splits, active: Option<u64>| {
        let mut order = space
            .tree()
            .flatten(|id| active == Some(id), space.pins_collapsed);
        order.extend(space.tabs[space.pinned_count()..].iter().map(|tab| tab.id));
        order.retain(|id| !splits.is_guest(*id));
        order
    };

    let order = compute_order(&space, &splits, Some(4));
    assert_eq!(order, vec![3, 4, 6]);
    // Indexing by `tabs.len() - 1` (5) would be out of bounds on `order`;
    // `order.last().copied()` lands directly on the last visible tab (6).
    assert_eq!(order.get(space.tabs.len().saturating_sub(1)), None);
    assert_eq!(order.last().copied(), Some(6));

    // Even with all pinned tabs collapsed too, Cmd+9 still targets the last visible tab.
    space.pins_collapsed = true;
    let order_folded = compute_order(&space, &splits, Some(4));
    assert_eq!(order_folded, vec![4, 6]);
    assert_eq!(order_folded.last().copied(), Some(6));
}

#[test]
fn private_recent_candidates_excludes_archive_and_history() {
    let closed = vec![ClosedEntry {
        close_id: closed_tabs::CloseId(0),
        url: "https://private-session.test/page".to_string(),
        title: "Private Tab".to_string(),
    }];
    let archived = vec![(
        "https://archived.test/item".to_string(),
        "Archived Item".to_string(),
    )];
    let history = vec![(
        "https://regular-history.test/visit".to_string(),
        "Regular Visit".to_string(),
    )];

    let mut private_seen = HashSet::new();
    let private_results = collect_recent_candidates_from_sources(
        true,
        &closed,
        archived.clone(),
        history.clone(),
        &mut private_seen,
        &BoundedUrlSet::default(),
        None,
        10,
    );
    assert_eq!(
        private_results,
        vec![(
            "https://private-session.test/page".to_string(),
            "Private Tab".to_string(),
        )]
    );

    let mut normal_seen = HashSet::new();
    let normal_results = collect_recent_candidates_from_sources(
        false,
        &closed,
        archived,
        history,
        &mut normal_seen,
        &BoundedUrlSet::default(),
        None,
        10,
    );
    assert_eq!(normal_results.len(), 3);
}

#[test]
fn new_tab_url_matches_only_exact_sentinel() {
    assert!(is_new_tab_url(NEW_TAB_URL));
    assert!(!is_new_tab_url("orbit://newtab/"));
    assert!(!is_new_tab_url("https://example.com"));
    assert!(!is_new_tab_url(""));
}

#[test]
fn new_tab_title_and_label_hide_raw_sentinel() {
    let tab = Tab::unloaded(1, NEW_TAB_URL.to_string(), String::new(), false);
    assert!(tab.webview.is_none());
    assert!(is_new_tab_url(&tab.url));
    assert_eq!(tab.name, None);
}

#[test]
fn navigate_new_tab_preserves_pinned_and_favorite_url() {
    // Pinned blank NTP keeps tab.url == NEW_TAB_URL and stages target in resume_url.
    let mut pinned = Tab::unloaded(1, NEW_TAB_URL.to_string(), String::new(), true);
    assert!(apply_new_tab_navigation(
        &mut pinned,
        "https://example.com".to_string(),
        false
    ));
    assert_eq!(pinned.url, NEW_TAB_URL);
    assert_eq!(pinned.resume_url.as_deref(), Some("https://example.com"));
    // Unloading clears resume_url and restores the blank NTP sentinel.
    pinned.resume_url = None;
    assert_eq!(pinned.url, NEW_TAB_URL);

    // Favorite blank NTP behaves the same way even if tab.pinned is false.
    let mut favorite = Tab::unloaded(2, NEW_TAB_URL.to_string(), String::new(), false);
    assert!(apply_new_tab_navigation(
        &mut favorite,
        "https://rust-lang.org".to_string(),
        true
    ));
    assert_eq!(favorite.url, NEW_TAB_URL);
    assert_eq!(
        favorite.resume_url.as_deref(),
        Some("https://rust-lang.org")
    );

    // Already-navigated NTP tab is not overwritten.
    assert!(!apply_new_tab_navigation(
        &mut favorite,
        "https://other.test".to_string(),
        true
    ));
    assert_eq!(
        favorite.resume_url.as_deref(),
        Some("https://rust-lang.org")
    );

    // Unpinned Today blank NTP updates tab.url directly and clears title.
    let mut today = Tab::unloaded(3, NEW_TAB_URL.to_string(), "Old".to_string(), false);
    assert!(apply_new_tab_navigation(
        &mut today,
        "https://docs.rs".to_string(),
        false
    ));
    assert_eq!(today.url, "https://docs.rs");
    assert_eq!(today.title, "");
    assert_eq!(today.resume_url, None);
}

#[test]
fn toast_placement_covers_all_layout_modes() {
    assert_eq!(toast_placement(false, false, false), ToastPlacement::None);
    assert_eq!(toast_placement(false, true, false), ToastPlacement::None);
    assert_eq!(toast_placement(false, true, true), ToastPlacement::None);
    assert_eq!(toast_placement(false, false, true), ToastPlacement::None);
    assert_eq!(
        toast_placement(true, false, false),
        ToastPlacement::Floating
    );
    assert_eq!(toast_placement(true, false, true), ToastPlacement::Floating);
    assert_eq!(toast_placement(true, true, false), ToastPlacement::Sidebar);
    assert_eq!(toast_placement(true, true, true), ToastPlacement::TopStrip);
}

#[test]
fn webview_hides_when_crashed_or_in_spaces_overview() {
    assert!(!webview_should_be_hidden(false, false));
    assert!(webview_should_be_hidden(true, false));
    assert!(webview_should_be_hidden(false, true));
    assert!(webview_should_be_hidden(true, true));
}

#[test]
fn delete_space_confirm_detail_covers_tabs_and_favorites() {
    crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
        assert_eq!(delete_space_confirm_detail(0, 0), "It has no tabs.");
        assert_eq!(
            delete_space_confirm_detail(1, 0),
            "Its tab will be closed. ⌘⇧T reopens it."
        );
        assert_eq!(
            delete_space_confirm_detail(3, 0),
            "Its 3 tabs will be closed. ⌘⇧T reopens them."
        );
        assert_eq!(
            delete_space_confirm_detail(0, 1),
            "Its favorite tab will be closed. ⌘⇧T reopens it."
        );
        assert_eq!(
            delete_space_confirm_detail(0, 2),
            "Its 2 favorite tabs will be closed. ⌘⇧T reopens them."
        );
        assert_eq!(
            delete_space_confirm_detail(2, 1),
            "Its 2 tabs and 1 favorite tab will be closed. ⌘⇧T reopens them."
        );
        assert_eq!(
            delete_space_confirm_detail(1, 3),
            "Its 1 tab and 3 favorite tabs will be closed. ⌘⇧T reopens them."
        );
    });
    crate::i18n::with_language(crate::i18n::UiLanguage::ZhCn, || {
        assert_eq!(delete_space_confirm_detail(0, 0), "其中没有标签页。");
        assert_eq!(
            delete_space_confirm_detail(1, 0),
            "其中的标签页将被关闭。按 ⌘⇧T 可重新打开。"
        );
        assert_eq!(
            delete_space_confirm_detail(2, 0),
            "其中的 2 个标签页将被关闭。按 ⌘⇧T 可重新打开。"
        );
        assert_eq!(
            delete_space_confirm_detail(0, 1),
            "其中的收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"
        );
        assert_eq!(
            delete_space_confirm_detail(0, 2),
            "其中的 2 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"
        );
        assert_eq!(
            delete_space_confirm_detail(2, 3),
            "其中的 2 个标签页和 3 个收藏夹标签页将被关闭。按 ⌘⇧T 可重新打开。"
        );
    });
}

#[test]
fn resolve_clear_unpinned_focus_restores_origin_or_falls_back() {
    // Prompt-activated A is removed; focus returns to original active B.
    assert_eq!(resolve_clear_unpinned_focus(Some(2), &[1, 2, 3]), Some(2));

    // Multiple prompted tabs removed; original active B still wins.
    assert_eq!(resolve_clear_unpinned_focus(Some(5), &[5]), Some(5));

    // Missing origin_active falls back to first remaining tab/favorite.
    assert_eq!(resolve_clear_unpinned_focus(Some(9), &[10, 11]), Some(10));
    assert_eq!(resolve_clear_unpinned_focus(None, &[10, 11]), Some(10));
    assert_eq!(resolve_clear_unpinned_focus(None, &[]), None);
}

#[test]
fn sidebar_toggle_five_state_geometry() {
    // 1. Docked sidebar (Window): unchanged (76, 22) under traffic lights at (14, 15).
    assert_eq!(
        sidebar_titlebar_toggle_pos(SidebarLayout::Window),
        (TRAFFIC_LIGHTS_WIDTH, TITLEBAR_HEIGHT / 2.)
    );
    assert_eq!(
        effective_traffic_lights_origin_for_layout(true, false, true, false),
        TRAFFIC_LIGHTS_ORIGIN
    );

    // 2. Collapsed top toolbar toggle (inset island, windowed): (83, 29).
    let collapsed = collapsed_toolbar_toggle_pos(true, false);
    assert_eq!(collapsed, (83., 29.));

    // 3. Peeking sidebar (inset island, windowed): exact match (83, 29) with collapsed toolbar.
    let peeking = sidebar_titlebar_toggle_pos(SidebarLayout::Peeking);
    assert_eq!(peeking, (83., 29.));
    assert_eq!(peeking, collapsed);

    // Clearance from inset macOS traffic lights (~52pt wide at x = 20, y = 21, height ~14pt).
    let traffic_origin = effective_traffic_lights_origin_for_layout(true, false, false, false);
    let traffic_right_edge = traffic_origin.0 + 52.;
    let traffic_center_y = traffic_origin.1 + 7.;
    assert!(peeking.0 - traffic_right_edge >= 10.);
    assert!((peeking.1 - traffic_center_y).abs() <= 1.);

    // 4. Fullscreen (sidebar & collapsed toolbar): unchanged.
    assert_eq!(
        sidebar_titlebar_toggle_pos(SidebarLayout::Fullscreen),
        (SIDEBAR_PAD_X, TITLEBAR_HEIGHT / 2.)
    );
    assert_eq!(
        collapsed_toolbar_toggle_pos(true, true),
        (
            MAIN_ISLAND_INSET + 1. + MAIN_ISLAND_TOOLBAR_PAD_X,
            MAIN_ISLAND_INSET + 1. + TITLEBAR_HEIGHT / 2.
        )
    );
    assert_eq!(
        collapsed_toolbar_toggle_pos(false, true),
        (MAIN_ISLAND_TOOLBAR_PAD_X, TITLEBAR_HEIGHT / 2.)
    );

    // 5. Top-tabs mode: traffic lights at TOP_TRAFFIC_LIGHTS_ORIGIN, strip offset unchanged.
    assert_eq!(
        effective_traffic_lights_origin_for_layout(true, true, false, false),
        top_tabs::TOP_TRAFFIC_LIGHTS_ORIGIN
    );
    assert_eq!(top_tabs::top_tabs_extra_y(true), 40.);
}

#[test]
fn space_switcher_scroll_overflow_and_index() {
    assert_eq!(space_switcher_overflow_edges(0., 0.), (false, false));
    assert_eq!(space_switcher_overflow_edges(0., 40.), (false, true));
    assert_eq!(space_switcher_overflow_edges(-20., 40.), (true, true));
    assert_eq!(space_switcher_overflow_edges(-40., 40.), (true, false));

    let handle = gpui::ScrollHandle::new();
    assert_eq!(handle.max_offset().x, px(0.));
    handle.scroll_to_item(0);
    handle.scroll_to_item(5);
}
