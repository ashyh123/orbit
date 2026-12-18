//! Translates gpui input events into CEF events.
//!
//! CEF speaks Windows virtual key codes (VK_*), so key names that gpui reports
//! on macOS are mapped over to those here.

use cef::{KeyEvent, KeyEventType, MouseButtonType, MouseEvent};
use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point};

// CEF's cef_event_flags_t. The sys side is an enum, so redefine them as plain
// u32 values to keep the bit twiddling readable.
const EVENTFLAG_SHIFT_DOWN: u32 = 1 << 1;
const EVENTFLAG_CONTROL_DOWN: u32 = 1 << 2;
const EVENTFLAG_ALT_DOWN: u32 = 1 << 3;
const EVENTFLAG_LEFT_MOUSE_BUTTON: u32 = 1 << 4;
const EVENTFLAG_MIDDLE_MOUSE_BUTTON: u32 = 1 << 5;
const EVENTFLAG_RIGHT_MOUSE_BUTTON: u32 = 1 << 6;
const EVENTFLAG_COMMAND_DOWN: u32 = 1 << 7;

/// gpui modifier state to CEF's `modifiers` bits.
pub(crate) fn modifiers(modifiers: &Modifiers) -> u32 {
    let mut flags = 0;
    if modifiers.shift {
        flags |= EVENTFLAG_SHIFT_DOWN;
    }
    if modifiers.control {
        flags |= EVENTFLAG_CONTROL_DOWN;
    }
    if modifiers.alt {
        flags |= EVENTFLAG_ALT_DOWN;
    }
    if modifiers.platform {
        // Command on macOS, which CEF calls COMMAND_DOWN.
        flags |= EVENTFLAG_COMMAND_DOWN;
    }
    flags
}

/// Adds the currently held mouse button to CEF's `modifiers` bits.
pub(crate) fn with_pressed_button(flags: u32, button: Option<MouseButton>) -> u32 {
    match button {
        Some(MouseButton::Left) => flags | EVENTFLAG_LEFT_MOUSE_BUTTON,
        Some(MouseButton::Middle) => flags | EVENTFLAG_MIDDLE_MOUSE_BUTTON,
        Some(MouseButton::Right) => flags | EVENTFLAG_RIGHT_MOUSE_BUTTON,
        _ => flags,
    }
}

/// Converts a window-space mouse position into the webview's view space (DIP).
pub(crate) fn mouse_event(
    position: Point<Pixels>,
    bounds: Bounds<Pixels>,
    modifier_flags: u32,
) -> MouseEvent {
    MouseEvent {
        x: f32::from(position.x - bounds.origin.x).round() as i32,
        y: f32::from(position.y - bounds.origin.y).round() as i32,
        modifiers: modifier_flags,
    }
}

/// gpui's `MouseButton` to CEF's button kind. Navigation buttons are ignored.
pub(crate) fn mouse_button(button: MouseButton) -> Option<MouseButtonType> {
    match button {
        MouseButton::Left => Some(MouseButtonType::LEFT),
        MouseButton::Middle => Some(MouseButtonType::MIDDLE),
        MouseButton::Right => Some(MouseButtonType::RIGHT),
        MouseButton::Navigate(_) => None,
    }
}

/// Builds a CEF `KeyEvent`. Leaving `size` unset gets the event rejected.
fn new_key_event(type_: KeyEventType, modifier_flags: u32) -> KeyEvent {
    KeyEvent {
        size: std::mem::size_of::<cef::sys::_cef_key_event_t>(),
        type_,
        modifiers: modifier_flags,
        ..Default::default()
    }
}

fn build_key_event(type_: KeyEventType, keystroke: &gpui::Keystroke) -> KeyEvent {
    let vk = windows_key_code(&keystroke.key);
    let mut event = new_key_event(type_, modifiers(&keystroke.modifiers));
    event.windows_key_code = vk;
    event.native_key_code = native_key_code(&keystroke.key, vk);
    event.character = key_character(keystroke);
    event.unmodified_character = unmodified_key_char(&keystroke.key);
    event
}

/// The physical key press.
pub(crate) fn key_down_event(keystroke: &gpui::Keystroke) -> KeyEvent {
    build_key_event(KeyEventType::RAWKEYDOWN, keystroke)
}

