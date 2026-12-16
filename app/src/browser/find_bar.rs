//! Find-in-page bar and shared one-line browser field helpers.

use gpui::{
    prelude::*, px, rgba, App, Context, Entity, FocusHandle, KeyDownEvent, Keystroke, Role, Window,
};

use crate::{
    i18n::t,
    style::{colors, floating_glass, icon},
    text_input::{self, TextInput},
    ui::Labelled,
};

use super::BrowserWindow;

/// The find bar: its field, and what the page was last searched for.
pub(super) struct FindBar {
    pub(super) input: Entity<TextInput>,
    pub(super) searched: String,
}

/// Whether the find field's text, now `committed`, is a new search. Not
/// while an input method is composing (`None`): pinyin is no query. Nor
/// for the same text again, which would step to the next match.
pub(super) fn needs_search(committed: Option<&str>, searched: &str) -> bool {
    committed.is_some_and(|query| query != searched)
}

/// What Enter and Esc do in one of the browser's own fields. The rest of
/// the keys are the field's, IME included.
pub(super) enum FieldKey {
    Submit { reverse: bool },
    Cancel,
}

impl FieldKey {
    pub(super) fn of(keystroke: &Keystroke) -> Option<Self> {
        match keystroke.key.as_str() {
            "enter" => Some(Self::Submit {
                reverse: keystroke.modifiers.shift,
            }),
            "escape" => Some(Self::Cancel),
            _ => None,
        }
    }
}

/// One of the browser's own one-line fields: find, the sidebar filter, a
/// name being edited. It takes keys under `focus`, which the window watches,
/// and starts with `text`, all selected if `select_all` so typing replaces
/// it.
pub(super) fn browser_field(
    placeholder: &'static str,
    text: String,
    select_all: bool,
    focus: &FocusHandle,
    cx: &mut App,
) -> Entity<TextInput> {
    let focus = focus.clone();
    cx.new(|cx| {
        let mut input = TextInput::new(placeholder, cx).with_focus_handle(focus);
        input.set_text(text, select_all, cx);
        input
    })
}

impl BrowserWindow {
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_context_menus();
        if self.active_webview().is_none() {
            return;
        }
        match self.find.as_ref() {
            // Cmd-F again selects the query, ready to be replaced.
            Some(find) => find.input.update(cx, |input, cx| {
                let text = input.text().to_string();
                input.set_text(text, true, cx);
            }),
            None => {
                let placeholder = t("在页面中查找", "Find in page");
                let input = browser_field(placeholder, String::new(), false, &self.find_focus, cx);
                cx.subscribe(&input, |this, _, _: &text_input::Changed, cx| {
                    this.find_typed(cx)
                })
                .detach();
                self.find = Some(FindBar {
                    input,
                    searched: String::new(),
                });
            }
        }
        window.focus(&self.find_focus, cx);
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_none() {
            return;
        }
        if let Some(webview) = self.active_webview() {
            webview.read(cx).stop_finding();
        }
        if self.find_focus.is_focused(window) {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    /// Searches the page for what the find field holds. Not while an input
    /// method is composing: the pinyin is not the query yet.
    pub(super) fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(webview) = self.active_webview() else {
            return;
        };
        let Some(find) = self.find.as_mut() else {
            return;
        };
        let Some(query) = find.input.read(cx).committed_text().map(str::to_string) else {
            return;
        };
        webview.read(cx).find(&query, forward);
        find.searched = query;
    }

    /// The find field's text changed: search as it is typed.
    pub(super) fn find_typed(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.as_ref() else {
            return;
        };
        if needs_search(find.input.read(cx).committed_text(), &find.searched) {
            self.find_step(true, cx);
        }
        cx.notify();
    }

    pub(super) fn on_find_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match FieldKey::of(&event.keystroke) {
            Some(FieldKey::Submit { reverse }) => {
                cx.stop_propagation();
                self.find_step(!reverse, cx);
            }
            Some(FieldKey::Cancel) => {
                cx.stop_propagation();
                self.close_find(window, cx);
            }
            None => {}
        }
    }

    /// Whether one of the browser's own fields has the keyboard.
    pub(super) fn in_a_field(&self, window: &Window) -> bool {
        self.find_focus.is_focused(window)
            || self.sidebar.sidebar_filter_focus.is_focused(window)
            || self.menus.folder_edit_focus.is_focused(window)
            || self.menus.tab_edit_focus.is_focused(window)
            || self.ntp.has_focused_field(window)
    }

    /// Floats over the page's top right corner, or, over a windowed page,
    /// sits above it as a strip the way Chrome's does.
    pub(super) fn render_find_bar(
        &self,
        floating: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let find = self.find.as_ref().expect("only rendered while finding");
        let has_text = !find.input.read(cx).text().is_empty();

        floating_glass()
            .id("find-bar")
            .role(Role::Group)
            .aria_label(t("在页面中查找", "Find in page"))
            .on_key_down(cx.listener(Self::on_find_key))
            .when(floating, |bar| {
                bar.absolute().top(px(12.)).right(px(16.)).w(px(320.))
            })
            .when(!floating, |bar| bar.w_full().flex_shrink_0().mb(px(8.)))
            .h(px(40.))
            .pl_3()
            .pr_1()
            .rounded(px(12.))
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(icon("search", rgba(colors().text_dim)))
            .child(find.input.clone())
            .children(self.render_find_count(cx))
            .child(
                self.icon_button(
                    "find-previous",
                    "arrow-left",
                    has_text,
                    cx,
                    |this, _, cx| this.find_step(false, cx),
                )
                .labelled(t("上一个匹配项", "Previous Match")),
            )
            .child(
                self.icon_button("find-next", "arrow-right", has_text, cx, |this, _, cx| {
                    this.find_step(true, cx)
                })
                .labelled(t("下一个匹配项", "Next Match")),
            )
            .child(
                self.icon_button("find-close", "x", true, cx, |this, window, cx| {
                    this.close_find(window, cx)
                })
                .labelled(t("关闭查找", "Close Find")),
            )
    }
}

#[cfg(test)]
mod field_tests {
    use super::*;

    #[test]
    fn pinyin_being_composed_does_not_search_the_page() {
        // "ni" sits in the candidate window: nothing to look for yet.
        assert!(!needs_search(None, ""));
        assert!(!needs_search(None, "a"));
        // Chosen, it is the query.
        assert!(needs_search(Some("你"), ""));
    }

    #[test]
    fn the_same_text_again_does_not_step_to_the_next_match() {
        // A composition cancelled with Esc leaves the text as it was.
        assert!(!needs_search(Some("你好"), "你好"));
        // Deleted down to nothing, the search is cleared.
        assert!(needs_search(Some(""), "a"));
    }

    #[test]
    fn enter_and_esc_belong_to_the_bar_and_the_rest_to_the_field() {
        let key = |source| FieldKey::of(&Keystroke::parse(source).unwrap());
        assert!(matches!(
            key("enter"),
            Some(FieldKey::Submit { reverse: false })
        ));
        assert!(matches!(
            key("shift-enter"),
            Some(FieldKey::Submit { reverse: true })
        ));
        assert!(matches!(key("escape"), Some(FieldKey::Cancel)));
        assert!(key("backspace").is_none());
        assert!(key("a").is_none());
    }
}
