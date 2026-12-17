//! Renaming a tab, as Arc has it: a double click on its row, or Rename in its
//! menu, and the row shows that name in place of the page's title. An empty
//! name gives the title back.
//!
//! The name belongs to the tab, not the page, so it stays as the tab goes
//! from site to site. A pin's is kept with the pin, a Today tab's with the
//! session.

use gpui::{
    div, prelude::*, AnyElement, Context, KeyDownEvent, Keystroke, MouseButton, SharedString,
    Window,
};

use super::{browser_field, BrowserWindow, FieldKey, Tab};
use crate::i18n::t;

/// How long a name can be. A row shows far less.
const MAX_NAME: usize = 120;

/// Normalizes a tab name or page title the same way `TextInput::set_text` does:
/// strips line breaks, trims surrounding whitespace, and caps at `MAX_NAME` chars.
pub(super) fn normalize_tab_name(text: &str) -> String {
    let single_line: String = text.chars().filter(|&c| c != '\r' && c != '\n').collect();
    single_line.trim().chars().take(MAX_NAME).collect()
}

/// What a tab is called after its name was edited to `typed`: nothing of its
/// own if that is empty, or just the title the page has anyway.
fn name_from(typed: &str, page_title: &str) -> Option<String> {
    let name = normalize_tab_name(typed);
    let title = normalize_tab_name(page_title);
    (!name.is_empty() && name != title).then_some(name)
}

/// Decides whether settling an inline rename should update `tab.name`:
/// `None` means leave `tab.name` untouched (cancelled, unchanged, or no-op).
fn resolve_tab_rename(
    keep: bool,
    typed: &str,
    initial: &str,
    page_title: &str,
    current_name: Option<&str>,
) -> Option<Option<String>> {
    if !keep || typed == initial {
        return None;
    }
    let name = name_from(typed, page_title);
    (current_name != name.as_deref()).then_some(name)
}

/// Decides whether `keystroke` should finish tab renaming: `Some(true)` to
/// save, `Some(false)` to cancel, or `None` to leave it to the input (including
/// while an IME is composing).
fn tab_edit_key_outcome(keystroke: &Keystroke, composing: bool) -> Option<bool> {
    if composing {
        return None;
    }
    match FieldKey::of(keystroke) {
        Some(FieldKey::Submit { .. }) => Some(true),
        Some(FieldKey::Cancel) => Some(false),
        None => None,
    }
}

impl BrowserWindow {
    fn render_editable_label(
        &self,
        id: u64,
        display: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let edit = self
            .menus
            .tab_edit
            .as_ref()
            .filter(|(editing, _, _)| *editing == id)
            .map(|(_, edit, _)| edit.clone());
        match edit {
            Some(edit) => div()
                .id("tab-name")
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .on_key_down(cx.listener(Self::on_tab_edit_key))
                .on_mouse_down_out(
                    cx.listener(|this, _, window, cx| this.finish_tab_rename(true, window, cx)),
                )
                .flex()
                .flex_1()
                .min_w_0()
                .child(edit)
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(SharedString::from(display))
                .into_any_element(),
        }
    }

    /// The name in a tab's row, as text or as the field it is edited in.
    pub(super) fn render_tab_label(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        self.render_editable_label(tab.id, self.row_title(tab, cx), cx)
    }

    /// The name of a single tab (top tab bar or one half of a split row),
    /// as text or as the field it is edited in.
    pub(super) fn render_single_tab_label(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        self.render_editable_label(tab.id, tab.label(cx), cx)
    }

    pub(super) fn is_renaming_tab(&self, id: u64) -> bool {
        self.menus
            .tab_edit
            .as_ref()
            .is_some_and(|(editing, _, _)| *editing == id)
    }

    /// Typing a name ends when the keyboard goes somewhere else, however it
    /// got there: a click in the page, another tab, another space.
    pub(super) fn watch_tab_rename(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.on_focus_out(&self.menus.tab_edit_focus, window, |this, _, _, cx| {
            this.settle_tab_rename(true, cx)
        })
        .detach();
    }

    /// Opens a tab's name for typing, with what it is called now selected.
    pub(super) fn start_tab_rename(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Another name half typed is kept, not thrown away.
        self.settle_tab_rename(true, cx);
        let Some(tab) = self.all_tabs().find(|tab| tab.id == id) else {
            return;
        };
        let name = browser_field(
            t("标签页名称", "Tab name"),
            tab.label(cx),
            true,
            &self.menus.tab_edit_focus,
            cx,
        );
        let initial = name.read(cx).text().to_string();
        self.menus.tab_edit = Some((id, name, initial));
        window.focus(&self.menus.tab_edit_focus, cx);
        cx.notify();
    }