/// Whether a key should wait for AppKit to resolve it as committed text.
///
/// Return and Tab have a `key_char` in gpui, but AppKit handles them as editing
/// commands rather than calling `insertText:`. Holding those events would
/// therefore prevent CEF from ever seeing their physical key press.
pub(crate) fn should_wait_for_text_input(keystroke: &gpui::Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    !modifiers.control
        && !modifiers.platform
        && !modifiers.function
        && keystroke.key_char.as_deref().is_some_and(|text| {
            !text.is_empty() && text.chars().all(|character| !character.is_control())
        })
}

/// Character input committed by the platform text input client.
///
/// CEF does not derive text from `RAWKEYDOWN` for a windowless browser. GPUI's
/// input handler calls this only after AppKit has decided the keystroke is text,
/// so shortcuts never become accidental character input.
pub(crate) fn text_events(text: &str) -> Vec<KeyEvent> {
    text.encode_utf16()
        .map(|character| {
            // AppKit reports Return as LF, while Chromium's keyboard path uses
            // CR for the corresponding CHAR event.
            let character = if character == b'\n' as u16 {
                b'\r' as u16
            } else {
                character
            };
            let mut event = new_key_event(KeyEventType::CHAR, 0);
            event.windows_key_code = character as i32;
            event.character = character;
            event.unmodified_character = character;
            event
        })
        .collect()
}

/// The matching key release event.
pub(crate) fn key_up_event(keystroke: &gpui::Keystroke) -> KeyEvent {
    build_key_event(KeyEventType::KEYUP, keystroke)
}

fn key_character(keystroke: &gpui::Keystroke) -> u16 {
    match keystroke.key_char.as_deref() {
        Some(text) => first_utf16(text),
        None => named_key_char(&keystroke.key).unwrap_or(0),
    }
}

fn unmodified_key_char(key: &str) -> u16 {
    if let Some(ch) = named_key_char(key) {
        return ch;
    }
    if key.chars().count() == 1 {
        first_utf16(key)
    } else {
        0
    }
}

/// macOS AppKit / Chromium UTF-16 character codes for named non-printable keys.
fn named_key_char(key: &str) -> Option<u16> {
    match key {
        "up" => Some(0xF700),
        "down" => Some(0xF701),
        "left" => Some(0xF702),
        "right" => Some(0xF703),
        "f1" => Some(0xF704),
        "f2" => Some(0xF705),
        "f3" => Some(0xF706),
        "f4" => Some(0xF707),
        "f5" => Some(0xF708),
        "f6" => Some(0xF709),
        "f7" => Some(0xF70A),
        "f8" => Some(0xF70B),
        "f9" => Some(0xF70C),
        "f10" => Some(0xF70D),
        "f11" => Some(0xF70E),
        "f12" => Some(0xF70F),
        "delete" => Some(0xF728),
        "home" => Some(0xF729),
        "end" => Some(0xF72B),
        "pageup" => Some(0xF72C),
        "pagedown" => Some(0xF72D),
        "enter" => Some(0x0D),
        "tab" => Some(0x09),
        "backspace" => Some(0x08),
        "escape" => Some(0x1B),
        "space" => Some(0x20),
        _ => None,
    }
}

fn first_utf16(text: &str) -> u16 {
    text.encode_utf16().next().unwrap_or_default()
}

fn native_key_code(key: &str, _windows_key_code: i32) -> i32 {
    match key {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "=" => 24,
        "9" => 25,
        "7" => 26,
        "-" => 27,
        "8" => 28,
        "0" => 29,
        "]" => 30,
        "o" => 31,
        "u" => 32,
        "[" => 33,
        "i" => 34,
        "p" => 35,
        "enter" => 36,
        "l" => 37,
        "j" => 38,
        "'" => 39,
        "k" => 40,
        ";" => 41,
        "\\" => 42,
        "," => 43,
        "/" => 44,
        "n" => 45,
        "m" => 46,
        "." => 47,
        "tab" => 48,
        "space" => 49,
        "`" => 50,
        "backspace" => 51,
        "escape" => 53,
        "cmd" | "platform" => 55,
        "shift" => 56,
        "capslock" => 57,
        "alt" => 58,
        "ctrl" | "control" => 59,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f3" => 99,
        "f8" => 100,
        "f9" => 101,
        "f11" => 103,
        "f13" => 105,
        "f16" => 106,
        "f14" => 107,
        "f10" => 109,
        "f12" => 111,
        "f15" => 113,
        "insert" => 114,
        "home" => 115,
        "pageup" => 116,
        "delete" => 117,
        "f4" => 118,
        "end" => 119,
        "f2" => 120,
        "pagedown" => 121,
        "f1" => 122,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        _ => 0,
    }
}

