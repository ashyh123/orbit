//! Turns a QuickJS error and its stack into a message that points at the
//! user's own script: line, column, the source line, and for "not a function"
//! the callee that was not one.
//!
//! The runtime evaluates `wrap(transform(code))` under [`SCRIPT_FILE`].
//! [`super::transform::transform_script`] keeps every line where it was, so a
//! wrapped line maps to a user line by subtracting the wrapper's header lines.
//! Columns can shift where the transform rewrote a statement's head
//! (`const x =` to `globalThis.x =`, a trailing expression to `return (...)`),
//! so they are found again by matching the rest of the line in the original.

/// File name the wrapped user script is evaluated under, so its stack frames
/// are told apart from the SDK's.
#[cfg(test)]
pub const SCRIPT_FILE: &str = "<script>";

/// Per-run file name so stack frames from an earlier run in a persistent
/// session cannot be misattributed to the current run's source lines.
pub fn script_file_for_gen(gen: u64) -> String {
    format!("<script#{gen}>")
}

/// The longest source line quoted back in an error.
#[cfg(test)]
const MAX_QUOTED: usize = 120;

/// A place in the user's script, 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub line: usize,
    pub column: usize,
}

/// Finds the innermost stack frame in `script_file` and returns its
/// `(line, column)` in the wrapped script. QuickJS frames read
/// `    at name (<script#1>:12:5)`.
pub(super) fn first_script_frame_in(stack: &str, script_file: &str) -> Option<(usize, usize)> {
    let marker = format!("{script_file}:");
    stack.lines().find_map(|frame| {
        let rest = &frame[frame.find(&marker)? + marker.len()..];
        let mut parts = rest.split(|c: char| !c.is_ascii_digit());
        let line = parts.next()?.parse().ok()?;
        let column = parts.next().and_then(|c| c.parse().ok()).unwrap_or(1);
        Some((line, column))
    })
}

#[cfg(test)]
fn first_script_frame(stack: &str) -> Option<(usize, usize)> {
    first_script_frame_in(stack, SCRIPT_FILE)
}

