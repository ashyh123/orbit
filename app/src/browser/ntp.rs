//! New Tab Page (NTP): Chrome-inspired start page with optional bookmarks bar,
//! top-right quick links, Google/Sedna wordmark, realbox search with live
//! history/shortcut matching, 2x5 circular shortcut grid with add/edit modal,
//! resume-browsing card, and a slide-out customization drawer.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{
    div, prelude::*, px, rgb, rgba, AnyElement, App, Context, Div, ElementId, Entity, FocusHandle,
    FontWeight, ImageSource, InteractiveElement, KeyDownEvent, MouseButton, RenderImage, Role,
    SharedString, Stateful, Window,
};

use super::{browser_field, profile_key, BrowserWindow, FieldKey};
use crate::{
    history::Entry as HistoryEntry,
    i18n::{is_zh, t, tf},
    ntp_store::{
        add_shortcut, apply_shortcut_edit, badge_color_for_host, normalize_shortcut_url,
        remove_shortcut_by_id, resolve_shortcuts, NtpLogo, NtpPrefs, NtpPrefsStore, NtpShortcut,
        NtpTheme, ResolvedShortcut, ShortcutEditResult, TopSite,
    },
    prefs::load_cached_favicon,
    style::{colors, field_bg, field_hover_bg, icon, is_dark, pill_active_bg, ring_active},
    text_input::{self, TextInput},
    url::{display_host, normalize_url},
};

const MAX_SHORTCUTS: usize = 9;
const MAX_BOOKMARKS_BAR: usize = 8;
const MAX_RESUME_ITEMS: usize = 3;
const MAX_SUGGESTIONS: usize = 6;
const REALBOX_WIDTH: f32 = 560.;
const DRAWER_WIDTH: f32 = 272.;

#[derive(Clone)]
pub(super) struct ShortcutModalState {
    editing_shortcut_id: Option<u64>,
    original_shortcut: Option<NtpShortcut>,
    name_input: Entity<TextInput>,
    url_input: Entity<TextInput>,
    error: Option<SharedString>,
}

pub(super) struct NtpTabDraft {
    pub(super) customize_open: bool,
    pub(super) modal: Option<ShortcutModalState>,
    pub(super) search_input: Option<Entity<TextInput>>,
    pub(super) search_focus: FocusHandle,
    pub(super) modal_name_focus: FocusHandle,
    pub(super) modal_url_focus: FocusHandle,
    pub(super) search_query: String,
    pub(super) search_dropdown_open: bool,
}

impl NtpTabDraft {
    fn new(cx: &mut Context<BrowserWindow>) -> Self {
        Self {
            customize_open: false,
            modal: None,
            search_input: None,
            search_focus: cx.focus_handle(),
            modal_name_focus: cx.focus_handle(),
            modal_url_focus: cx.focus_handle(),
            search_query: String::new(),
            search_dropdown_open: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum NtpDraftKey {
    Tab(u64),
    EmptySpace(u64),
}

impl NtpDraftKey {
    fn id_suffix(self) -> String {
        match self {
            Self::Tab(id) => format!("tab-{id}"),
            Self::EmptySpace(id) => format!("space-{id}"),
        }
    }
}

pub(super) struct NtpState {
    pub(super) private_prefs: NtpPrefs,
    drafts: HashMap<NtpDraftKey, NtpTabDraft>,
}

impl NtpState {
    pub(super) fn new(cx: &mut Context<BrowserWindow>) -> Self {
        let store = NtpPrefsStore::get_or_init(cx);
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        let private_prefs = NtpPrefs {
            show_resume: false,
            ..NtpPrefs::default()
        };
        Self {
            private_prefs,
            drafts: HashMap::new(),
        }
    }

    pub(super) fn draft_key(active: Option<u64>, space_id: u64) -> NtpDraftKey {
        match active {
            Some(id) => NtpDraftKey::Tab(id),
            None => NtpDraftKey::EmptySpace(space_id),
        }
    }

    pub(super) fn draft(&self, key: NtpDraftKey) -> Option<&NtpTabDraft> {
        self.drafts.get(&key)
    }

    pub(super) fn draft_mut(&mut self, key: NtpDraftKey) -> Option<&mut NtpTabDraft> {
        self.drafts.get_mut(&key)
    }

    pub(super) fn ensure_draft(
        &mut self,
        key: NtpDraftKey,
        cx: &mut Context<BrowserWindow>,
    ) -> &mut NtpTabDraft {
        self.drafts
            .entry(key)
            .or_insert_with(|| NtpTabDraft::new(cx))
    }

    pub(super) fn remove_tab(&mut self, tab_id: u64) {
        self.drafts.remove(&NtpDraftKey::Tab(tab_id));
    }

    pub(super) fn remove_space(&mut self, space_id: u64) {
        self.drafts.remove(&NtpDraftKey::EmptySpace(space_id));
    }

    pub(super) fn has_focused_field(&self, window: &Window) -> bool {
        self.drafts.values().any(|draft| {
            draft.search_focus.is_focused(window)
                || draft.modal_name_focus.is_focused(window)
                || draft.modal_url_focus.is_focused(window)
        })
    }
}

#[derive(Clone)]
struct SearchSuggestion {
    title: String,
    url: String,
    host: String,
    badge_color: u32,
}

impl BrowserWindow {
    fn ntp_prefs(&self, cx: &App) -> NtpPrefs {
        if self.is_private() {
            self.ntp.private_prefs.clone()
        } else {
            NtpPrefsStore::global(cx).read(cx).prefs().clone()
        }
    }

    fn update_ntp_prefs(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut NtpPrefs)) {
        if self.is_private() {
            f(&mut self.ntp.private_prefs);
            cx.notify();
        } else {
            let store = NtpPrefsStore::global(cx);
            store.update(cx, |store, cx| store.update(cx, f));
        }
    }

    fn ntp_tab_key(&self) -> NtpDraftKey {
        NtpState::draft_key(self.active, self.space().id)
    }

    pub(super) fn ensure_ntp_search_input_for(
        &mut self,
        tab_id: NtpDraftKey,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let search_focus = {
            let draft = self.ntp.ensure_draft(tab_id, cx);
            if let Some(input) = &draft.search_input {
                return input.clone();
            }
            draft.search_focus.clone()
        };
        let engine = crate::settings::current().engine();
        let placeholder = tf(
            || format!("搜索 {} 或输入网址", engine.name),
            || format!("Search {} or type a URL", engine.name),
        );
        let input = cx.new(|cx| TextInput::new(placeholder, cx).with_focus_handle(search_focus));
        cx.subscribe(&input, move |this, input, _: &text_input::Changed, cx| {
            let text = input.read(cx).text().to_string();
            if let Some(draft) = this.ntp.draft_mut(tab_id) {
                draft.search_query = text;
                draft.search_dropdown_open = true;
            }
            cx.notify();
        })
        .detach();
        self.ntp.ensure_draft(tab_id, cx).search_input = Some(input.clone());
        input
    }

    fn open_ntp_shortcut_modal(
        &mut self,
        tab_id: NtpDraftKey,
        editing_shortcut_id: Option<u64>,
        initial_name: String,
        initial_url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let original_shortcut = editing_shortcut_id.map(|id| NtpShortcut {
            id,
            name: initial_name.clone(),
            url: initial_url.clone(),
        });
        let (modal_name_focus, modal_url_focus) = {
            let draft = self.ntp.ensure_draft(tab_id, cx);
            (
                draft.modal_name_focus.clone(),
                draft.modal_url_focus.clone(),
            )
        };
        let name_input = browser_field(
            t("名称", "Name"),
            initial_name,
            false,
            &modal_name_focus,
            cx,
        );
        let url_input = browser_field(
            t(
                "网址 (如 https://github.com)",
                "URL (e.g. https://github.com)",
            ),
            initial_url,
            false,
            &modal_url_focus,
            cx,
        );
        self.ntp.ensure_draft(tab_id, cx).modal = Some(ShortcutModalState {
            editing_shortcut_id,
            original_shortcut,
            name_input,
            url_input,
            error: None,
        });
        window.focus(&modal_name_focus, cx);
        cx.notify();
    }

    fn close_ntp_shortcut_modal(&mut self, tab_id: NtpDraftKey, cx: &mut Context<Self>) {
        if let Some(draft) = self.ntp.draft_mut(tab_id) {
            draft.modal = None;
            cx.notify();
        }
    }

    fn save_ntp_shortcut_modal(&mut self, tab_id: NtpDraftKey, cx: &mut Context<Self>) {
        let (raw_name, raw_url, editing_shortcut_id, original_shortcut) = {
            let Some(draft) = self.ntp.draft_mut(tab_id) else {
                return;
            };
            let Some(modal) = draft.modal.as_ref() else {
                return;
            };
            (
                modal.name_input.read(cx).text().trim().to_string(),
                modal.url_input.read(cx).text().trim().to_string(),
                modal.editing_shortcut_id,
                modal.original_shortcut.clone(),
            )
        };
        let Some(url) = normalize_shortcut_url(&raw_url) else {
            if let Some(modal) = self.ntp.draft_mut(tab_id).and_then(|d| d.modal.as_mut()) {
                modal.error = Some(SharedString::from(t(
                    "请输入有效的网址",
                    "Please enter a valid URL",
                )));
            }
            cx.notify();
            return;
        };
        let host = display_host(&url);
        let name = if raw_name.is_empty() { host } else { raw_name };

        let mut edit_result = None;
        self.update_ntp_prefs(cx, |prefs| {
            if let (Some(id), Some(original)) = (editing_shortcut_id, original_shortcut.as_ref()) {
                edit_result = Some(apply_shortcut_edit(
                    prefs,
                    id,
                    original,
                    NtpShortcut { id, name, url },
                ));
            } else {
                add_shortcut(prefs, name, url);
                edit_result = Some(ShortcutEditResult::Saved);
            }
        });

        match edit_result {
            Some(ShortcutEditResult::Deleted) => {
                if let Some(modal) = self.ntp.draft_mut(tab_id).and_then(|d| d.modal.as_mut()) {
                    modal.error = Some(SharedString::from(t(
                        "该快捷方式已被其他窗口删除，请重新打开。",
                        "This shortcut was deleted in another window. Please reopen.",
                    )));
                }
            }
            Some(ShortcutEditResult::Conflict) => {
                if let Some(modal) = self.ntp.draft_mut(tab_id).and_then(|d| d.modal.as_mut()) {
                    modal.error = Some(SharedString::from(t(
                        "该快捷方式已在其他窗口修改，请关闭后重新打开。",
                        "This shortcut was modified in another window. Please reopen.",
                    )));
                }
            }
            Some(ShortcutEditResult::Saved) | None => {
                if let Some(draft) = self.ntp.draft_mut(tab_id) {
                    draft.modal = None;
                }
            }
        }
        cx.notify();
    }

    fn remove_ntp_shortcut(&mut self, shortcut: &ResolvedShortcut, cx: &mut Context<Self>) {
        let custom_id = shortcut.custom_id;
        let host = shortcut.host.clone();
        self.update_ntp_prefs(cx, |prefs| {
            if let Some(id) = custom_id {
                remove_shortcut_by_id(prefs, id);
            } else if !host.is_empty()
                && !prefs
                    .hidden_hosts
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&host))
            {
                prefs.hidden_hosts.push(host);
            }
        });
    }