/// gpui key name to Windows virtual key code.
///
/// gpui normalizes key names even on macOS ("enter", "escape", ...), so they are
/// mapped here onto the VK_* values CEF (that is, Chromium) expects.
fn windows_key_code(key: &str) -> i32 {
    match key {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" => 0x0D,
        "shift" => 0x10,
        "ctrl" | "control" => 0x11,
        "alt" => 0x12,
        "capslock" => 0x14,
        "escape" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2D,
        "delete" => 0x2E,
        "cmd" | "platform" => 0x5B,
        "-" => 0xBD,
        "=" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                // "a".."z" and "0".."9" map to their uppercase ASCII value.
                (Some(c), None) if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as i32,
                // "f1".."f24" run consecutively from VK_F1 (0x70).
                (Some('f'), Some(_)) => match key[1..].parse::<i32>() {
                    Ok(n) if (1..=24).contains(&n) => 0x70 + n - 1,
                    _ => 0,
                },
                _ => 0,
            }
        }
    }
}

/// The gpui keystrokes a CEF key-down could stand for, to match against the
/// application's shortcuts in windowed mode. Shifted symbols come in both
/// spellings gpui bindings use: `cmd-shift-[` and `cmd-{`.
/// Whether a key is Esc with nothing held down.
pub(crate) fn is_plain_escape(flags: u32, windows_key_code: i32) -> bool {
    const VK_ESCAPE: i32 = 0x1b;
    const HELD: u32 =
        EVENTFLAG_SHIFT_DOWN | EVENTFLAG_CONTROL_DOWN | EVENTFLAG_ALT_DOWN | EVENTFLAG_COMMAND_DOWN;
    windows_key_code == VK_ESCAPE && flags & HELD == 0
}

/// Whether a key is one that only changes what other keys mean: Shift,
/// Control, Option, Command on either side, Caps Lock. Pressing one is not
/// typing.
pub(crate) fn is_modifier_key(windows_key_code: i32) -> bool {
    const VK_SHIFT: i32 = 0x10;
    const VK_CONTROL: i32 = 0x11;
    const VK_MENU: i32 = 0x12;
    const VK_CAPITAL: i32 = 0x14;
    const VK_LWIN: i32 = 0x5b;
    const VK_RWIN: i32 = 0x5c;
    matches!(
        windows_key_code,
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_CAPITAL | VK_LWIN | VK_RWIN
    )
}

pub(crate) fn shortcut_candidates(flags: u32, windows_key_code: i32) -> Vec<gpui::Keystroke> {
    let Some((key, shifted)) = shortcut_key(windows_key_code) else {
        return Vec::new();
    };
    let shift = flags & EVENTFLAG_SHIFT_DOWN != 0;
    let modifiers = Modifiers {
        control: flags & EVENTFLAG_CONTROL_DOWN != 0,
        alt: flags & EVENTFLAG_ALT_DOWN != 0,
        shift,
        platform: flags & EVENTFLAG_COMMAND_DOWN != 0,
        function: false,
    };
    // Plain typing never counts as a shortcut.
    if !modifiers.control && !modifiers.alt && !modifiers.platform {
        return Vec::new();
    }
    let keystroke = |key: &str, modifiers: Modifiers| gpui::Keystroke {
        modifiers,
        key: key.into(),
        key_char: None,
    };
    let mut candidates = vec![keystroke(key, modifiers)];
    if let (true, Some(shifted)) = (shift, shifted) {
        candidates.push(keystroke(
            shifted,
            Modifiers {
                shift: false,
                ..modifiers
            },
        ));
    }
    candidates
}

