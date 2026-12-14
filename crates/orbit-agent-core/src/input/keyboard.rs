//! Key combinations and the key descriptions Chromium expects.

pub fn modifiers_bitmask(modifiers: &[String]) -> i64 {
    let mut held = 0;
    for modifier in modifiers {
        held |= match modifier.to_ascii_lowercase().as_str() {
            "alt" | "option" | "opt" => 1,
            "control" | "ctrl" => 2,
            "meta" | "command" | "cmd" => 4,
            "shift" => 8,
            _ => 0,
        };
    }
    held
}

fn normalize_modifier(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" => "control".to_string(),
        // Orbit only runs on macOS, where ControlOrMeta means Command
        // (Playwright semantics).
        "controlormeta" | "ctrlormeta" => "meta".to_string(),
        "shift" => "shift".to_string(),
        "alt" | "option" | "opt" => "alt".to_string(),
        "meta" | "command" | "cmd" => "meta".to_string(),
        other => other.to_string(),
    }
}

/// Expands a key combo string such as `"Shift+ArrowDown"`, `"Control+a"`, or
/// `"ControlOrMeta+a"` into `(key, modifiers)`, merging any `extra_modifiers`.
/// Bare `"+"` stays `"+"`; `"ControlOrMeta"` becomes `"meta"` because Orbit
/// only runs on macOS.
pub fn parse_key_combo(raw_key: &str, extra_modifiers: &[String]) -> (String, Vec<String>) {
    let mut modifiers: Vec<String> = Vec::new();
    let mut push_mod = |m: &str| {
        let norm = normalize_modifier(m);
        if !norm.is_empty() && !modifiers.iter().any(|existing| existing == &norm) {
            modifiers.push(norm);
        }
    };

    let key = if raw_key == "+" {
        "+".to_string()
    } else if let Some(prefix) = raw_key.strip_suffix("++") {
        for part in prefix.split('+') {
            push_mod(part);
        }
        "+".to_string()
    } else if raw_key.contains('+') {
        let parts: Vec<&str> = raw_key.split('+').collect();
        for part in &parts[..parts.len() - 1] {
            push_mod(part);
        }
        parts[parts.len() - 1].to_string()
    } else {
        raw_key.to_string()
    };

    for m in extra_modifiers {
        push_mod(m);
    }
    (key, modifiers)
}

/// Names a pressed combo for replies, such as `"Meta+A"` or `"Shift+ArrowDown"`.
pub fn describe_key_combo(key: &str, modifiers: &[String]) -> String {
    let mut parts: Vec<String> = modifiers
        .iter()
        .map(|m| match m.as_str() {
            "control" => "Control".to_string(),
            "alt" => "Alt".to_string(),
            "meta" => "Meta".to_string(),
            "shift" => "Shift".to_string(),
            other => other.to_string(),
        })
        .collect();
    let mut chars = key.chars();
    let key = match (chars.next(), chars.next()) {
        (Some(c), None) if !modifiers.is_empty() && c.is_ascii_alphabetic() => {
            c.to_ascii_uppercase().to_string()
        }
        _ => key.to_string(),
    };
    parts.push(key);
    parts.join("+")
}