    fn open_from_ntp(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.navigate_active_new_tab(url.clone(), window, cx) {
            self.open_tab(url, window, cx);
        }
    }

    fn submit_ntp_search(
        &mut self,
        tab_id: NtpDraftKey,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = crate::settings::current().engine();
        let Some(url) = normalize_url(query, &engine) else {
            return;
        };
        let input = if let Some(draft) = self.ntp.draft_mut(tab_id) {
            draft.search_dropdown_open = false;
            draft.search_query.clear();
            draft.search_input.clone()
        } else {
            None
        };
        if let Some(input) = input {
            input.update(cx, |field, cx| field.set_text(String::new(), false, cx));
        }
        self.open_from_ntp(url, window, cx);
    }

    fn cached_favicon_for_site(&self, url: &str, host: &str) -> Option<Arc<RenderImage>> {
        if !host.is_empty() {
            if let Some(tab) = self.all_tabs().find(|tab| {
                tab.favicon.is_some() && display_host(&tab.url).eq_ignore_ascii_case(host)
            }) {
                if let Some(icon) = &tab.favicon {
                    return Some(icon.clone());
                }
            }
        }
        if self.is_private() {
            return None;
        }
        load_cached_favicon(url)
    }

    pub(super) fn render_ntp(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let dark = is_dark();
        let prefs = self.ntp_prefs(cx);
        let theme = prefs.theme;
        let canvas = theme.canvas_bg(dark);
        let card = theme.card_bg(dark);

        let (top_history, recent_history) = if self.is_private() {
            (Vec::new(), Vec::new())
        } else {
            let profile = profile_key(self.space().profile.as_deref());
            let history = crate::history::History::global(cx);
            let history = history.read(cx);
            (history.top_sites(&profile, 16), history.recent(&profile, 8))
        };

        let tab_id = self.ntp_tab_key();
        let id_suffix = tab_id.id_suffix();
        let top_sites = top_sites_from_history(&top_history);

        let shortcuts = resolve_shortcuts(&prefs, &top_sites, MAX_SHORTCUTS);
        let search_input = self.ensure_ntp_search_input_for(tab_id, cx);

        let bookmarks_bar = prefs
            .show_bookmarks
            .then(|| self.render_ntp_bookmarks_bar(card, cx))
            .flatten();
        let top_links = self.render_ntp_top_links(cx);
        let engine = crate::settings::current().engine();
        let wordmark = render_ntp_wordmark(prefs.logo, &engine.name, dark);
        let realbox = self.render_ntp_realbox(
            tab_id,
            &search_input,
            &shortcuts,
            &recent_history,
            window,
            cx,
        );
        let shortcuts_grid = prefs
            .show_shortcuts
            .then(|| self.render_ntp_shortcuts(tab_id, &shortcuts, cx));
        let resume_card = prefs
            .show_resume
            .then(|| self.render_ntp_resume_card(&recent_history, card, cx));
        let customize_pill = self.render_ntp_customize_pill(tab_id, card, cx);
        let available_width =
            (f32::from(window.viewport_size().width) - self.sidebar.visible_sidebar_width).max(0.0);
        let drawer_overlay = ntp_drawer_uses_overlay(available_width);
        let customize_drawer = self
            .ntp
            .draft(tab_id)
            .is_some_and(|draft| draft.customize_open)
            .then(|| self.render_ntp_customize_drawer(tab_id, card, drawer_overlay, cx));
        let modal = self
            .ntp
            .draft(tab_id)
            .and_then(|draft| draft.modal.clone())
            .map(|modal| self.render_ntp_modal(tab_id, modal, card, cx));

        div()
            .id(ElementId::Name(format!("ntp-root-{id_suffix}").into()))
            .relative()
            .size_full()
            .bg(rgba(canvas))
            .flex()
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .children(bookmarks_bar)
                    .child(top_links)
                    .child(
                        div()
                            .id(ElementId::Name(
                                format!("ntp-scroll-body-{id_suffix}").into(),
                            ))
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .child(div().flex_1().min_h(px(16.)))
                            .child(
                                div()
                                    .w_full()
                                    .px(px(24.))
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(20.))
                                    .child(wordmark)
                                    .child(realbox)
                                    .children(shortcuts_grid)
                                    .children(resume_card),
                            )
                            .child(div().flex_1().min_h(px(80.))),
                    )
                    .child(customize_pill),
            )
            .children(customize_drawer)
            .children(modal)
    }

    fn render_ntp_bookmarks_bar(&self, card_bg: u32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let space = self.space();
        let items: Vec<(u64, String, String, Option<Arc<RenderImage>>)> = space
            .favorites
            .iter()
            .chain(space.tabs.iter().filter(|tab| tab.pinned))
            .take(MAX_BOOKMARKS_BAR)
            .map(|tab| {
                let url = tab.url(cx);
                let host = display_host(&url);
                let favicon = tab
                    .favicon
                    .clone()
                    .or_else(|| self.cached_favicon_for_site(&url, &host));
                (tab.id, tab.label(cx), host, favicon)
            })
            .collect();

        if items.is_empty() {
            return None;
        }

        Some(
            div()
                .id("ntp-bookmarks-bar")
                .w_full()
                .h(px(34.))
                .px(px(16.))
                .bg(rgba(card_bg))
                .border_b_1()
                .border_color(rgba(colors().stroke))
                .flex()
                .items_center()
                .gap(px(6.))
                .overflow_hidden()
                .children(items.into_iter().map(|(tab_id, label, host, favicon)| {
                    let badge = initial_letter(&label, &host);
                    let badge_color = badge_color_for_host(&host);
                    let icon_el: AnyElement = match favicon {
                        Some(img) => gpui::img(ImageSource::Render(img))
                            .size(px(14.))
                            .rounded(px(3.))
                            .flex_shrink_0()
                            .into_any_element(),
                        None => div()
                            .size(px(14.))
                            .rounded(px(3.))
                            .bg(rgba(badge_color))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(9.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .child(badge)
                            .into_any_element(),
                    };
                    div()
                        .id(ElementId::NamedInteger("ntp-bookmark".into(), tab_id))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .h(px(24.))
                        .max_w(px(140.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(colors().glass_hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.activate(tab_id, window, cx);
                        }))
                        .child(icon_el)
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgba(colors().text_dim))
                                .child(label),
                        )
                }))
                .into_any_element(),
        )
    }

    fn render_ntp_top_links(&self, cx: &mut Context<Self>) -> AnyElement {
        let link_btn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .px(px(10.))
                .py(px(5.))
                .rounded(px(8.))
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(rgba(colors().glass_hover))
                        .text_color(rgba(colors().text))
                })
                .child(label)
        };

        div()
            .w_full()
            .px(px(20.))
            .pt(px(12.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(4.))
            .child(link_btn("ntp-link-gmail", "Gmail").on_click(cx.listener(
                |this, _, window, cx| {
                    this.open_from_ntp("https://mail.google.com".to_string(), window, cx);
                },
            )))
            .child(
                link_btn("ntp-link-images", t("图片", "Images")).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.open_from_ntp("https://images.google.com".to_string(), window, cx);
                    },
                )),
            )
            .child(
                link_btn("ntp-link-spaces", t("空间概览", "Spaces Overview")).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.toggle_spaces_overview(window, cx);
                    }),
                ),
            )
            .child(
                link_btn("ntp-link-import", t("导入数据", "Import")).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.open_settings_tab(Some("import"), window, cx);
                    },
                )),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ntp_realbox(
        &self,
        tab_id: NtpDraftKey,
        search_input: &Entity<TextInput>,
        shortcuts: &[ResolvedShortcut],
        recent_history: &[HistoryEntry],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let engine = crate::settings::current().engine();
        let engine_initial = engine
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "G".to_string());

        let command_bar_open = self.command_bar.is_some();
        let (query, raw_is_focused, dropdown_open) = match self.ntp.draft(tab_id) {
            Some(draft) => (
                draft.search_query.trim().to_lowercase(),
                draft.search_focus.is_focused(window),
                draft.search_dropdown_open,
            ),
            None => (String::new(), false, false),
        };
        let is_focused = !command_bar_open && raw_is_focused;
        let show_dropdown = !command_bar_open && dropdown_open && (is_focused || !query.is_empty());

        let suggestions = if show_dropdown {
            build_search_suggestions(&query, shortcuts, recent_history)
        } else {
            Vec::new()
        };

        let input_for_key = search_input.clone();
        let id_suffix = tab_id.id_suffix();

        div()
            .id(ElementId::Name(
                format!("ntp-realbox-wrap-{id_suffix}").into(),
            ))
            .relative()
            .w(px(REALBOX_WIDTH))
            .max_w_full()
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if let Some(draft) = this.ntp.draft_mut(tab_id) {
                    if draft.search_dropdown_open {
                        draft.search_dropdown_open = false;
                        cx.notify();
                    }
                }
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let composing = input_for_key.read(cx).is_composing();
                if composing {
                    return;
                }
                match FieldKey::of(&event.keystroke) {
                    Some(FieldKey::Submit { .. }) => {
                        cx.stop_propagation();
                        let text = input_for_key.read(cx).text().to_string();
                        this.submit_ntp_search(tab_id, &text, window, cx);
                    }
                    Some(FieldKey::Cancel) => {
                        cx.stop_propagation();
                        if let Some(draft) = this.ntp.draft_mut(tab_id) {
                            draft.search_dropdown_open = false;
                        }
                        cx.notify();
                    }
                    None => {}
                }
            }))
            .child(
                div()
                    .id(ElementId::Name(format!("ntp-realbox-{id_suffix}").into()))
                    .w_full()
                    .h(px(44.))
                    .px(px(14.))
                    .rounded(px(14.))
                    .bg(rgba(field_bg()))
                    .hover(|s| s.bg(rgba(field_hover_bg())))
                    .border_1()
                    .border_color(rgba(if is_focused {
                        colors().accent
                    } else {
                        colors().stroke
                    }))
                    .shadow(vec![gpui::BoxShadow::new(
                        px(0.),
                        px(4.),
                        rgba(colors().raised_shadow).into(),
                    )
                    .blur_radius(px(12.))])
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            let focus = {
                                let draft = this.ntp.ensure_draft(tab_id, cx);
                                draft.search_dropdown_open = true;
                                draft.search_focus.clone()
                            };
                            window.focus(&focus, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .size(px(24.))
                            .rounded_full()
                            .bg(rgba(colors().accent))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(colors().on_accent))
                            .child(engine_initial),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(rgba(colors().text))
                            .child(search_input.clone()),
                    ),
            )
            .when(!suggestions.is_empty(), |wrap| {
                wrap.child(
                    div()
                        .id(ElementId::Name(
                            format!("ntp-realbox-dropdown-{id_suffix}").into(),
                        ))
                        .w_full()
                        .mt(px(6.))
                        .py(px(6.))
                        .rounded(px(16.))
                        .bg(rgba(colors().menu))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                        .shadow(vec![gpui::BoxShadow::new(
                            px(0.),
                            px(8.),
                            rgba(colors().floating_shadow).into(),
                        )
                        .blur_radius(px(18.))])
                        .flex()
                        .flex_col()
                        .children(suggestions.into_iter().enumerate().map(|(idx, item)| {
                            let url = item.url.clone();
                            let favicon = self.cached_favicon_for_site(&item.url, &item.host);
                            let badge = initial_letter(&item.title, &item.host);
                            let icon_el: AnyElement = match favicon {
                                Some(img) => gpui::img(ImageSource::Render(img))
                                    .size(px(18.))
                                    .rounded(px(4.))
                                    .flex_shrink_0()
                                    .into_any_element(),
                                None => div()
                                    .size(px(18.))
                                    .rounded(px(4.))
                                    .bg(rgba(item.badge_color))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xffffff))
                                    .child(badge)
                                    .into_any_element(),
                            };
                            div()
                                .id(ElementId::NamedInteger("ntp-suggest".into(), idx as u64))
                                .role(Role::Button)
                                .aria_label(item.title.clone())
                                .w_full()
                                .px(px(14.))
                                .py(px(8.))
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgba(colors().glass_hover)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(draft) = this.ntp.draft_mut(tab_id) {
                                        draft.search_dropdown_open = false;
                                    }
                                    this.open_from_ntp(url.clone(), window, cx);
                                }))
                                .child(icon_el)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgba(colors().text))
                                        .child(item.title),
                                )
                                .child(
                                    div()
                                        .max_w(px(180.))
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(rgba(colors().text_faint))
                                        .child(item.host),
                                )
                        })),
                )
            })
            .into_any_element()
    }

    fn render_ntp_shortcuts(
        &self,
        tab_id: NtpDraftKey,
        shortcuts: &[ResolvedShortcut],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut tiles: Vec<AnyElement> = shortcuts
            .iter()
            .enumerate()
            .map(|(idx, shortcut)| {
                let open_url = shortcut.url.clone();
                let edit_name = shortcut.name.clone();
                let edit_url = shortcut.url.clone();
                let edit_id = shortcut.custom_id;
                let remove_shortcut = shortcut.clone();
                let favicon = self.cached_favicon_for_site(&shortcut.url, &shortcut.host);
                let badge = initial_letter(&shortcut.name, &shortcut.host);

                let well_inner: AnyElement = match favicon {
                    Some(img) => gpui::img(ImageSource::Render(img))
                        .size(px(24.))
                        .rounded(px(6.))
                        .into_any_element(),
                    None => div()
                        .size(px(28.))
                        .rounded(px(8.))
                        .bg(rgba(shortcut.badge_color))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(badge)
                        .into_any_element(),
                };

                let group_name: SharedString = format!("ntp-shortcut-{idx}").into();

                div()
                    .id(ElementId::NamedInteger("ntp-shortcut".into(), idx as u64))
                    .group(group_name.clone())
                    .relative()
                    .w(px(104.))
                    .py(px(10.))
                    .px(px(6.))
                    .rounded(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(colors().glass_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_from_ntp(open_url.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .size(px(48.))
                            .rounded(px(14.))
                            .bg(rgba(colors().glass))
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .group_hover(group_name.clone(), |s| s.bg(rgba(colors().glass_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(well_inner),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .truncate()
                            .text_xs()
                            .text_color(rgba(colors().text))
                            .child(shortcut.name.clone()),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .opacity(0.)
                            .group_hover(group_name, |s| s.opacity(1.))
                            .child(
                                shortcut_action_button(
                                    "ntp-shortcut-edit",
                                    idx,
                                    "pencil",
                                    shortcut_action_label(true, &shortcut.name),
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_ntp_shortcut_modal(
                                            tab_id,
                                            edit_id,
                                            edit_name.clone(),
                                            edit_url.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                shortcut_action_button(
                                    "ntp-shortcut-remove",
                                    idx,
                                    "x",
                                    shortcut_action_label(false, &shortcut.name),
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_ntp_shortcut(&remove_shortcut, cx);
                                    },
                                )),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        if tiles.len() < 10 {
            let id_suffix = tab_id.id_suffix();
            tiles.push(
                div()
                    .id(ElementId::Name(
                        format!("ntp-shortcut-add-{id_suffix}").into(),
                    ))
                    .group("ntp-shortcut-add")
                    .role(Role::Button)
                    .aria_label(t("添加快捷方式", "Add shortcut"))
                    .w(px(104.))
                    .py(px(10.))
                    .px(px(6.))
                    .rounded(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(colors().glass_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_ntp_shortcut_modal(
                            tab_id,
                            None,
                            String::new(),
                            String::new(),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .size(px(48.))
                            .rounded(px(14.))
                            .bg(rgba(colors().glass))
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .group_hover("ntp-shortcut-add", |s| s.bg(rgba(colors().glass_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("plus", rgba(colors().text_dim))),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .truncate()
                            .text_xs()
                            .text_color(rgba(colors().text_dim))
                            .child(t("添加快捷方式", "Add shortcut")),
                    )
                    .into_any_element(),
            );
        }

        div()
            .id(ElementId::Name(
                format!("ntp-shortcuts-grid-{}", tab_id.id_suffix()).into(),
            ))
            .w(px(REALBOX_WIDTH))
            .max_w_full()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(8.))
            .children(tiles)
            .into_any_element()
    }

    fn render_ntp_resume_card(
        &self,
        recent_history: &[HistoryEntry],
        card_bg: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for entry in recent_history {
            let host = display_host(&entry.url);
            if host.is_empty() || !seen.insert(host.clone()) {
                continue;
            }
            items.push((entry.clone(), host));
            if items.len() >= MAX_RESUME_ITEMS {
                break;
            }
        }

        if items.is_empty() {
            return div().into_any_element();
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);

        div()
            .id("ntp-resume-card")
            .w(px(REALBOX_WIDTH))
            .max_w_full()
            .p(px(14.))
            .rounded(px(16.))
            .bg(rgba(card_bg))
            .border_1()
            .border_color(rgba(colors().stroke))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .px(px(6.))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgba(colors().text_dim))
                    .child(t("继续浏览", "Resume browsing")),
            )
            .children(items.into_iter().enumerate().map(|(idx, (entry, host))| {
                let title = if entry.title.trim().is_empty() {
                    host.clone()
                } else {
                    entry.title.clone()
                };
                let favicon = self.cached_favicon_for_site(&entry.url, &host);
                let badge = initial_letter(&title, &host);
                let badge_color = badge_color_for_host(&host);
                let rel_time = format_relative_time(now_ms, entry.last_visit);
                let open_url = entry.url.clone();

                let icon_el: AnyElement = match favicon {
                    Some(img) => gpui::img(ImageSource::Render(img))
                        .size(px(22.))
                        .rounded(px(5.))
                        .flex_shrink_0()
                        .into_any_element(),
                    None => div()
                        .size(px(22.))
                        .rounded(px(5.))
                        .bg(rgba(badge_color))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(badge)
                        .into_any_element(),
                };

                div()
                    .id(ElementId::NamedInteger("ntp-resume-row".into(), idx as u64))
                    .role(Role::Button)
                    .aria_label(title.clone())
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(colors().glass_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_from_ntp(open_url.clone(), window, cx);
                    }))
                    .child(icon_el)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(colors().text))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(rgba(colors().text_faint))
                                    .child(host),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(rgba(colors().text_faint))
                            .child(rel_time),
                    )
            }))
            .into_any_element()
    }

    fn render_ntp_customize_pill(
        &self,
        tab_id: NtpDraftKey,
        card_bg: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(ElementId::Name(
                format!("ntp-customize-pill-{}", tab_id.id_suffix()).into(),
            ))
            .role(Role::Button)
            .aria_label(t("自定义", "Customize"))
            .occlude()
            .absolute()
            .bottom(px(20.))
            .right(px(20.))
            .h(px(32.))
            .px(px(12.))
            .rounded_full()
            .bg(rgba(card_bg))
            .border_1()
            .border_color(rgba(colors().stroke))
            .shadow(vec![gpui::BoxShadow::new(
                px(0.),
                px(2.),
                rgba(colors().raised_shadow).into(),
            )
            .blur_radius(px(8.))])
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(colors().glass_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                let draft = this.ntp.ensure_draft(tab_id, cx);
                draft.customize_open = !draft.customize_open;
                cx.notify();
            }))
            .child(icon("pencil", rgba(colors().text_dim)))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(colors().text))
                    .child(t("自定义", "Customize")),
            )
            .into_any_element()
    }

    fn render_ntp_customize_drawer(
        &self,
        tab_id: NtpDraftKey,
        card_bg: u32,
        overlay: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let prefs = self.ntp_prefs(cx);
        let current_theme = prefs.theme;
        let engine = crate::settings::current().engine();
        let (effective_logo, google_available) = ntp_logo_ui_state(prefs.logo, &engine.name);

        let toggle_row = |id: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(|s| s.bg(rgba(colors().glass_hover)))
                .child(div().text_xs().text_color(rgba(colors().text)).child(label))
                .child(
                    div()
                        .w(px(32.))
                        .h(px(18.))
                        .px(px(2.))
                        .rounded_full()
                        .bg(rgba(if enabled {
                            colors().accent
                        } else {
                            colors().stroke
                        }))
                        .flex()
                        .items_center()
                        .justify_end()
                        .when(!enabled, |d| d.justify_start())
                        .child(div().size(px(14.)).rounded_full().bg(rgb(0xffffff))),
                )
        };

        let id_suffix = tab_id.id_suffix();
        div()
            .id(ElementId::Name(
                format!("ntp-customize-drawer-{id_suffix}").into(),
            ))
            .w(px(DRAWER_WIDTH))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_y_scroll()
            .when(overlay, |d| {
                d.absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(px(DRAWER_WIDTH))
                    .max_w_full()
                    .occlude()
            })
            .bg(rgba(card_bg))
            .border_l_1()
            .border_color(rgba(colors().stroke))
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgba(colors().text))
                            .child(t("自定义新标签页", "Customize New Tab")),
                    )
                    .child(
                        div()
                            .id(ElementId::Name(
                                format!("ntp-customize-close-{id_suffix}").into(),
                            ))
                            .role(Role::Button)
                            .aria_label(t("关闭自定义面板", "Close customize panel"))
                            .size(px(24.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(colors().glass_hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(draft) = this.ntp.draft_mut(tab_id) {
                                    draft.customize_open = false;
                                }
                                cx.notify();
                            }))
                            .child(icon("x", rgba(colors().text_dim))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text_dim))
                            .child(t("主题配色", "Theme")),
                    )
                    .child(
                        div().flex().flex_wrap().gap(px(8.)).children(
                            NtpTheme::ALL
                                .iter()
                                .copied()
                                .enumerate()
                                .map(|(idx, theme)| {
                                    let active = theme == current_theme;
                                    div()
                                        .id(ElementId::NamedInteger(
                                            "ntp-theme-swatch".into(),
                                            idx as u64,
                                        ))
                                        .role(Role::Button)
                                        .aria_label(ntp_theme_label(theme))
                                        .size(px(32.))
                                        .rounded_full()
                                        .bg(rgba(theme.swatch_bg()))
                                        .border_2()
                                        .border_color(rgba(if active {
                                            colors().accent
                                        } else {
                                            colors().stroke
                                        }))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_ntp_prefs(cx, |prefs| {
                                                prefs.theme = theme;
                                            });
                                        }))
                                }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text_dim))
                            .child(t("标志样式", "Logo")),
                    )
                    .child(
                        div().flex().gap(px(8.)).children(
                            [
                                ("ntp-logo-google", "Google", NtpLogo::Google),
                                ("ntp-logo-sedna", "Sedna", NtpLogo::Sedna),
                            ]
                            .into_iter()
                            .map(|(id, label, logo)| {
                                let active = effective_logo == logo;
                                let enabled = logo != NtpLogo::Google || google_available;
                                div()
                                    .id(id)
                                    .role(Role::Button)
                                    .aria_label(label)
                                    .flex_1()
                                    .py(px(6.))
                                    .rounded(px(8.))
                                    .bg(rgba(if active {
                                        pill_active_bg()
                                    } else {
                                        colors().glass
                                    }))
                                    .border_1()
                                    .border_color(rgba(if active {
                                        ring_active()
                                    } else {
                                        colors().stroke
                                    }))
                                    .text_center()
                                    .text_xs()
                                    .text_color(rgba(colors().text))
                                    .when(!enabled, |d| d.opacity(0.45))
                                    .when(enabled, |d| {
                                        d.cursor_pointer().on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                this.update_ntp_prefs(cx, |prefs| {
                                                    prefs.logo = logo;
                                                });
                                            },
                                        ))
                                    })
                                    .child(label)
                            }),
                        ),
                    )
                    .when(!google_available, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgba(colors().text_dim))
                                .child(tf(
                                    || {
                                        format!(
                                            "Google 标志仅在使用 Google 搜索时生效（当前使用 {}，显示 Sedna）",
                                            engine.name
                                        )
                                    },
                                    || {
                                        format!(
                                            "Google logo applies only with Google search (using {}, showing Sedna)",
                                            engine.name
                                        )
                                    },
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text_dim))
                            .child(t("显示内容", "Sections")),
                    )
                    .child(
                        toggle_row(
                            "ntp-toggle-shortcuts",
                            t("快捷方式", "Shortcuts"),
                            prefs.show_shortcuts,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_ntp_prefs(cx, |prefs| {
                                prefs.show_shortcuts = !prefs.show_shortcuts;
                            });
                        })),
                    )
                    .child(
                        toggle_row(
                            "ntp-toggle-resume",
                            t("继续浏览", "Resume browsing"),
                            prefs.show_resume,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_ntp_prefs(cx, |prefs| {
                                prefs.show_resume = !prefs.show_resume;
                            });
                        })),
                    )
                    .child(
                        toggle_row(
                            "ntp-toggle-bookmarks",
                            t("书签栏", "Bookmarks bar"),
                            prefs.show_bookmarks,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_ntp_prefs(cx, |prefs| {
                                prefs.show_bookmarks = !prefs.show_bookmarks;
                            });
                        })),
                    ),
            )
            .into_any_element()
    }

    fn render_ntp_modal(
        &self,
        tab_id: NtpDraftKey,
        modal: ShortcutModalState,
        card_bg: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = if modal.editing_shortcut_id.is_some() {
            t("编辑快捷方式", "Edit shortcut")
        } else {
            t("添加快捷方式", "Add shortcut")
        };
        let name_input = modal.name_input.clone();
        let url_input = modal.url_input.clone();
        let id_suffix = tab_id.id_suffix();

        div()
            .id(ElementId::Name(
                format!("ntp-shortcut-modal-backdrop-{id_suffix}").into(),
            ))
            .absolute()
            .inset_0()
            .bg(rgba(0x00000066))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.close_ntp_shortcut_modal(tab_id, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if name_input.read(cx).is_composing() || url_input.read(cx).is_composing() {
                    return;
                }
                match FieldKey::of(&event.keystroke) {
                    Some(FieldKey::Submit { .. }) => {
                        cx.stop_propagation();
                        this.save_ntp_shortcut_modal(tab_id, cx);
                    }
                    Some(FieldKey::Cancel) => {
                        cx.stop_propagation();
                        this.close_ntp_shortcut_modal(tab_id, cx);
                    }
                    None => {}
                }
            }))
            .child(
                div()
                    .id(ElementId::Name(
                        format!("ntp-shortcut-modal-{id_suffix}").into(),
                    ))
                    .w(px(380.))
                    .max_w_full()
                    .p(px(20.))
                    .rounded(px(16.))
                    .bg(rgba(colors().menu))
                    .border_1()
                    .border_color(rgba(colors().stroke))
                    .shadow(vec![gpui::BoxShadow::new(
                        px(0.),
                        px(12.),
                        rgba(colors().floating_shadow).into(),
                    )
                    .blur_radius(px(28.))])
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgba(colors().text))
                            .child(title),
                    )
                    .child(modal_input_field(
                        t("名称", "Name"),
                        modal.name_input,
                        card_bg,
                    ))
                    .child(modal_input_field(
                        t("网址", "URL"),
                        modal.url_input,
                        card_bg,
                    ))
                    .when_some(modal.error, |d, err| {
                        d.child(div().text_xs().text_color(rgba(colors().danger)).child(err))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id(ElementId::Name(
                                        format!("ntp-modal-cancel-{id_suffix}").into(),
                                    ))
                                    .role(Role::Button)
                                    .aria_label(t("取消", "Cancel"))
                                    .px(px(14.))
                                    .py(px(6.))
                                    .rounded(px(8.))
                                    .bg(rgba(colors().glass))
                                    .border_1()
                                    .border_color(rgba(colors().stroke))
                                    .text_xs()
                                    .text_color(rgba(colors().text))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba(colors().glass_hover)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.close_ntp_shortcut_modal(tab_id, cx);
                                    }))
                                    .child(t("取消", "Cancel")),
                            )
                            .child(
                                div()
                                    .id(ElementId::Name(
                                        format!("ntp-modal-done-{id_suffix}").into(),
                                    ))
                                    .role(Role::Button)
                                    .aria_label(t("完成", "Done"))
                                    .px(px(14.))
                                    .py(px(6.))
                                    .rounded(px(8.))
                                    .bg(rgba(colors().accent))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(colors().on_accent))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.save_ntp_shortcut_modal(tab_id, cx);
                                    }))
                                    .child(t("完成", "Done")),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn ntp_theme_label(theme: NtpTheme) -> &'static str {
    match theme {
        NtpTheme::Charcoal => t("炭灰", "Charcoal"),
        NtpTheme::Oled => t("纯黑", "OLED"),
        NtpTheme::Indigo => t("靛蓝", "Indigo"),
        NtpTheme::Forest => t("森绿", "Forest"),
        NtpTheme::Rose => t("玫红", "Rose"),
    }
}