/// gpui's name for a Windows virtual key code, and its shifted symbol if it
/// has one. Only keys that browser shortcuts use.
fn shortcut_key(code: i32) -> Option<(&'static str, Option<&'static str>)> {
    const LETTERS: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    Some(match code {
        0x41..=0x5A => (LETTERS[(code - 0x41) as usize], None),
        0x30..=0x39 => (DIGITS[(code - 0x30) as usize], None),
        0x09 => ("tab", None),
        0x25 => ("left", None),
        0x26 => ("up", None),
        0x27 => ("right", None),
        0x28 => ("down", None),
        0xBB => ("=", Some("+")),
        0xBD => ("-", Some("_")),
        0xDB => ("[", Some("{")),
        0xDD => ("]", Some("}")),
        _ => return None,
    })
}

/// The browser shortcuts no page gets to see, as in Chrome and Safari: the
/// ones that open, close and pick tabs, windows and Spaces, or leave the app.
/// Every other browser shortcut goes to the page first, and runs only if the
/// page leaves the key alone (see [`ShortcutRoute::PageFirst`]).
const HARD_RESERVED: &[&str] = &[
    "secondary-t",
    "secondary-shift-t",
    "secondary-n",
    "secondary-shift-n",
    "secondary-w",
    "secondary-shift-w",
    "secondary-q",
    "secondary-l",
    "secondary-,",
    "secondary-1",
    "secondary-2",
    "secondary-3",
    "secondary-4",
    "secondary-5",
    "secondary-6",
    "secondary-7",
    "secondary-8",
    "secondary-9",
    "ctrl-tab",
    "ctrl-shift-tab",
    // Tab cycling, both spellings gpui bindings use.
    "secondary-{",
    "secondary-}",
    "secondary-shift-[",
    "secondary-shift-]",
    "cmd-alt-left",
    "cmd-alt-right",
    "cmd-alt-up",
    "cmd-alt-down",
    "cmd-h",
    "cmd-alt-h",
    "cmd-m",
    "ctrl-cmd-f",
    "ctrl-1",
    "ctrl-2",
    "ctrl-3",
    "ctrl-4",
    "ctrl-5",
    "ctrl-6",
    "ctrl-7",
    "ctrl-8",
    "ctrl-9",
];

fn same_keys(a: &gpui::Keystroke, b: &gpui::Keystroke) -> bool {
    a.modifiers == b.modifiers && a.key == b.key
}

/// Whether a keystroke is one of [`HARD_RESERVED`].
pub(crate) fn is_hard_reserved(keystroke: &gpui::Keystroke) -> bool {
    static PARSED: std::sync::OnceLock<Vec<gpui::Keystroke>> = std::sync::OnceLock::new();
    PARSED
        .get_or_init(|| {
            HARD_RESERVED
                .iter()
                .filter_map(|keys| gpui::Keystroke::parse(keys).ok())
                .collect()
        })
        .iter()
        .any(|reserved| same_keys(reserved, keystroke))
}

/// Who gets a key pressed while a page has the keyboard. Ordered: when a
/// key could be read more than one way, the greatest route wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ShortcutRoute {
    /// No browser shortcut: the page's alone.
    Page,
    /// A browser shortcut the page sees first. The browser runs it only if
    /// the page leaves it unhandled (no `preventDefault`, no editing command).
    PageFirst,
    /// Taken before the page sees it.
    Browser,
}

/// The route of a keystroke, given whether the browser binds it at all
/// (`bound`) and whether it is held back from pages until the user next types
/// in one (`held_until_typing`, see `Runtime::reserve_until_typing`).
pub(crate) fn route_shortcut(
    keystroke: &gpui::Keystroke,
    bound: bool,
    held_until_typing: bool,
) -> ShortcutRoute {
    if held_until_typing || (bound && is_hard_reserved(keystroke)) {
        ShortcutRoute::Browser
    } else if bound {
        ShortcutRoute::PageFirst
    } else {
        ShortcutRoute::Page
    }
}

