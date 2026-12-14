//! Reply wording that depends only on plain data, kept apart from the tools
//! so it can be tested without a page.

/// What kind of field a `type` call wrote into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Input,
    TextArea,
    /// A `contenteditable` element.
    Editable,
}

/// A field's value read back after `type` wrote into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldReadback {
    pub kind: FieldKind,
    /// The input's `type` property (lowercase), empty for other kinds.
    pub input_type: String,
    pub value: String,
}

impl FieldReadback {
    /// Reads the renderer's `{kind, type, value}` answer; `None` when the
    /// element was not a text field.
    pub fn from_parts(kind: &str, input_type: &str, value: &str) -> Option<Self> {
        let kind = match kind {
            "input" => FieldKind::Input,
            "textarea" => FieldKind::TextArea,
            "editable" => FieldKind::Editable,
            _ => return None,
        };
        Some(Self {
            kind,
            input_type: input_type.to_ascii_lowercase(),
            value: value.to_string(),
        })
    }
}

/// Input types whose value the browser parses into a canonical form, so it
/// may differ from what was typed, or stay empty when the text doesn't parse.
/// The second item is an example of what the field accepts.
fn normalizing_input(input_type: &str) -> Option<(&'static str, &'static str)> {
    Some(match input_type {
        "time" => ("time", "14:30"),
        "date" => ("date", "2024-05-31"),
        "datetime-local" => ("date and time", "2024-05-31T14:30"),
        "month" => ("month", "2024-05"),
        "week" => ("week", "2024-W22"),
        "number" => ("number", "42"),
        "range" => ("range", "50"),
        "color" => ("color", "#ff0000"),
        "email" => ("email", "name@example.com"),
        "url" => ("URL", "https://example.com"),
        _ => return None,
    })
}

/// A value quoted for a reply, cut short when long.
fn quoted(value: &str) -> String {
    const MAX: usize = 80;
    if value.chars().count() <= MAX {
        format!("{value:?}")
    } else {
        let cut: String = value.chars().take(MAX).collect();
        format!("{cut:?}…")
    }
}

/// Says what went wrong when a field's value, read back after typing `text`
/// into `name`, does not show the text. `None` when it does, or when the
/// field is of a kind whose value can't be judged.
pub fn type_readback_warning(
    name: &str,
    text: &str,
    clear: bool,
    field: &FieldReadback,
) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let typed = quoted(text);
    let normalizing = match field.kind {
        FieldKind::Input => normalizing_input(&field.input_type),
        _ => None,
    };
    if field.value.is_empty() {
        let hint = normalizing.map_or(String::new(), |(what, example)| {
            format!("; this is a {what} field, which expects a value like {example}")
        });
        return Some(format!(
            "Typed {typed} into {name}, but its value is still empty{hint}."
        ));
    }
    // A field that normalizes its value, or a rich editor that reshapes what
    // it is given, has taken something in: that is all we can tell.
    if normalizing.is_some() || field.kind == FieldKind::Editable {
        return None;
    }
    // Text areas store line breaks as \n.
    let expected = text.replace("\r\n", "\n").replace('\r', "\n");
    let shows_text = if clear {
        field.value == expected
    } else {
        field.value.contains(&expected)
    };
    if shows_text {
        return None;
    }
    if field.input_type == "password" {
        return Some(format!(
            "Typed {typed} into {name}, but its value does not match what was typed."
        ));
    }
    Some(format!(
        "Typed {typed} into {name}, but its value is now {}.",
        quoted(&field.value)
    ))
}

/// The error for a call that needs the page while a JavaScript dialog is
/// open: the page is frozen until `dialog` answers it.
pub fn dialog_blocks_message(kind: &str, message: &str) -> String {
    let (article, kind) = match kind {
        "" => ("A", ""),
        k if k.starts_with(['a', 'e', 'i', 'o', 'u']) => ("An", k),
        k => ("A", k),
    };
    let kind = if kind.is_empty() {
        String::new()
    } else {
        format!("{kind} ")
    };
    format!(
        "{article} {kind}dialog is open on this page ({message:?}), and the page can't be read \
         or used until it is answered. Call `dialog` to accept or dismiss it, then try again (in a \
         script: `await page.dialog(true)` now, or `page.once(\"dialog\", d => d.accept())` before the action)."
    )
}