fn shortcut_action_label(edit: bool, name: &str) -> String {
    let trimmed = name.trim();
    if edit {
        if trimmed.is_empty() {
            t("编辑快捷方式", "Edit shortcut").to_string()
        } else {
            tf(
                || format!("编辑快捷方式 {trimmed}"),
                || format!("Edit shortcut {trimmed}"),
            )
        }
    } else if trimmed.is_empty() {
        t("移除快捷方式", "Remove shortcut").to_string()
    } else {
        tf(
            || format!("移除快捷方式 {trimmed}"),
            || format!("Remove shortcut {trimmed}"),
        )
    }
}

fn shortcut_action_button(
    id_prefix: &'static str,
    idx: usize,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    cx: &mut Context<BrowserWindow>,
) -> Stateful<Div> {
    div()
        .id(ElementId::NamedInteger(id_prefix.into(), idx as u64))
        .role(Role::Button)
        .aria_label(label)
        .size(px(20.))
        .rounded_full()
        .bg(rgba(colors().menu))
        .border_1()
        .border_color(rgba(colors().stroke))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| cx.stop_propagation()),
        )
        .child(icon(icon_name, rgba(colors().text_dim)))
}

fn modal_input_field(label: &'static str, input: Entity<TextInput>, card_bg: u32) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_xs()
                .text_color(rgba(colors().text_dim))
                .child(label),
        )
        .child(
            div()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(rgba(card_bg))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_sm()
                .text_color(rgba(colors().text))
                .child(input),
        )
}