    /// Ends the typing. With `keep` what was typed becomes the tab's name.
    fn settle_tab_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some((id, edit, initial)) = self.menus.tab_edit.take() else {
            return;
        };
        let typed = edit.read(cx).text().to_string();
        if !keep || typed == initial {
            cx.notify();
            return;
        }
        let (title, current_name) = self
            .all_tabs()
            .find(|tab| tab.id == id)
            .map(|tab| (tab.title(cx), tab.name.clone()))
            .unwrap_or_default();
        if let Some(new_name) =
            resolve_tab_rename(keep, &typed, &initial, &title, current_name.as_deref())
        {
            let mut pinned = false;
            if let Some(tab) = self.tab_mut(id) {
                tab.name = new_name;
                pinned = tab.pinned;
            }
            // A Today tab's name goes with the session, which follows every
            // change to the window by itself.
            if pinned {
                self.save_spaces(cx);
            }
        }
        cx.notify();
    }

    /// Ends the typing and gives the keyboard back to the page.
    fn finish_tab_rename(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_tab_rename(keep, cx);
        if self.menus.tab_edit_focus.is_focused(window) {
            self.focus_page(window, cx);
        }
    }

    fn on_tab_edit_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self
            .menus
            .tab_edit
            .as_ref()
            .is_some_and(|(_, edit, _)| edit.read(cx).is_composing());
        if let Some(keep) = tab_edit_key_outcome(&event.keystroke, composing) {
            cx.stop_propagation();
            self.finish_tab_rename(keep, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_name_gives_the_title_back() {
        assert_eq!(name_from("  ", "Inbox (3)"), None);
        assert_eq!(name_from("", "Inbox (3)"), None);
    }

    #[test]
    fn the_title_itself_is_not_a_name() {
        // Or the row would stop following the page from then on.
        assert_eq!(name_from("Inbox (3)", "Inbox (3)"), None);
        assert_eq!(name_from(" Mail ", "Inbox (3)"), Some("Mail".into()));
    }

    #[test]
    fn a_name_has_a_limit() {
        let name = name_from(&"é".repeat(MAX_NAME + 40), "").unwrap();
        assert_eq!(name.chars().count(), MAX_NAME);
    }

    #[test]
    fn long_ascii_and_multibyte_page_titles_do_not_lock_custom_name() {
        let long_ascii = "a".repeat(MAX_NAME + 50);
        let truncated_ascii: String = long_ascii.chars().take(MAX_NAME).collect();
        assert_eq!(name_from(&truncated_ascii, &long_ascii), None);
        assert_eq!(name_from(&long_ascii, &long_ascii), None);

        let long_utf8 = "é".repeat(MAX_NAME + 40);
        let truncated_utf8: String = long_utf8.chars().take(MAX_NAME).collect();
        assert_eq!(name_from(&truncated_utf8, &long_utf8), None);
    }

    #[test]
    fn multiline_and_whitespace_titles_normalize_before_comparing() {
        let raw_title = "  Inbox\r\n (3)\n  ";
        let input_after_set_text = "  Inbox (3)  ";
        assert_eq!(name_from(input_after_set_text, raw_title), None);
        assert_eq!(normalize_tab_name(raw_title), "Inbox (3)");
    }

    #[test]
    fn unchanged_blur_keeps_tab_name_none() {
        let raw_title = "Long\nTitle ".repeat(20);
        let prefilled = raw_title.replace(['\r', '\n'], "");
        assert_eq!(
            resolve_tab_rename(true, &prefilled, &prefilled, &raw_title, None),
            None
        );
        assert_eq!(
            resolve_tab_rename(false, "Custom", &prefilled, &raw_title, None),
            None
        );
    }

    #[test]
    fn enter_and_escape_are_ignored_while_ime_is_composing() {
        let enter = Keystroke::parse("enter").unwrap();
        let escape = Keystroke::parse("escape").unwrap();
        let letter = Keystroke::parse("a").unwrap();

        assert_eq!(tab_edit_key_outcome(&enter, true), None);
        assert_eq!(tab_edit_key_outcome(&escape, true), None);
        assert_eq!(tab_edit_key_outcome(&enter, false), Some(true));
        assert_eq!(tab_edit_key_outcome(&escape, false), Some(false));
        assert_eq!(tab_edit_key_outcome(&letter, false), None);
    }
}