/// Maps a 1-based column on `transformed` to the same spot on `original` by
/// finding the longest run of the text from that column onward in the
/// original line.
fn map_column(transformed: &str, original: &str, column: usize) -> usize {
    if transformed == original {
        return column;
    }
    let rest: Vec<char> = transformed.chars().skip(column.saturating_sub(1)).collect();
    for len in (1..=rest.len().min(40)).rev() {
        let needle: String = rest[..len].iter().collect();
        if let Some(at) = original.find(&needle) {
            return original[..at].chars().count() + 1;
        }
    }
    column.min(original.chars().count().max(1))
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The dotted name that ends right before the `(` at `paren`, and the
/// 1-based column it starts at.
fn dotted_before(chars: &[char], paren: usize) -> Option<(String, usize)> {
    let mut end = paren;
    while end > 0 && chars[end - 1].is_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 {
        let c = chars[start - 1];
        let optional_dot = c == '?' && chars.get(start) == Some(&'.');
        if !(is_ident_char(c) || c == '.' || optional_dot) {
            break;
        }
        start -= 1;
    }
    // `a?.b` reads as `a.b`; a leading `.` (from `(x).y`) carries no name.
    let callee: String = chars[start..end].iter().collect();
    let callee = callee.replace("?.", ".");
    let trimmed = callee.trim_start_matches('.');
    let start = start + (callee.len() - trimmed.len());
    (!trimmed.is_empty() && !trimmed.ends_with('.')).then(|| (trimmed.to_string(), start + 1))
}

/// The call that failed with "not a function" at `column` on `line`, and the
/// column its callee starts at. QuickJS points either at the callee's last
/// name (`orbit.eval(1)`, on `eval`) or into the arguments
/// (`orbit.eval(n)`, on `n`), so this takes the name right before the call's
/// `(`: the one following the identifier at `column`, or else the nearest
/// unclosed `(` to its left.
pub(super) fn callee_at(line: &str, column: usize) -> Option<(String, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let at = column.checked_sub(1)?.min(chars.len());
    let mut end = at;
    while end < chars.len() && is_ident_char(chars[end]) {
        end += 1;
    }
    if end > at {
        let mut next = end;
        while next < chars.len() && chars[next].is_whitespace() {
            next += 1;
        }
        if chars.get(next) == Some(&'(') {
            return dotted_before(&chars, next);
        }
    }
    let mut depth = 0usize;
    for p in (0..at).rev() {
        match chars[p] {
            ')' => depth += 1,
            '(' if depth == 0 => return dotted_before(&chars, p),
            '(' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Where in `source` the error with `stack` happened, given the transformed
/// body that ran, its `script_file`, and how many lines the wrapper put before it.
pub fn place_in_source_for(
    script_file: &str,
    stack: &str,
    body: &str,
    source: &str,
    header_lines: usize,
) -> Option<Place> {
    let (wrapped_line, wrapped_column) = first_script_frame_in(stack, script_file)?;
    let line = wrapped_line.checked_sub(header_lines)?;
    let original = source.lines().nth(line.checked_sub(1)?)?;
    let transformed = body.lines().nth(line - 1).unwrap_or(original);
    Some(Place {
        line,
        column: map_column(transformed, original, wrapped_column),
    })
}

/// The message an agent sees for an error thrown by its script: the engine's
/// message, the callee for a bare "not a function", and where it happened.
#[cfg(test)]
pub fn describe_in(
    script_file: &str,
    message: &str,
    stack: &str,
    body: &str,
    source: &str,
    header_lines: usize,
) -> String {
    let Some(place) = place_in_source_for(script_file, stack, body, source, header_lines) else {
        return message.to_string();
    };
    let line = source.lines().nth(place.line - 1).unwrap_or_default();
    let mut message = message.to_string();
    let mut place = place;
    if message == "not a function" {
        if let Some((callee, column)) = callee_at(line, place.column) {
            message = format!("{callee} is not a function");
            place.column = column;
        }
    }
    let quoted = line.trim();
    let quoted = if quoted.chars().count() > MAX_QUOTED {
        let cut: String = quoted.chars().take(MAX_QUOTED).collect();
        format!("{cut}…")
    } else {
        quoted.to_string()
    };
    format!(
        "{message} (script line {}:{}: {quoted})",
        place.line, place.column
    )
}

#[cfg(test)]
pub fn describe(
    message: &str,
    stack: &str,
    body: &str,
    source: &str,
    header_lines: usize,
) -> String {
    describe_in(SCRIPT_FILE, message, stack, body, source, header_lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_innermost_script_frame() {
        let stack = "    at OrbitError (eval_script:3:9)\n    at f (<script>:6:37)\n    at <anonymous> (<script>:7:9)\n";
        assert_eq!(first_script_frame(stack), Some((6, 37)));
        assert_eq!(first_script_frame("    at x (eval_script:1:1)\n"), None);
        assert_eq!(first_script_frame("    at <script>:9\n"), Some((9, 1)));
    }

    #[test]
    fn maps_columns_past_rewritten_statement_heads() {
        assert_eq!(map_column("return (o.x.y(1));", "o.x.y(1)", 13), 5);
        assert_eq!(
            map_column("return (await orbit.eval(1));", "await orbit.eval(1)", 21),
            13
        );
        assert_eq!(map_column("same", "same", 3), 3);
    }

    #[test]
    fn finds_the_callee() {
        let callee = |line: &str, column| callee_at(line, column).map(|(name, _)| name);
        assert_eq!(
            callee("await orbit.eval(1)", 13).as_deref(),
            Some("orbit.eval")
        );
        assert_eq!(
            callee_at("await orbit.eval(n)", 18),
            Some(("orbit.eval".into(), 7))
        );
        assert_eq!(callee("o?.x.y(1)", 6).as_deref(), Some("o.x.y"));
        assert_eq!(callee("  foo()", 3).as_deref(), Some("foo"));
        assert_eq!(callee("a.b(c(d), e)", 11).as_deref(), Some("a.b"));
        assert_eq!(callee("(a)()", 4), None);
    }

    #[test]
    fn describes_errors_at_the_users_line() {
        let source = "const page = 1;\nawait orbit.eval(1)";
        let body = "globalThis.page = 1;\nreturn (await orbit.eval(1));";
        let stack = "    at <anonymous> (<script>:6:21)\n    at <eval> (<script>:7:1)\n";
        assert_eq!(
            describe("not a function", stack, body, source, 4),
            "orbit.eval is not a function (script line 2:7: await orbit.eval(1))"
        );
        // Without a frame in the script the message is left alone.
        assert_eq!(
            describe("boom", "    at x (eval_script:1:1)\n", body, source, 4),
            "boom"
        );
        // Lines outside this script (a function from an earlier run) are skipped.
        assert_eq!(
            describe("boom", "    at f (<script>:40:1)\n", body, source, 4),
            "boom"
        );
    }

    #[test]
    fn skips_earlier_session_gen_frames_even_when_line_numbers_overlap() {
        let run2_source = "const a = 1;\nbad()";
        let run2_body = "globalThis.a = 1;\nreturn (bad());";
        let stack = "    at bad (<script#1>:5:3)\n    at <anonymous> (<script#2>:6:1)\n";
        assert_eq!(
            describe_in(
                &script_file_for_gen(2),
                "missing is not defined",
                stack,
                run2_body,
                run2_source,
                4,
            ),
            "missing is not defined (script line 2:1: bad())"
        );
    }
}