/// macOS key bindings from Playwright's `macEditingCommands` table, one per
/// line: `Shift+Control+Alt+Meta+<code>` (in that modifier order), then its
/// commands, separated by spaces.
const MAC_EDITING_COMMANDS: &str = "
Backspace deleteBackward:
Enter insertNewline:
NumpadEnter insertNewline:
Escape cancelOperation:
ArrowUp moveUp:
ArrowDown moveDown:
ArrowLeft moveLeft:
ArrowRight moveRight:
F5 complete:
Delete deleteForward:
Home scrollToBeginningOfDocument:
End scrollToEndOfDocument:
PageUp scrollPageUp:
PageDown scrollPageDown:
Shift+Backspace deleteBackward:
Shift+Enter insertNewline:
Shift+NumpadEnter insertNewline:
Shift+Escape cancelOperation:
Shift+ArrowUp moveUpAndModifySelection:
Shift+ArrowDown moveDownAndModifySelection:
Shift+ArrowLeft moveLeftAndModifySelection:
Shift+ArrowRight moveRightAndModifySelection:
Shift+F5 complete:
Shift+Delete deleteForward:
Shift+Home moveToBeginningOfDocumentAndModifySelection:
Shift+End moveToEndOfDocumentAndModifySelection:
Shift+PageUp pageUpAndModifySelection:
Shift+PageDown pageDownAndModifySelection:
Shift+Numpad5 delete:
Control+Tab selectNextKeyView:
Control+Enter insertLineBreak:
Control+NumpadEnter insertLineBreak:
Control+Quote insertSingleQuoteIgnoringSubstitution:
Control+KeyA moveToBeginningOfParagraph:
Control+KeyB moveBackward:
Control+KeyD deleteForward:
Control+KeyE moveToEndOfParagraph:
Control+KeyF moveForward:
Control+KeyH deleteBackward:
Control+KeyK deleteToEndOfParagraph:
Control+KeyL centerSelectionInVisibleArea:
Control+KeyN moveDown:
Control+KeyO insertNewlineIgnoringFieldEditor: moveBackward:
Control+KeyP moveUp:
Control+KeyT transpose:
Control+KeyV pageDown:
Control+KeyY yank:
Control+Backspace deleteBackwardByDecomposingPreviousCharacter:
Control+ArrowUp scrollPageUp:
Control+ArrowDown scrollPageDown:
Control+ArrowLeft moveToLeftEndOfLine:
Control+ArrowRight moveToRightEndOfLine:
Shift+Control+Enter insertLineBreak:
Shift+Control+NumpadEnter insertLineBreak:
Shift+Control+Tab selectPreviousKeyView:
Shift+Control+Quote insertDoubleQuoteIgnoringSubstitution:
Shift+Control+KeyA moveToBeginningOfParagraphAndModifySelection:
Shift+Control+KeyB moveBackwardAndModifySelection:
Shift+Control+KeyE moveToEndOfParagraphAndModifySelection:
Shift+Control+KeyF moveForwardAndModifySelection:
Shift+Control+KeyN moveDownAndModifySelection:
Shift+Control+KeyP moveUpAndModifySelection:
Shift+Control+KeyV pageDownAndModifySelection:
Shift+Control+Backspace deleteBackwardByDecomposingPreviousCharacter:
Shift+Control+ArrowUp scrollPageUp:
Shift+Control+ArrowDown scrollPageDown:
Shift+Control+ArrowLeft moveToLeftEndOfLineAndModifySelection:
Shift+Control+ArrowRight moveToRightEndOfLineAndModifySelection:
Alt+Backspace deleteWordBackward:
Alt+Enter insertNewlineIgnoringFieldEditor:
Alt+NumpadEnter insertNewlineIgnoringFieldEditor:
Alt+Escape complete:
Alt+ArrowUp moveBackward: moveToBeginningOfParagraph:
Alt+ArrowDown moveForward: moveToEndOfParagraph:
Alt+ArrowLeft moveWordLeft:
Alt+ArrowRight moveWordRight:
Alt+Delete deleteWordForward:
Alt+PageUp pageUp:
Alt+PageDown pageDown:
Shift+Alt+Backspace deleteWordBackward:
Shift+Alt+Enter insertNewlineIgnoringFieldEditor:
Shift+Alt+NumpadEnter insertNewlineIgnoringFieldEditor:
Shift+Alt+Escape complete:
Shift+Alt+ArrowUp moveParagraphBackwardAndModifySelection:
Shift+Alt+ArrowDown moveParagraphForwardAndModifySelection:
Shift+Alt+ArrowLeft moveWordLeftAndModifySelection:
Shift+Alt+ArrowRight moveWordRightAndModifySelection:
Shift+Alt+Delete deleteWordForward:
Shift+Alt+PageUp pageUp:
Shift+Alt+PageDown pageDown:
Control+Alt+KeyB moveWordBackward:
Control+Alt+KeyF moveWordForward:
Control+Alt+Backspace deleteWordBackward:
Shift+Control+Alt+KeyB moveWordBackwardAndModifySelection:
Shift+Control+Alt+KeyF moveWordForwardAndModifySelection:
Shift+Control+Alt+Backspace deleteWordBackward:
Meta+NumpadSubtract cancel:
Meta+Backspace deleteToBeginningOfLine:
Meta+ArrowUp moveToBeginningOfDocument:
Meta+ArrowDown moveToEndOfDocument:
Meta+ArrowLeft moveToLeftEndOfLine:
Meta+ArrowRight moveToRightEndOfLine:
Shift+Meta+NumpadSubtract cancel:
Shift+Meta+Backspace deleteToBeginningOfLine:
Shift+Meta+ArrowUp moveToBeginningOfDocumentAndModifySelection:
Shift+Meta+ArrowDown moveToEndOfDocumentAndModifySelection:
Shift+Meta+ArrowLeft moveToLeftEndOfLineAndModifySelection:
Shift+Meta+ArrowRight moveToRightEndOfLineAndModifySelection:
Meta+KeyA selectAll:
Meta+KeyC copy:
Meta+KeyX cut:
Meta+KeyV paste:
Meta+KeyZ undo:
Shift+Meta+KeyZ redo:
";