/// The ways gpui bindings may spell a keystroke: as it is, and, for Shift
/// with a key that has a shifted symbol, as that symbol (`cmd-shift-[` and
/// `cmd-{`), as [`shortcut_candidates`] does for a CEF key event.
pub(crate) fn spellings(keystroke: &gpui::Keystroke) -> Vec<gpui::Keystroke> {
    const SHIFTED: [(&str, &str); 4] = [("=", "+"), ("-", "_"), ("[", "{"), ("]", "}")];
    let mut spellings = vec![keystroke.clone()];
    if keystroke.modifiers.shift {
        if let Some((_, shifted)) = SHIFTED.iter().find(|(key, _)| *key == keystroke.key) {
            spellings.push(gpui::Keystroke {
                modifiers: Modifiers {
                    shift: false,
                    ..keystroke.modifiers
                },
                key: (*shifted).into(),
                key_char: None,
            });
        }
    }
    spellings
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, Keystroke};

    fn keystroke(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.into(),
            key_char: key_char.map(Into::into),
        }
    }

    fn bounds(x: f32, y: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(800.), px(600.)),
        }
    }

    #[test]
    fn mouse_position_is_relative_to_the_element() {
        // The webview rarely sits at the window origin, so the offset has to go.
        let event = mouse_event(point(px(140.), px(90.)), bounds(100., 50.), 0);
        assert_eq!((event.x, event.y), (40, 40));
    }

    #[test]
    fn mouse_position_rounds_rather_than_truncates() {
        let event = mouse_event(point(px(10.6), px(10.4)), bounds(0., 0.), 0);
        assert_eq!((event.x, event.y), (11, 10));
    }

    #[test]
    fn modifiers_map_to_cef_flags() {
        let mods = Modifiers {
            shift: true,
            platform: true,
            ..Default::default()
        };
        let flags = modifiers(&mods);
        assert_eq!(flags & EVENTFLAG_SHIFT_DOWN, EVENTFLAG_SHIFT_DOWN);
        assert_eq!(flags & EVENTFLAG_COMMAND_DOWN, EVENTFLAG_COMMAND_DOWN);
        assert_eq!(flags & EVENTFLAG_CONTROL_DOWN, 0);
    }

    #[test]
    fn held_button_is_added_to_the_flags() {
        assert_eq!(
            with_pressed_button(0, Some(MouseButton::Left)),
            EVENTFLAG_LEFT_MOUSE_BUTTON
        );
        // Drag events carry no button while the mouse is merely moving.
        assert_eq!(with_pressed_button(0, None), 0);
        // Navigation buttons have no CEF flag, so they must not corrupt the mask.
        assert_eq!(
            with_pressed_button(
                0,
                Some(MouseButton::Navigate(gpui::NavigationDirection::Back))
            ),
            0
        );
    }

    #[test]
    fn a_key_press_maps_the_physical_key() {
        let event = key_down_event(&keystroke("a", Some("a"), Modifiers::default()));
        assert_eq!(event.type_, KeyEventType::RAWKEYDOWN);
        assert_eq!(event.windows_key_code, 'A' as i32);
        assert_eq!(event.character, 'a' as u16);
        assert_eq!(event.unmodified_character, 'a' as u16);
    }

    #[test]
    fn printable_keys_wait_for_appkit_text_input() {
        assert!(should_wait_for_text_input(&keystroke(
            "a",
            Some("a"),
            Modifiers::default()
        )));
        assert!(should_wait_for_text_input(&keystroke(
            "space",
            Some(" "),
            Modifiers::default()
        )));
    }

    #[test]
    fn editing_commands_do_not_wait_for_text_input() {
        assert!(!should_wait_for_text_input(&keystroke(
            "enter",
            Some("\n"),
            Modifiers::default()
        )));
        assert!(!should_wait_for_text_input(&keystroke(
            "tab",
            Some("\t"),
            Modifiers::default()
        )));
    }

    #[test]
    fn every_unicode_control_character_bypasses_text_input() {
        for value in 0..=0x9f {
            let Some(character) = char::from_u32(value) else {
                continue;
            };
            if !character.is_control() {
                continue;
            }

            let text = character.to_string();
            assert!(
                !should_wait_for_text_input(&keystroke(
                    "synthetic-control",
                    Some(&text),
                    Modifiers::default()
                )),
                "U+{value:04X} must be forwarded as a raw key"
            );
        }
    }

    #[test]
    fn named_editing_and_navigation_keys_bypass_text_input() {
        for key in [
            "backspace",
            "delete",
            "escape",
            "insert",
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "pageup",
            "pagedown",
        ] {
            assert!(
                !should_wait_for_text_input(&keystroke(key, None, Modifiers::default())),
                "{key} must be forwarded as a raw key"
            );
            assert_ne!(
                windows_key_code(key),
                0,
                "{key} must have a CEF virtual-key mapping"
            );
        }
    }

    #[test]
    fn shortcuts_and_function_keys_bypass_text_input() {
        for modifiers in [
            Modifiers {
                control: true,
                ..Default::default()
            },
            Modifiers {
                platform: true,
                ..Default::default()
            },
            Modifiers {
                function: true,
                ..Default::default()
            },
        ] {
            assert!(!should_wait_for_text_input(&keystroke(
                "a",
                Some("a"),
                modifiers
            )));
        }
    }

    #[test]
    fn committed_text_emits_character_input() {
        let events = text_events("a");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].type_, KeyEventType::CHAR);
        assert_eq!(events[0].character, 'a' as u16);
    }

    #[test]
    fn committed_unicode_preserves_utf16() {
        let events = text_events("日本");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].character, '日' as u16);
        assert_eq!(events[1].character, '本' as u16);
    }

    #[test]
    fn macos_uses_native_hardware_key_codes() {
        let event = key_down_event(&keystroke("x", Some("x"), Modifiers::default()));
        assert_eq!(event.windows_key_code, 'X' as i32);
        assert_eq!(event.native_key_code, 7);
    }

    #[test]
    fn shortcuts_keep_their_modifiers() {
        // Cmd-A has to reach the page as a shortcut, not as text.
        let event = key_down_event(&keystroke(
            "a",
            Some("a"),
            Modifiers {
                platform: true,
                ..Default::default()
            },
        ));
        assert_eq!(
            event.modifiers & EVENTFLAG_COMMAND_DOWN,
            EVENTFLAG_COMMAND_DOWN
        );
    }

    #[test]
    fn keys_without_text_still_reach_the_page() {
        let event = key_down_event(&keystroke("left", None, Modifiers::default()));
        assert_eq!(event.windows_key_code, 0x25);
        assert_eq!(event.native_key_code, 123);
        assert_eq!(event.character, 0xF702);
        assert_eq!(event.unmodified_character, 0xF702);
    }

    #[test]
    fn navigation_keys_use_function_key_codepoints_instead_of_first_letter() {
        let cases = [
            ("pagedown", 0x22, 121, 0xF72D_u16, b'p' as u16),
            ("pageup", 0x21, 116, 0xF72C_u16, b'p' as u16),
            ("home", 0x24, 115, 0xF729_u16, b'h' as u16),
            ("end", 0x23, 119, 0xF72B_u16, b'e' as u16),
            ("left", 0x25, 123, 0xF702_u16, b'l' as u16),
            ("right", 0x27, 124, 0xF703_u16, b'r' as u16),
            ("up", 0x26, 126, 0xF700_u16, b'u' as u16),
            ("down", 0x28, 125, 0xF701_u16, b'd' as u16),
        ];

        for (key, expected_vk, expected_native, expected_char, forbidden_ascii) in cases {
            for event in [
                key_down_event(&keystroke(key, None, Modifiers::default())),
                key_up_event(&keystroke(key, None, Modifiers::default())),
            ] {
                assert_eq!(event.windows_key_code, expected_vk, "{key}");
                assert_eq!(event.native_key_code, expected_native, "{key}");
                assert_eq!(event.character, expected_char, "{key}");
                assert_eq!(event.unmodified_character, expected_char, "{key}");
                assert_ne!(event.unmodified_character, forbidden_ascii, "{key}");
            }
        }

        // Unknown multi-character key names must not emit their first ASCII byte.
        let unknown = key_down_event(&keystroke("unknownkey", None, Modifiers::default()));
        assert_eq!(unknown.character, 0);
        assert_eq!(unknown.unmodified_character, 0);
    }

    #[test]
    fn key_events_carry_their_size() {
        // CEF rejects the event outright when size is left at zero.
        let expected = std::mem::size_of::<cef::sys::_cef_key_event_t>();
        assert_eq!(
            key_down_event(&keystroke("a", Some("a"), Modifiers::default())).size,
            expected
        );
        assert_eq!(
            key_up_event(&keystroke("a", Some("a"), Modifiers::default())).size,
            expected
        );
    }

    #[test]
    fn named_keys_map_to_virtual_key_codes() {
        assert_eq!(windows_key_code("enter"), 0x0D);
        assert_eq!(windows_key_code("escape"), 0x1B);
        assert_eq!(windows_key_code("backspace"), 0x08);
        assert_eq!(windows_key_code("f1"), 0x70);
        assert_eq!(windows_key_code("f12"), 0x7B);
        assert_eq!(windows_key_code("\\"), 0xDC);
    }

    #[test]
    fn letters_and_digits_use_their_ascii_uppercase() {
        assert_eq!(windows_key_code("z"), 'Z' as i32);
        assert_eq!(windows_key_code("7"), '7' as i32);
    }

    #[test]
    fn unknown_keys_map_to_zero_instead_of_panicking() {
        // gpui reports layout-specific names this table does not cover.
        assert_eq!(windows_key_code("f99"), 0);
        assert_eq!(windows_key_code(""), 0);
        assert_eq!(windows_key_code("unknownkey"), 0);
        // Multi-byte input must not panic on a byte-wise slice.
        assert_eq!(windows_key_code("あ"), 0);
    }

    fn parsed(keys: &str) -> Keystroke {
        Keystroke::parse(keys).unwrap_or_else(|error| panic!("{keys}: {error}"))
    }

    #[test]
    fn every_hard_reserved_shortcut_is_one_gpui_can_read() {
        for keys in HARD_RESERVED {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn tab_window_and_app_shortcuts_are_hard_reserved() {
        for keys in [
            "secondary-t",
            "secondary-shift-t",
            "secondary-w",
            "secondary-n",
            "secondary-shift-n",
            "secondary-q",
            "secondary-l",
            "secondary-1",
            "secondary-9",
            "ctrl-tab",
            "secondary-{",
            "secondary-}",
        ] {
            assert!(is_hard_reserved(&parsed(keys)), "{keys}");
        }
    }

    #[test]
    fn shortcuts_editors_use_are_not_hard_reserved() {
        // Google Docs underline and indent, VS Code's delete line, and the
        // page's own find, find next, print, save, bookmark and view keys.
        for keys in [
            "secondary-u",
            "secondary-[",
            "secondary-]",
            "secondary-shift-k",
            "secondary-s",
            "secondary-d",
            "secondary-f",
            "secondary-g",
            "secondary-p",
            "secondary-r",
            "secondary-y",
            "secondary-b",
            "secondary-z",
            "secondary-c",
            "secondary-v",
        ] {
            assert!(!is_hard_reserved(&parsed(keys)), "{keys}");
        }
    }

    #[test]
    fn a_bound_shortcut_goes_to_the_page_first_unless_hard_reserved() {
        let route = |keys: &str| route_shortcut(&parsed(keys), true, false);
        assert_eq!(route("secondary-t"), ShortcutRoute::Browser);
        assert_eq!(route("secondary-w"), ShortcutRoute::Browser);
        assert_eq!(route("secondary-u"), ShortcutRoute::PageFirst);
        assert_eq!(route("secondary-["), ShortcutRoute::PageFirst);
        assert_eq!(route("secondary-shift-k"), ShortcutRoute::PageFirst);
        assert_eq!(route("secondary-s"), ShortcutRoute::PageFirst);
        assert_eq!(route("secondary-d"), ShortcutRoute::PageFirst);
        assert_eq!(route("secondary-f"), ShortcutRoute::PageFirst);
    }

    #[test]
    fn an_unbound_key_is_the_pages_even_if_hard_reserved() {
        // The browser takes only keys it has something to do with.
        assert_eq!(
            route_shortcut(&parsed("secondary-shift-w"), false, false),
            ShortcutRoute::Page
        );
        assert_eq!(
            route_shortcut(&parsed("secondary-b"), false, false),
            ShortcutRoute::Page
        );
    }

    #[test]
    fn a_key_held_until_typing_is_the_browsers() {
        // Cmd-Z right after closing a tab reopens it, as before.
        assert_eq!(
            route_shortcut(&parsed("secondary-z"), false, true),
            ShortcutRoute::Browser
        );
    }

    #[test]
    fn a_shifted_symbol_is_spelled_both_ways() {
        let spelled = spellings(&parsed("cmd-shift-["));
        assert_eq!(spelled.len(), 2);
        assert!(same_keys(&spelled[1], &parsed("cmd-{")));
        assert_eq!(spellings(&parsed("cmd-u")).len(), 1);
    }
}