/// What `click` says it did. The nudge to take a snapshot is left out when
/// one is already attached (`then_snapshot`).
pub fn click_reply(name: &str, went: Option<&str>, snapshot_attached: bool) -> String {
    let mut text = format!("Clicked {name}.");
    if let Some(to) = went {
        text.push_str(&format!(" The page went to {to}."));
    }
    if !snapshot_attached {
        text.push_str(if went.is_some() {
            " Take a new snapshot."
        } else {
            " Take a new snapshot to see what changed."
        });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(kind: FieldKind, input_type: &str, value: &str) -> FieldReadback {
        FieldReadback {
            kind,
            input_type: input_type.to_string(),
            value: value.to_string(),
        }
    }

    const NAME: &str = "the textbox \"Preferred delivery time:\"";

    #[test]
    fn empty_time_field_names_the_expected_format() {
        let warning =
            type_readback_warning(NAME, "1430", false, &field(FieldKind::Input, "time", ""))
                .expect("an empty field is a warning");
        assert_eq!(
            warning,
            "Typed \"1430\" into the textbox \"Preferred delivery time:\", but its value is \
             still empty; this is a time field, which expects a value like 14:30."
        );
    }

    #[test]
    fn normalized_value_is_accepted() {
        let time = field(FieldKind::Input, "time", "14:30");
        assert_eq!(type_readback_warning(NAME, "14:30", true, &time), None);
        let number = field(FieldKind::Input, "number", "1000");
        assert_eq!(type_readback_warning(NAME, "1e3", true, &number), None);
        let email = field(FieldKind::Input, "email", "a@b.co");
        assert_eq!(type_readback_warning(NAME, " a@b.co ", true, &email), None);
    }

    #[test]
    fn empty_text_field_has_no_format_hint() {
        let warning =
            type_readback_warning(NAME, "hello", false, &field(FieldKind::Input, "text", ""))
                .unwrap();
        assert!(
            warning.ends_with("but its value is still empty."),
            "{warning}"
        );
    }

    #[test]
    fn matching_text_is_quiet() {
        let f = field(FieldKind::Input, "text", "hello");
        assert_eq!(type_readback_warning(NAME, "hello", true, &f), None);
        assert_eq!(type_readback_warning(NAME, "", true, &f), None);
    }

    #[test]
    fn append_only_needs_the_text_somewhere() {
        let f = field(FieldKind::Input, "search", "old hello");
        assert_eq!(type_readback_warning(NAME, "hello", false, &f), None);
        let warning = type_readback_warning(NAME, "hello", true, &f).unwrap();
        assert!(
            warning.contains("its value is now \"old hello\""),
            "{warning}"
        );
    }

    #[test]
    fn truncated_value_is_reported() {
        let f = field(FieldKind::Input, "tel", "12345");
        let warning = type_readback_warning(NAME, "1234567", false, &f).unwrap();
        assert!(warning.contains("its value is now \"12345\""), "{warning}");
    }

    #[test]
    fn password_value_is_never_echoed() {
        let f = field(FieldKind::Input, "password", "secr");
        let warning = type_readback_warning(NAME, "secret", true, &f).unwrap();
        assert!(!warning.contains("\"secr\""), "{warning}");
    }

    #[test]
    fn textarea_line_breaks_compare_as_newlines() {
        let f = field(FieldKind::TextArea, "", "a\nb");
        assert_eq!(type_readback_warning(NAME, "a\r\nb", true, &f), None);
    }

    #[test]
    fn editable_is_only_judged_when_empty() {
        let reshaped = field(FieldKind::Editable, "", "Hello world");
        assert_eq!(type_readback_warning(NAME, "hello", true, &reshaped), None);
        let empty = field(FieldKind::Editable, "", "");
        assert!(type_readback_warning(NAME, "hello", true, &empty).is_some());
    }

    #[test]
    fn long_values_are_cut_short() {
        let long = "x".repeat(200);
        let f = field(FieldKind::Input, "text", &long);
        let warning = type_readback_warning(NAME, "y", true, &f).unwrap();
        assert!(warning.len() < 200, "{warning}");
        assert!(warning.contains('…'));
    }

    #[test]
    fn from_parts_reads_kinds() {
        assert_eq!(
            FieldReadback::from_parts("input", "TIME", ""),
            Some(field(FieldKind::Input, "time", ""))
        );
        assert_eq!(FieldReadback::from_parts("", "", ""), None);
    }

    #[test]
    fn dialog_message_names_the_dialog_and_the_way_out() {
        assert_eq!(
            dialog_blocks_message("confirm", "ok?"),
            "A confirm dialog is open on this page (\"ok?\"), and the page can't be read \
             or used until it is answered. Call `dialog` to accept or dismiss it, then try again (in a \
             script: `await page.dialog(true)` now, or `page.once(\"dialog\", d => d.accept())` before the action)."
        );
        assert!(dialog_blocks_message("", "hi").starts_with("A dialog is open"));
        assert!(dialog_blocks_message("alert", "hi").starts_with("An alert dialog is open"));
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
    }
}