/// The editing commands for `Input.dispatchKeyEvent`'s `commands` field when
/// `code` is pressed with the `held` modifier bitmask, as Playwright sends them:
/// `insert*` commands are dropped (the key's text already inserts) and the
/// trailing `:` is trimmed.
pub fn mac_editing_commands(code: &str, held: i64) -> Vec<&'static str> {
    let mut shortcut = String::new();
    for (bit, name) in [(8, "Shift+"), (2, "Control+"), (1, "Alt+"), (4, "Meta+")] {
        if held & bit != 0 {
            shortcut.push_str(name);
        }
    }
    shortcut.push_str(code);
    MAC_EDITING_COMMANDS
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next() == Some(shortcut.as_str())).then_some(fields)
        })
        .into_iter()
        .flatten()
        .filter(|command| !command.starts_with("insert"))
        .map(|command| command.trim_end_matches(':'))
        .collect()
}

/// A key as DevTools wants it described.
pub struct Key {
    pub key: String,
    pub code: String,
    pub virtual_key: u32,
    /// What it writes, if anything.
    pub text: Option<String>,
}

impl Key {
    pub fn named(name: &str) -> Option<Self> {
        let plain = |key: &str, code: &str, virtual_key: u32, text: Option<&str>| {
            Some(Self {
                key: key.to_string(),
                code: code.to_string(),
                virtual_key,
                text: text.map(str::to_string),
            })
        };
        match name {
            "Enter" | "Return" => plain("Enter", "Enter", 13, Some("\r")),
            "Tab" => plain("Tab", "Tab", 9, None),
            "Escape" | "Esc" => plain("Escape", "Escape", 27, None),
            "Backspace" => plain("Backspace", "Backspace", 8, None),
            "Delete" => plain("Delete", "Delete", 46, None),
            "Space" | " " => plain(" ", "Space", 32, Some(" ")),
            "ArrowLeft" => plain("ArrowLeft", "ArrowLeft", 37, None),
            "ArrowUp" => plain("ArrowUp", "ArrowUp", 38, None),
            "ArrowRight" => plain("ArrowRight", "ArrowRight", 39, None),
            "ArrowDown" => plain("ArrowDown", "ArrowDown", 40, None),
            "PageUp" => plain("PageUp", "PageUp", 33, None),
            "PageDown" => plain("PageDown", "PageDown", 34, None),
            "End" => plain("End", "End", 35, None),
            "Home" => plain("Home", "Home", 36, None),
            "Shift" | "ShiftLeft" => plain("Shift", "ShiftLeft", 16, None),
            "ShiftRight" => plain("Shift", "ShiftRight", 16, None),
            "Control" | "ControlLeft" | "Ctrl" => plain("Control", "ControlLeft", 17, None),
            "ControlRight" => plain("Control", "ControlRight", 17, None),
            "Alt" | "AltLeft" | "Option" => plain("Alt", "AltLeft", 18, None),
            "AltRight" => plain("Alt", "AltRight", 18, None),
            "Meta" | "MetaLeft" | "Command" => plain("Meta", "MetaLeft", 91, None),
            "MetaRight" => plain("Meta", "MetaRight", 92, None),
            _ => {
                let mut characters = name.chars();
                let (Some(character), None) = (characters.next(), characters.next()) else {
                    return None;
                };
                if character.is_control() {
                    return None;
                }
                let upper = character.to_ascii_uppercase();
                let (code, virtual_key) = match upper {
                    'A'..='Z' => (format!("Key{upper}"), upper as u32),
                    '0'..='9' => (format!("Digit{upper}"), upper as u32),
                    _ => (String::new(), 0),
                };
                Some(Self {
                    key: character.to_string(),
                    code,
                    virtual_key,
                    text: Some(character.to_string()),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let held = |mods: &[&str]| {
            modifiers_bitmask(&mods.iter().map(|m| m.to_string()).collect::<Vec<_>>())
        };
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
}