fn top_sites_from_history(entries: &[HistoryEntry]) -> Vec<TopSite> {
    entries
        .iter()
        .map(|entry| {
            let trimmed = entry.title.trim();
            let name = if trimmed.is_empty() {
                display_host(&entry.url)
            } else {
                trimmed.to_string()
            };
            TopSite {
                name,
                url: entry.url.clone(),
            }
        })
        .collect()
}

fn ntp_drawer_uses_overlay(viewport_width: f32) -> bool {
    viewport_width < REALBOX_WIDTH + DRAWER_WIDTH + 48.0
}

fn effective_ntp_logo(logo: NtpLogo, engine_name: &str) -> NtpLogo {
    match logo {
        NtpLogo::Sedna => NtpLogo::Sedna,
        NtpLogo::Google if engine_name.eq_ignore_ascii_case("google") => NtpLogo::Google,
        NtpLogo::Google => NtpLogo::Sedna,
    }
}

fn ntp_logo_ui_state(prefs_logo: NtpLogo, engine_name: &str) -> (NtpLogo, bool) {
    (
        effective_ntp_logo(prefs_logo, engine_name),
        engine_name.eq_ignore_ascii_case("google"),
    )
}

fn render_ntp_wordmark(logo: NtpLogo, engine_name: &str, dark: bool) -> AnyElement {
    match effective_ntp_logo(logo, engine_name) {
        NtpLogo::Sedna => div()
            .py(px(4.))
            .text_size(px(36.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgba(colors().text))
            .child("Sedna")
            .into_any_element(),
        NtpLogo::Google => {
            if dark {
                div()
                    .text_size(px(52.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xe8eaed))
                    .child("Google")
                    .into_any_element()
            } else {
                const LETTERS: [(&str, u32); 6] = [
                    ("G", 0x4285f4),
                    ("o", 0xea4335),
                    ("o", 0xfbbc05),
                    ("g", 0x4285f4),
                    ("l", 0x34a853),
                    ("e", 0xea4335),
                ];
                div()
                    .flex()
                    .items_baseline()
                    .children(LETTERS.into_iter().map(|(ch, color)| {
                        div()
                            .text_size(px(52.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(color))
                            .child(ch)
                    }))
                    .into_any_element()
            }
        }
    }
}

fn build_search_suggestions(
    query: &str,
    shortcuts: &[ResolvedShortcut],
    recent_history: &[HistoryEntry],
) -> Vec<SearchSuggestion> {
    let mut out = Vec::new();
    let mut seen_urls = HashSet::new();

    for shortcut in shortcuts {
        if out.len() >= MAX_SUGGESTIONS {
            break;
        }
        let matches = query.is_empty()
            || shortcut.name.to_lowercase().contains(query)
            || shortcut.host.to_lowercase().contains(query)
            || shortcut.url.to_lowercase().contains(query);
        if matches && seen_urls.insert(shortcut.url.clone()) {
            out.push(SearchSuggestion {
                title: shortcut.name.clone(),
                url: shortcut.url.clone(),
                host: shortcut.host.clone(),
                badge_color: shortcut.badge_color,
            });
        }
    }

    for entry in recent_history {
        if out.len() >= MAX_SUGGESTIONS {
            break;
        }
        let host = display_host(&entry.url);
        let title = if entry.title.trim().is_empty() {
            host.clone()
        } else {
            entry.title.clone()
        };
        let matches = query.is_empty()
            || title.to_lowercase().contains(query)
            || entry.url.to_lowercase().contains(query)
            || host.to_lowercase().contains(query);
        if matches && seen_urls.insert(entry.url.clone()) {
            out.push(SearchSuggestion {
                title,
                url: entry.url.clone(),
                badge_color: badge_color_for_host(&host),
                host,
            });
        }
    }

    out
}

fn initial_letter(name: &str, host: &str) -> String {
    let source = if !name.trim().is_empty() { name } else { host };
    source
        .trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

fn format_relative_time(now_ms: f64, last_visit_ms: f64) -> String {
    let diff_secs = ((now_ms - last_visit_ms) / 1000.0).max(0.0) as u64;
    if diff_secs < 60 {
        t("刚刚", "Just now").to_string()
    } else if diff_secs < 3600 {
        let mins = (diff_secs / 60).max(1);
        if is_zh() {
            format!("{mins} 分钟前")
        } else {
            format!("{mins}m ago")
        }
    } else if diff_secs < 86_400 {
        let hours = (diff_secs / 3600).max(1);
        if is_zh() {
            format!("{hours} 小时前")
        } else {
            format!("{hours}h ago")
        }
    } else {
        let days = (diff_secs / 86_400).max(1);
        if is_zh() {
            format!("{days} 天前")
        } else {
            format!("{days}d ago")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntp_store::update_ntp_prefs_at;

    #[test]
    fn top_sites_from_history_maps_name_and_url_correctly() {
        let entries = vec![
            HistoryEntry::new("https://manual.test/guide", "Docs", 5, 1, 100.0).unwrap(),
            HistoryEntry::new("https://second.test/path?q=1", "  A title  ", 4, 1, 90.0).unwrap(),
            HistoryEntry::new("https://empty.test/home", "   ", 3, 0, 80.0).unwrap(),
        ];

        let sites = top_sites_from_history(&entries);
        assert_eq!(
            sites,
            vec![
                TopSite {
                    name: "Docs".to_string(),
                    url: "https://manual.test/guide".to_string(),
                },
                TopSite {
                    name: "A title".to_string(),
                    url: "https://second.test/path?q=1".to_string(),
                },
                TopSite {
                    name: "empty.test".to_string(),
                    url: "https://empty.test/home".to_string(),
                },
            ]
        );

        let resolved = resolve_shortcuts(&NtpPrefs::default(), &sites, MAX_SHORTCUTS);
        assert_eq!(resolved[0].name, "Docs");
        assert_eq!(resolved[0].url, "https://manual.test/guide");
        assert_eq!(resolved[1].name, "A title");
        assert_eq!(resolved[1].url, "https://second.test/path?q=1");
        assert_eq!(resolved[2].name, "empty.test");
        assert_eq!(resolved[2].url, "https://empty.test/home");
    }

    #[test]
    fn private_ntp_prefs_and_history_stay_isolated_from_shared_disk_state() {
        let dir = std::env::temp_dir().join(format!(
            "orbit-ntp-private-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let shared_path = dir.join("ntp_prefs.json");

        // Shared profile has a custom shortcut and non-default theme on disk.
        let shared = update_ntp_prefs_at(&shared_path, |prefs| {
            prefs.theme = NtpTheme::Indigo;
            add_shortcut(
                prefs,
                "SecretWork".to_string(),
                "https://work.internal".to_string(),
            );
        });
        let before_bytes = std::fs::read(&shared_path).unwrap();

        // Private NTP starts from NtpPrefs::default() with no regular history.
        let mut private_prefs = NtpPrefs::default();
        let private_shortcuts = resolve_shortcuts(&private_prefs, &[], MAX_SHORTCUTS);
        assert!(private_shortcuts
            .iter()
            .all(|s| s.name != "SecretWork" && s.url != "https://work.internal"));

        // Mutating private prefs in memory never touches the shared file on disk.
        private_prefs.theme = NtpTheme::Rose;
        add_shortcut(
            &mut private_prefs,
            "PrivateOnly".to_string(),
            "https://private.example".to_string(),
        );
        let after_bytes = std::fs::read(&shared_path).unwrap();
        assert_eq!(before_bytes, after_bytes);
        assert_eq!(shared.theme, NtpTheme::Indigo);
        assert_eq!(private_prefs.theme, NtpTheme::Rose);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ntp_draft_table_isolates_tabs_and_remove_tab_clears_state() {
        let mut drafts: HashMap<NtpDraftKey, NtpTabDraftState> = HashMap::new();
        let tab_a = NtpState::draft_key(Some(101), 1);
        let tab_b = NtpState::draft_key(Some(202), 1);
        let empty_space_1 = NtpState::draft_key(None, 1);
        let empty_space_2 = NtpState::draft_key(None, 2);
        let tab_same_id_as_space = NtpState::draft_key(Some(1), 1);

        assert_eq!(tab_a, NtpDraftKey::Tab(101));
        assert_eq!(empty_space_1, NtpDraftKey::EmptySpace(1));
        assert_eq!(empty_space_2, NtpDraftKey::EmptySpace(2));
        assert_ne!(empty_space_1, empty_space_2);
        assert_ne!(empty_space_1, tab_same_id_as_space);
        assert_ne!(empty_space_1.id_suffix(), empty_space_2.id_suffix());
        assert_ne!(empty_space_1.id_suffix(), tab_same_id_as_space.id_suffix());

        {
            let a = drafts.entry(tab_a).or_default();
            a.search_query = "rust".to_string();
            a.search_dropdown_open = true;
            a.customize_open = true;
            a.modal_open = true;
        }
        {
            let b = drafts.entry(tab_b).or_default();
            assert_eq!(b.search_query, "");
            assert!(!b.search_dropdown_open);
            assert!(!b.customize_open);
            assert!(!b.modal_open);
            b.search_query = "gpui".to_string();
        }
        drafts.entry(empty_space_1).or_default().search_query = "space1".to_string();
        drafts.entry(empty_space_2).or_default().search_query = "space2".to_string();
        drafts.entry(tab_same_id_as_space).or_default().search_query = "tab1".to_string();

        assert_eq!(drafts.get(&tab_a).unwrap().search_query, "rust");
        assert!(drafts.get(&tab_a).unwrap().customize_open);
        assert!(drafts.get(&tab_a).unwrap().modal_open);
        assert_eq!(drafts.get(&tab_b).unwrap().search_query, "gpui");
        assert!(!drafts.get(&tab_b).unwrap().customize_open);
        assert!(!drafts.get(&tab_b).unwrap().modal_open);
        assert_eq!(drafts.get(&empty_space_1).unwrap().search_query, "space1");
        assert_eq!(drafts.get(&empty_space_2).unwrap().search_query, "space2");
        assert_eq!(
            drafts.get(&tab_same_id_as_space).unwrap().search_query,
            "tab1"
        );

        // Removing tab 101 leaves tab 202 and empty spaces untouched.
        drafts.remove(&NtpDraftKey::Tab(101));
        assert!(!drafts.contains_key(&tab_a));
        let reopened = drafts.entry(tab_a).or_default();
        assert_eq!(reopened.search_query, "");
        assert!(!reopened.search_dropdown_open);
        assert!(!reopened.customize_open);
        assert!(!reopened.modal_open);
        assert_eq!(drafts.get(&tab_b).unwrap().search_query, "gpui");

        // Removing empty space 1 leaves tab 1 and empty space 2 untouched.
        drafts.remove(&NtpDraftKey::EmptySpace(1));
        assert!(!drafts.contains_key(&empty_space_1));
        assert_eq!(drafts.get(&empty_space_2).unwrap().search_query, "space2");
        assert_eq!(
            drafts.get(&tab_same_id_as_space).unwrap().search_query,
            "tab1"
        );

        // Removing tab 1 leaves empty space 2 untouched.
        drafts.remove(&NtpDraftKey::Tab(1));
        assert!(!drafts.contains_key(&tab_same_id_as_space));
        assert_eq!(drafts.get(&empty_space_2).unwrap().search_query, "space2");
    }

    #[test]
    fn effective_ntp_logo_matches_active_search_engine() {
        assert_eq!(
            effective_ntp_logo(NtpLogo::Google, "Google"),
            NtpLogo::Google
        );
        assert_eq!(effective_ntp_logo(NtpLogo::Google, "Bing"), NtpLogo::Sedna);
        assert_eq!(effective_ntp_logo(NtpLogo::Sedna, "Google"), NtpLogo::Sedna);
        assert_eq!(effective_ntp_logo(NtpLogo::Sedna, "Bing"), NtpLogo::Sedna);
    }

    #[test]
    fn ntp_drawer_uses_overlay_when_available_width_is_narrow() {
        assert!(ntp_drawer_uses_overlay(720.0));
        assert!(ntp_drawer_uses_overlay(879.0));
        assert!(!ntp_drawer_uses_overlay(880.0));
        assert!(!ntp_drawer_uses_overlay(1200.0));
    }

    #[test]
    fn ntp_logo_ui_state_reflects_effective_logo_and_google_availability() {
        assert_eq!(
            ntp_logo_ui_state(NtpLogo::Google, "Google"),
            (NtpLogo::Google, true)
        );
        assert_eq!(
            ntp_logo_ui_state(NtpLogo::Google, "google"),
            (NtpLogo::Google, true)
        );
        assert_eq!(
            ntp_logo_ui_state(NtpLogo::Google, "Bing"),
            (NtpLogo::Sedna, false)
        );
        assert_eq!(
            ntp_logo_ui_state(NtpLogo::Sedna, "Google"),
            (NtpLogo::Sedna, true)
        );
        assert_eq!(
            ntp_logo_ui_state(NtpLogo::Sedna, "Bing"),
            (NtpLogo::Sedna, false)
        );
    }

    #[test]
    fn ntp_aria_label_helpers_return_non_empty_labels() {
        for &theme in NtpTheme::ALL {
            assert!(!ntp_theme_label(theme).trim().is_empty());
        }
        assert!(!shortcut_action_label(true, "GitHub").trim().is_empty());
        assert!(!shortcut_action_label(false, "GitHub").trim().is_empty());
        assert!(!shortcut_action_label(true, "   ").trim().is_empty());
        assert!(!shortcut_action_label(false, "").trim().is_empty());
    }
}

#[cfg(test)]
#[derive(Default)]
struct NtpTabDraftState {
    customize_open: bool,
    search_query: String,
    search_dropdown_open: bool,
    modal_open: bool,
}
