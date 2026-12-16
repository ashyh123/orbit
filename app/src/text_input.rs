//! A single-line text field: cursor movement, word jumps, mouse selection,
//! clipboard, and IME through gpui's `EntityInputHandler`.
//!
//! Adapted from gpui's `examples/input.rs` (Apache-2.0).

use std::ops::Range;

use gpui::{
    actions, div, fill, point, prelude::*, px, relative, rgba, size, App, Bounds, ClipboardItem,
    Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Role, ShapedLine, SharedString, Style,
    TextRun, UTF16Selection, UnderlineStyle, Window,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    actions::{Copy, Cut, Paste, Redo, SelectAll, Undo},
    style::colors,
};

actions!(
    text_input,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteToStart,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        ShowCharacterPalette,
    ]
);

const CONTEXT: &str = "TextInput";
/// What a masked field shows for each character.
const MASK: char = '•';
/// Width of the text caret in pixels.
const CARET_WIDTH: f32 = 2.;
/// Maximum number of undo snapshots kept per text field.
const UNDO_STACK_CAP: usize = 100;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some(CONTEXT)),
        KeyBinding::new("delete", Delete, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("alt-backspace", DeleteWordLeft, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteToStart, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, Some(CONTEXT)),
        KeyBinding::new("left", Left, Some(CONTEXT)),
        KeyBinding::new("right", Right, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("alt-left", WordLeft, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("alt-right", WordRight, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-left", WordLeft, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-right", WordRight, Some(CONTEXT)),
        KeyBinding::new("shift-left", SelectLeft, Some(CONTEXT)),
        KeyBinding::new("shift-right", SelectRight, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("shift-alt-left", SelectWordLeft, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("shift-alt-right", SelectWordRight, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("shift-ctrl-left", SelectWordLeft, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("shift-ctrl-right", SelectWordRight, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-left", Home, Some(CONTEXT)),
        KeyBinding::new("home", Home, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-right", End, Some(CONTEXT)),
        KeyBinding::new("end", End, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("shift-cmd-left", SelectHome, Some(CONTEXT)),
        KeyBinding::new("shift-home", SelectHome, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("shift-cmd-right", SelectEnd, Some(CONTEXT)),
        KeyBinding::new("shift-end", SelectEnd, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, Some(CONTEXT)),
    ]);
}

/// The text changed, by typing, pasting, or IME.
pub struct Changed;

#[derive(Debug, Clone, PartialEq, Eq)]
struct UndoSnapshot {
    content: SharedString,
    selected_range: Range<usize>,
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    composition_undo: Option<UndoSnapshot>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Horizontal scroll offset in pixels so long text keeps the caret in view.
    scroll_offset_x: Pixels,
    is_selecting: bool,
    /// A password: shown as dots, and it cannot be copied back out.
    masked: bool,
    /// Text shown after the cursor that typing has not reached yet. It is not
    /// part of the text until accepted.
    completion: Option<SharedString>,
    /// The color of the caret and of the wash over selected text, as RGB:
    /// the color of the place the field is in. Without one, the text's own.
    tint: Option<u32>,
    /// What a screen reader calls the field. Without one, its placeholder.
    accessible_label: Option<SharedString>,
    undo_stack: Vec<(String, Range<usize>)>,
    redo_stack: Vec<(String, Range<usize>)>,
}

impl EventEmitter<Changed> for TextInput {}

/// Where `offset` into `text` falls once each character is shown as [`MASK`].
fn masked_offset(text: &str, offset: usize) -> usize {
    let before = text.char_indices().take_while(|(at, _)| *at < offset);
    before.count() * MASK.len_utf8()
}

/// Where a UTF-16 offset into `text` falls in its bytes.
fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut utf8_offset = 0;
    let mut utf16_count = 0;
    for ch in text.chars() {
        if utf16_count >= utf16 {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_offset += ch.len_utf8();
    }
    utf8_offset
}

/// Removes `\n` and `\r` from single-line text without allocating when clean.
fn strip_line_breaks(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(['\n', '\r']) {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(text.replace(['\n', '\r'], ""))
    }
}

/// `text` if nothing in it is still being composed.
fn committed<'a>(text: &'a str, marked: Option<&Range<usize>>) -> Option<&'a str> {
    marked.is_none().then_some(text)
}

/// Where in `text` an offset into its masked form falls.
fn unmasked_offset(text: &str, masked: usize) -> usize {
    text.char_indices()
        .nth(masked / MASK.len_utf8())
        .map_or(text.len(), |(offset, _)| offset)
}

/// Adjusts the horizontal scroll offset so the caret at `cursor_x` stays
/// visible within a field of `viewport_width`, clamped to `[0, max_offset]`.
fn next_scroll_offset_x(
    current_offset: Pixels,
    cursor_x: Pixels,
    content_width: Pixels,
    viewport_width: Pixels,
) -> Pixels {
    let viewport = f32::from(viewport_width);
    if viewport <= 0. {
        return px(0.);
    }
    let content = f32::from(content_width);
    let cursor = f32::from(cursor_x);
    let max_offset = (content + CARET_WIDTH - viewport).max(0.);
    let mut offset = f32::from(current_offset).clamp(0., max_offset);
    if cursor < offset {
        offset = cursor;
    } else if cursor + CARET_WIDTH > offset + viewport {
        offset = cursor + CARET_WIDTH - viewport;
    }
    px(offset.clamp(0., max_offset))
}

/// Maps a window-space X coordinate to the X coordinate inside the shaped
/// line, accounting for `bounds_left` and `scroll_offset_x`.
fn line_x_for_window_x(window_x: Pixels, bounds_left: Pixels, scroll_offset_x: Pixels) -> Pixels {
    (window_x - bounds_left + scroll_offset_x).max(px(0.))
}

/// Maps a window-space point inside `bounds` to its X coordinate inside the
/// shaped line, returning `None` if `point` is outside `bounds`.
fn line_x_for_point(
    bounds: Bounds<Pixels>,
    point: Point<Pixels>,
    scroll_offset_x: Pixels,
) -> Option<Pixels> {
    let local = bounds.localize(&point)?;
    Some(local.x + scroll_offset_x)
}

fn push_undo_snapshot(
    undo_stack: &mut Vec<(String, Range<usize>)>,
    redo_stack: &mut Vec<(String, Range<usize>)>,
    content: &str,
    selected_range: &Range<usize>,
) {
    undo_stack.push((content.to_owned(), selected_range.clone()));
    let over = undo_stack.len().saturating_sub(UNDO_STACK_CAP);
    if over > 0 {
        undo_stack.drain(..over);
    }
    redo_stack.clear();
}

fn apply_undo(
    undo_stack: &mut Vec<(String, Range<usize>)>,
    redo_stack: &mut Vec<(String, Range<usize>)>,
    content: &mut SharedString,
    selected_range: &mut Range<usize>,
) -> bool {
    let Some((prev_text, prev_sel)) = undo_stack.pop() else {
        return false;
    };
    redo_stack.push((content.to_string(), selected_range.clone()));
    let len = prev_text.len();
    *content = prev_text.into();
    *selected_range = prev_sel.start.min(len)..prev_sel.end.min(len);
    true
}

fn apply_redo(
    undo_stack: &mut Vec<(String, Range<usize>)>,
    redo_stack: &mut Vec<(String, Range<usize>)>,
    content: &mut SharedString,
    selected_range: &mut Range<usize>,
) -> bool {
    let Some((next_text, next_sel)) = redo_stack.pop() else {
        return false;
    };
    undo_stack.push((content.to_string(), selected_range.clone()));
    let len = next_text.len();
    *content = next_text.into();
    *selected_range = next_sel.start.min(len)..next_sel.end.min(len);
    true
}

fn capture_composition_undo(
    composition_undo: &mut Option<UndoSnapshot>,
    marked_range: Option<&Range<usize>>,
    content: &SharedString,
    selected_range: &Range<usize>,
) {
    if marked_range.is_none() && composition_undo.is_none() {
        *composition_undo = Some(UndoSnapshot {
            content: content.clone(),
            selected_range: selected_range.clone(),
        });
    }
}

fn commit_composition_undo(
    composition_undo: &mut Option<UndoSnapshot>,
    undo_stack: &mut Vec<(String, Range<usize>)>,
    redo_stack: &mut Vec<(String, Range<usize>)>,
    content: &str,
) {
    if let Some(base) = composition_undo.take() {
        if content != base.content.as_ref() {
            push_undo_snapshot(undo_stack, redo_stack, &base.content, &base.selected_range);
        }
    }
}

fn finalize_composition_undo(
    composition_undo: &mut Option<UndoSnapshot>,
    undo_stack: &mut Vec<(String, Range<usize>)>,
    redo_stack: &mut Vec<(String, Range<usize>)>,
    next_content: &str,
    fallback_content: &str,
    fallback_selected_range: &Range<usize>,
) {
    if composition_undo.is_some() {
        commit_composition_undo(composition_undo, undo_stack, redo_stack, next_content);
    } else if next_content != fallback_content {
        push_undo_snapshot(
            undo_stack,
            redo_stack,
            fallback_content,
            fallback_selected_range,
        );
    }
}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            composition_undo: None,
            last_layout: None,
            last_bounds: None,
            scroll_offset_x: px(0.),
            is_selecting: false,
            completion: None,
            tint: None,
            masked: false,
            accessible_label: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Names the field for screen readers, when its placeholder does not.
    pub fn set_accessible_label(&mut self, label: impl Into<SharedString>) {
        self.accessible_label = Some(label.into());
    }

    /// Has the field take keys under `focus`, a handle its owner already
    /// watches, in place of one of its own.
    pub fn with_focus_handle(mut self, focus: FocusHandle) -> Self {
        self.focus_handle = focus;
        self
    }

    /// Makes this a password field.
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// What the field shows, which is the text unless it is masked.
    fn shown_text(&self) -> SharedString {
        if self.masked {
            MASK.to_string().repeat(self.content.chars().count()).into()
        } else {
            self.content.clone()
        }
    }

    /// Where an offset into the text falls in what the field shows.
    fn shown_offset(&self, offset: usize) -> usize {
        if self.masked {
            masked_offset(&self.content, offset)
        } else {
            offset
        }
    }

    /// Where an offset into what the field shows falls in the text.
    fn text_offset(&self, shown: usize) -> usize {
        if self.masked {
            unmasked_offset(&self.content, shown)
        } else {
            shown
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// The text, once it is settled: `None` while an input method is still
    /// composing (pinyin not yet turned into characters), which is no query
    /// to search or filter by.
    pub fn committed_text(&self) -> Option<&str> {
        committed(&self.content, self.marked_range.as_ref())
    }

    /// Whether an input method currently has uncommitted marked text.
    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    /// Replaces the text. With `select_all`, the next keystroke replaces it,
    /// the way an address bar behaves when focused.
    pub fn set_text(
        &mut self,
        text: impl Into<SharedString>,
        select_all: bool,
        cx: &mut Context<Self>,
    ) {
        let text: SharedString = text.into();
        self.content = match strip_line_breaks(&text) {
            std::borrow::Cow::Borrowed(_) => text,
            std::borrow::Cow::Owned(clean) => clean.into(),
        };
        self.marked_range = None;
        self.composition_undo = None;
        self.completion = None;
        self.selection_reversed = false;
        self.scroll_offset_x = px(0.);
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.selected_range = if select_all {
            0..self.content.len()
        } else {
            self.content.len()..self.content.len()
        };
        cx.emit(Changed);
        cx.notify();
    }

    /// Replaces what is shown after the cursor.
    /// Colors the caret and the selection, for a field that belongs to a
    /// space.
    pub fn set_tint(&mut self, tint: u32) {
        self.tint = Some(tint);
    }

    pub fn set_completion(&mut self, completion: Option<String>, cx: &mut Context<Self>) {
        self.completion = completion
            .filter(|completion| !completion.is_empty())
            .map(Into::into);
        cx.notify();
    }

    /// Makes what is shown after the cursor part of the text. Says if there
    /// was anything.
    pub fn accept_completion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(completion) = self.completion.take() else {
            return false;
        };
        push_undo_snapshot(
            &mut self.undo_stack,
            &mut self.redo_stack,
            &self.content,
            &self.selected_range,
        );
        self.content = format!("{}{completion}", self.content).into();
        self.marked_range = None;
        self.composition_undo = None;
        self.selection_reversed = false;
        self.scroll_offset_x = px(0.);
        self.selected_range = self.content.len()..self.content.len();
        cx.emit(Changed);
        cx.notify();
        true
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        let at_end = self.selected_range.end == self.content.len();
        if self.selected_range.is_empty() {
            if !at_end || !self.accept_completion(cx) {
                self.move_to(self.next_boundary(self.selected_range.end), cx);
            }
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.previous_word_start(self.cursor_offset()), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word_end(self.cursor_offset()), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_word_start(self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_word_end(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_word_start(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(0, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let index = self.index_for_mouse_position(event.position);
        // As in every browser's address field: a double click selects the
        // word under the pointer, a triple click the whole text. Neither
        // starts a drag, or the slightest move would undo it.
        self.is_selecting = event.click_count < 2;
        if event.click_count >= 3 {
            self.move_to(0, cx);
            self.select_to(self.content.len(), cx);
        } else if event.click_count == 2 {
            let word = self.word_at(index);
            self.move_to(word.start, cx);
            self.select_to(word.end, cx);
        } else if event.modifiers.shift {
            self.select_to(index, cx);
        } else {
            self.move_to(index, cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace(['\n', '\r'], " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        // Always consume Undo inside a text field, even with an empty stack,
        // so Cmd-Z never bubbles to BrowserWindow::undo_close.
        if apply_undo(
            &mut self.undo_stack,
            &mut self.redo_stack,
            &mut self.content,
            &mut self.selected_range,
        ) {
            self.selection_reversed = false;
            self.marked_range = None;
            self.composition_undo = None;
            self.completion = None;
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if apply_redo(
            &mut self.undo_stack,
            &mut self.redo_stack,
            &mut self.content,
            &mut self.selected_range,
        ) {
            self.selection_reversed = false;
            self.marked_range = None;
            self.composition_undo = None;
            self.completion = None;
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() && !self.masked {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        let x = line_x_for_window_x(position.x, bounds.left(), self.scroll_offset_x);
        self.text_offset(line.closest_index_for_x(x))
            .min(self.content.len())
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        byte_offset(&self.content, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(index, _)| (index < offset).then_some(index))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(index, _)| (index > offset).then_some(index))
            .unwrap_or(self.content.len())
    }

    /// The word a double click at `offset` selects. A password is one word,
    /// or a double click would tell where its words are.
    fn word_at(&self, offset: usize) -> Range<usize> {
        if self.masked {
            0..self.content.len()
        } else {
            word_range(&self.content, offset)
        }
    }

    /// Where the word before `offset` starts. URLs count `.` and `/` as word
    /// breaks, so Option-Left steps through `github.com/zed/gpui` piece by piece.
    /// A password has one word, or jumping would tell where its words are.
    fn previous_word_start(&self, offset: usize) -> usize {
        if self.masked {
            return 0;
        }
        self.content
            .split_word_bound_indices()
            .rev()
            .find(|(index, word)| *index < offset && word.chars().any(char::is_alphanumeric))
            .map(|(index, _)| index)
            .unwrap_or(0)
    }

    fn next_word_end(&self, offset: usize) -> usize {
        if self.masked {
            return self.content.len();
        }
        self.content
            .split_word_bound_indices()
            .map(|(index, word)| (index + word.len(), word))
            .find(|(end, word)| *end > offset && word.chars().any(char::is_alphanumeric))
            .map(|(end, _)| end)
            .unwrap_or(self.content.len())
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // What was being composed is kept as typed: the text is now settled.
        if self.marked_range.take().is_some() {
            commit_composition_undo(
                &mut self.composition_undo,
                &mut self.undo_stack,
                &mut self.redo_stack,
                &self.content,
            );
            cx.emit(Changed);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_text = strip_line_breaks(new_text);
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        if new_text.is_empty() && range.is_empty() && self.marked_range.is_none() {
            return;
        }

        let next_content = self.content[0..range.start].to_owned()
            + new_text.as_ref()
            + &self.content[range.end..];
        finalize_composition_undo(
            &mut self.composition_undo,
            &mut self.undo_stack,
            &mut self.redo_stack,
            &next_content,
            &self.content,
            &self.selected_range,
        );
        self.content = next_content.into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.marked_range.take();
        self.completion = None;
        cx.emit(Changed);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_text = strip_line_breaks(new_text);
        capture_composition_undo(
            &mut self.composition_undo,
            self.marked_range.as_ref(),
            &self.content,
            &self.selected_range,
        );
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content = (self.content[0..range.start].to_owned()
            + new_text.as_ref()
            + &self.content[range.end..])
            .into();
        self.marked_range =
            (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        if new_text.is_empty() {
            commit_composition_undo(
                &mut self.composition_undo,
                &mut self.undo_stack,
                &mut self.redo_stack,
                &self.content,
            );
        }
        self.completion = None;
        self.selection_reversed = false;
        self.selected_range = new_selected_range_utf16
            .as_ref()
            // Counted within the new text, not the whole field.
            .map(|new| byte_offset(&new_text, new.start)..byte_offset(&new_text, new.end))
            .map(|new_range| new_range.start + range.start..new_range.end + range.start)
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        cx.emit(Changed);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(self.shown_offset(range.start))
                    - self.scroll_offset_x,
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(self.shown_offset(range.end))
                    - self.scroll_offset_x,
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        let x = line_x_for_point(bounds, point, self.scroll_offset_x)?;
        if self.content.is_empty() {
            return Some(0);
        }
        let last_layout = self.last_layout.as_ref()?;
        let utf8_index = last_layout.index_for_x(x)?;
        Some(self.offset_to_utf16(self.text_offset(utf8_index)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_offset_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let selected_range = input.shown_offset(input.selected_range.start)
            ..input.shown_offset(input.selected_range.end);
        let cursor = input.shown_offset(input.cursor_offset());
        let style = window.text_style();
        let (caret_color, wash) = match input.tint {
            Some(tint) => (rgba(tint << 8 | 0xff), rgba(tint << 8 | 0x47)),
            None => (rgba(colors().text), rgba(colors().selection)),
        };

        let content = input.shown_text();
        // Not while composing: the marked text is still changing.
        let completion = input
            .completion
            .clone()
            .filter(|_| !content.is_empty() && input.marked_range.is_none());
        let typed = content.len();
        let (display_text, text_color): (SharedString, _) = if content.is_empty() {
            (input.placeholder.clone(), rgba(colors().text_faint).into())
        } else if let Some(completion) = &completion {
            (
                format!("{content}{completion}").into(),
                rgba(colors().text).into(),
            )
        } else {
            (input.shown_text(), rgba(colors().text).into())
        };
        let display_text = match strip_line_breaks(&display_text) {
            std::borrow::Cow::Borrowed(_) => display_text,
            std::borrow::Cow::Owned(clean) => clean.into(),
        };
        let display_len = display_text.len();
        let cursor = cursor.min(display_len);
        let selected_range =
            selected_range.start.min(display_len)..selected_range.end.min(display_len);
        let typed = typed.min(display_len);

        let run = TextRun {
            len: display_len,
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let marked_range = input.marked_range.as_ref().map(|range| {
            let start = input.shown_offset(range.start).min(display_len);
            let end = input.shown_offset(range.end).min(display_len).max(start);
            start..end
        });
        let runs = if let Some(marked_range) = marked_range.as_ref() {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end - marked_range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_len - marked_range.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else if completion.is_some() {
            vec![
                TextRun {
                    len: typed,
                    ..run.clone()
                },
                TextRun {
                    len: display_len - typed,
                    color: rgba(colors().text_faint).into(),
                    ..run
                },
            ]
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_x = line.x_for_index(cursor);
        let scroll_offset_x = if content.is_empty() {
            px(0.)
        } else {
            next_scroll_offset_x(
                input.scroll_offset_x,
                cursor_x,
                line.width(),
                bounds.size.width,
            )
        };
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() + cursor_x - scroll_offset_x, bounds.top()),
                        size(px(CARET_WIDTH), bounds.bottom() - bounds.top()),
                    ),
                    caret_color,
                )),
            )
        } else {
            let right = bounds.right().max(bounds.left());
            let start_x = (bounds.left() + line.x_for_index(selected_range.start)
                - scroll_offset_x)
                .clamp(bounds.left(), right);
            let end_x = (bounds.left() + line.x_for_index(selected_range.end) - scroll_offset_x)
                .clamp(bounds.left(), right);
            (
                (end_x > start_x).then(|| {
                    fill(
                        Bounds::from_corners(
                            point(start_x, bounds.top()),
                            point(end_x, bounds.bottom()),
                        ),
                        wash,
                    )
                    .corner_radii(px(4.))
                }),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            scroll_offset_x,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let Some(line) = prepaint.line.take() else {
            return;
        };
        let scroll_offset_x = prepaint.scroll_offset_x;
        if let Err(error) = line.paint(
            point(bounds.origin.x - scroll_offset_x, bounds.origin.y),
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        ) {
            log::error!("failed to paint text input: {error}");
        }
        if focus_handle.is_focused(window) {
            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        }
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_offset_x = scroll_offset_x;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self
            .accessible_label
            .clone()
            .unwrap_or_else(|| self.placeholder.clone());
        div()
            .id("text-input")
            .role(if self.masked {
                Role::PasswordInput
            } else {
                Role::TextInput
            })
            .aria_label(label)
            .when(!self.masked, |field| field.aria_value(self.content.clone()))
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(TextElement { input: cx.entity() })
    }
}

/// The word around `offset`: a run of letters and digits, so `ardia` in
/// `github.com/ardia-browser/ardia` comes alone. Between words it is the one
/// character there. Past the end of a word, the click is on that word.
fn word_range(text: &str, offset: usize) -> Range<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let offset = offset.min(text.len());
    let after = text[offset..].chars().next();
    let before = text[..offset].chars().next_back();
    let on_word = after.is_some_and(is_word) || before.is_some_and(is_word);
    if !on_word {
        // The character after the click, or the last one at the very end.
        let start = if after.is_some() {
            offset
        } else {
            text.grapheme_indices(true)
                .next_back()
                .map_or(0, |(index, _)| index)
        };
        let end = text[start..]
            .grapheme_indices(true)
            .nth(1)
            .map_or(text.len(), |(index, _)| start + index);
        return start..end;
    }
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(offset, |(index, _)| index);
    let end = text[offset..]
        .char_indices()
        .find(|(_, c)| !is_word(*c))
        .map_or(text.len(), |(index, _)| offset + index);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_double_click_selects_one_piece_of_a_url() {
        let url = "https://github.com/ardia-browser/ardia";
        let word = |offset| &url[word_range(url, offset)];
        let at = |piece: &str| url.rfind(piece).unwrap();
        assert_eq!(word(at("ardia") + 2), "ardia");
        assert_eq!(word(at("browser")), "browser");
        assert_eq!(word(at("github") + 6), "github");
        // Between two words the click counts for the word before it.
        assert_eq!(word(at("-")), "ardia");
        assert_eq!(word(at("//") + 1), "/");
        assert_eq!(word(url.len()), "ardia");
        assert_eq!(word(0), "https");
        assert_eq!(&"a/"[word_range("a/", 2)], "/");
        assert_eq!(word_range("", 0), 0..0);
    }

    #[test]
    fn an_offset_inside_a_character_does_not_upset_the_mask() {
        assert_eq!(masked_offset("ab´", 3), 3 * MASK.len_utf8());
        assert_eq!(masked_offset("ab", 9), 2 * MASK.len_utf8());
    }

    #[test]
    fn a_composing_selection_counts_within_the_new_text() {
        assert_eq!(byte_offset("´", 1), "´".len());
        assert_eq!(byte_offset("´", 0), 0);
    }

    #[test]
    fn a_masked_offset_counts_characters_not_bytes() {
        // Three characters in six bytes, shown as three dots of three bytes.
        let text = "aéö";
        assert_eq!(masked_offset(text, 0), 0);
        assert_eq!(masked_offset(text, 3), 2 * MASK.len_utf8());
        assert_eq!(masked_offset(text, text.len()), 3 * MASK.len_utf8());
    }

    #[test]
    fn a_masked_offset_finds_its_way_back_to_the_text() {
        let text = "aéö";
        for offset in [0, 1, 3, text.len()] {
            assert_eq!(unmasked_offset(text, masked_offset(text, offset)), offset);
        }
    }

    #[test]
    fn text_being_composed_is_not_yet_committed() {
        // Pinyin "ni" typed after "a", still in the candidate window.
        assert_eq!(committed("ani", Some(&(1..3))), None);
        assert_eq!(committed("a你", None), Some("a你"));
    }

    #[test]
    fn an_offset_past_the_end_stops_at_the_end() {
        assert_eq!(unmasked_offset("ab", 100), 2);
        assert_eq!(unmasked_offset("", 0), 0);
    }

    #[test]
    fn horizontal_scroll_keeps_caret_visible_for_long_text() {
        // Text shorter than the viewport never scrolls.
        assert_eq!(
            next_scroll_offset_x(px(40.), px(60.), px(80.), px(200.)),
            px(0.)
        );
        // Typing at the end of a long URL scrolls right to keep the caret visible.
        let scrolled = next_scroll_offset_x(px(0.), px(500.), px(500.), px(200.));
        assert_eq!(scrolled, px(302.));
        // Moving left while still inside the visible window does not jump.
        assert_eq!(
            next_scroll_offset_x(scrolled, px(360.), px(500.), px(200.)),
            px(302.)
        );
        // Moving past the left visible edge scrolls left to reveal the caret.
        assert_eq!(
            next_scroll_offset_x(scrolled, px(260.), px(500.), px(200.)),
            px(260.)
        );
        // Jumping to Home scrolls back to 0.
        assert_eq!(
            next_scroll_offset_x(scrolled, px(0.), px(500.), px(200.)),
            px(0.)
        );
        // Zero viewport is safe and stays at 0.
        assert_eq!(
            next_scroll_offset_x(px(20.), px(100.), px(500.), px(0.)),
            px(0.)
        );
    }

    #[test]
    fn hit_test_x_uses_relative_bounds_origin_plus_scroll_offset() {
        let bounds = Bounds::new(point(px(120.), px(40.)), size(px(200.), px(24.)));
        // Point inside bounds maps to (point.x - bounds.left()) + scroll_offset_x.
        assert_eq!(
            line_x_for_point(bounds, point(px(150.), px(50.)), px(0.)),
            Some(px(30.))
        );
        assert_eq!(
            line_x_for_point(bounds, point(px(150.), px(50.)), px(85.)),
            Some(px(115.))
        );
        // Point outside bounds returns None.
        assert_eq!(
            line_x_for_point(bounds, point(px(100.), px(50.)), px(85.)),
            None
        );
        // Window-space hit-test clamps negative coordinates to 0.
        assert_eq!(line_x_for_window_x(px(150.), px(120.), px(85.)), px(115.));
        assert_eq!(line_x_for_window_x(px(100.), px(120.), px(10.)), px(0.));
    }

    #[test]
    fn undo_and_redo_restore_text_and_selection() {
        let mut undo_stack = Vec::new();
        let mut redo_stack = Vec::new();
        let mut content = SharedString::from("hello");
        let mut selected = 5..5;

        // Empty stacks are safe no-ops.
        assert!(!apply_undo(
            &mut undo_stack,
            &mut redo_stack,
            &mut content,
            &mut selected
        ));
        assert!(!apply_redo(
            &mut undo_stack,
            &mut redo_stack,
            &mut content,
            &mut selected
        ));

        push_undo_snapshot(&mut undo_stack, &mut redo_stack, &content, &selected);
        content = "hello world".into();
        selected = 11..11;

        push_undo_snapshot(&mut undo_stack, &mut redo_stack, &content, &selected);
        content = "hello!".into();
        selected = 6..6;

        assert!(apply_undo(
            &mut undo_stack,
            &mut redo_stack,
            &mut content,
            &mut selected
        ));
        assert_eq!(content.as_ref(), "hello world");
        assert_eq!(selected, 11..11);

        assert!(apply_undo(
            &mut undo_stack,
            &mut redo_stack,
            &mut content,
            &mut selected
        ));
        assert_eq!(content.as_ref(), "hello");
        assert_eq!(selected, 5..5);

        assert!(apply_redo(
            &mut undo_stack,
            &mut redo_stack,
            &mut content,
            &mut selected
        ));
        assert_eq!(content.as_ref(), "hello world");
        assert_eq!(selected, 11..11);

        // New edit clears redo history.
        push_undo_snapshot(&mut undo_stack, &mut redo_stack, &content, &selected);
        content = "hello rust".into();
        selected = 10..10;
        assert!(!apply_redo(
            &mut undo_stack,
            &mut redo_stack,
            &mut content,
            &mut selected
        ));
        assert_eq!(content.as_ref(), "hello rust");
    }

    #[test]
    fn undo_stack_respects_cap() {
        let mut undo_stack = Vec::new();
        let mut redo_stack = Vec::new();
        for i in 0..(UNDO_STACK_CAP + 10) {
            push_undo_snapshot(&mut undo_stack, &mut redo_stack, &format!("v{i}"), &(0..0));
        }
        assert_eq!(undo_stack.len(), UNDO_STACK_CAP);
        assert_eq!(undo_stack.first().unwrap().0, "v10");
        assert_eq!(
            undo_stack.last().unwrap().0,
            format!("v{}", UNDO_STACK_CAP + 9)
        );
    }

    #[derive(Default)]
    struct ImeHarness {
        content: SharedString,
        selected_range: Range<usize>,
        marked_range: Option<Range<usize>>,
        composition_undo: Option<UndoSnapshot>,
        undo_stack: Vec<(String, Range<usize>)>,
        redo_stack: Vec<(String, Range<usize>)>,
    }

    impl ImeHarness {
        fn new(text: &str, selected_range: Range<usize>) -> Self {
            Self {
                content: SharedString::from(text.to_owned()),
                selected_range,
                ..Self::default()
            }
        }

        fn replace_and_mark(&mut self, new_text: &str) {
            capture_composition_undo(
                &mut self.composition_undo,
                self.marked_range.as_ref(),
                &self.content,
                &self.selected_range,
            );
            let range = self
                .marked_range
                .clone()
                .unwrap_or_else(|| self.selected_range.clone());
            self.content =
                (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                    .into();
            self.marked_range =
                (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
            if new_text.is_empty() {
                commit_composition_undo(
                    &mut self.composition_undo,
                    &mut self.undo_stack,
                    &mut self.redo_stack,
                    &self.content,
                );
            }
            self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        }

        fn replace_text(&mut self, new_text: &str) {
            let range = self
                .marked_range
                .clone()
                .unwrap_or_else(|| self.selected_range.clone());
            let next_content =
                self.content[0..range.start].to_owned() + new_text + &self.content[range.end..];
            finalize_composition_undo(
                &mut self.composition_undo,
                &mut self.undo_stack,
                &mut self.redo_stack,
                &next_content,
                &self.content,
                &self.selected_range,
            );
            self.content = next_content.into();
            self.selected_range = range.start + new_text.len()..range.start + new_text.len();
            self.marked_range = None;
        }

        fn unmark(&mut self) {
            if self.marked_range.take().is_some() {
                commit_composition_undo(
                    &mut self.composition_undo,
                    &mut self.undo_stack,
                    &mut self.redo_stack,
                    &self.content,
                );
            }
        }

        fn undo(&mut self) -> bool {
            let ok = apply_undo(
                &mut self.undo_stack,
                &mut self.redo_stack,
                &mut self.content,
                &mut self.selected_range,
            );
            if ok {
                self.marked_range = None;
                self.composition_undo = None;
            }
            ok
        }

        fn redo(&mut self) -> bool {
            let ok = apply_redo(
                &mut self.undo_stack,
                &mut self.redo_stack,
                &mut self.content,
                &mut self.selected_range,
            );
            if ok {
                self.marked_range = None;
                self.composition_undo = None;
            }
            ok
        }
    }

    #[test]
    fn ime_pinyin_commit_undoes_to_pre_composition_text() {
        let mut h = ImeHarness::new("a", 1..1);
        h.replace_and_mark("n");
        assert!(h.undo_stack.is_empty());
        h.replace_and_mark("ni");
        assert!(h.undo_stack.is_empty());
        h.replace_text("你");
        assert_eq!(h.content.as_ref(), "a你");
        assert_eq!(h.undo_stack.len(), 1);
        assert!(h.composition_undo.is_none());

        assert!(h.undo());
        assert_eq!(h.content.as_ref(), "a");
        assert_eq!(h.selected_range, 1..1);

        assert!(h.redo());
        assert_eq!(h.content.as_ref(), "a你");
        assert_eq!(h.selected_range, 4..4);
    }

    #[test]
    fn ime_unmark_text_commit_undoes_and_redoes_cleanly() {
        let mut h = ImeHarness::new("a", 1..1);
        h.replace_and_mark("你");
        assert!(h.undo_stack.is_empty());
        h.unmark();
        assert_eq!(h.content.as_ref(), "a你");
        assert_eq!(h.undo_stack.len(), 1);
        assert!(h.composition_undo.is_none());

        assert!(h.undo());
        assert_eq!(h.content.as_ref(), "a");
        assert!(h.redo());
        assert_eq!(h.content.as_ref(), "a你");
    }

    #[test]
    fn ime_cancelled_composition_adds_no_extra_undo_step() {
        let mut h = ImeHarness::new("", 0..0);
        h.replace_text("a");
        assert_eq!(h.content.as_ref(), "a");
        assert_eq!(h.undo_stack.len(), 1);

        h.replace_and_mark("n");
        h.replace_and_mark("ni");
        h.replace_and_mark("");
        assert_eq!(h.content.as_ref(), "a");
        assert!(h.marked_range.is_none());
        assert!(h.composition_undo.is_none());
        assert_eq!(h.undo_stack.len(), 1);

        assert!(h.undo());
        assert_eq!(h.content.as_ref(), "");
    }

    #[test]
    fn ime_selection_replacement_restores_original_text_and_selection() {
        let mut h = ImeHarness::new("hello world", 6..11);
        h.replace_and_mark("shi");
        assert!(h.undo_stack.is_empty());
        h.replace_text("世界");
        assert_eq!(h.content.as_ref(), "hello 世界");
        assert_eq!(h.undo_stack.len(), 1);

        assert!(h.undo());
        assert_eq!(h.content.as_ref(), "hello world");
        assert_eq!(h.selected_range, 6..11);
    }

    #[test]
    fn strip_line_breaks_removes_cr_and_lf_without_allocating_clean_text() {
        assert!(matches!(
            strip_line_breaks("hello world"),
            std::borrow::Cow::Borrowed("hello world")
        ));
        assert_eq!(strip_line_breaks("\n").as_ref(), "");
        assert_eq!(strip_line_breaks("\r\n").as_ref(), "");
        assert_eq!(strip_line_breaks("foo\r\nbar\nbaz").as_ref(), "foobarbaz");
    }
}
