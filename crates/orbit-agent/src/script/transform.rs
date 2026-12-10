//! Top-level JavaScript statement transformer for persistent QuickJS-NG sessions.
//!
//! Because user scripts execute inside an `async` IIFE, top-level `const`/`let`/`var`
//! and `function`/`async function` declarations would otherwise be scoped to that
//! invocation and lost between calls in a persistent session. This module:
//!
//! 1. Lexes JS strings, template literals (including nested `${...}`), comments,
//!    regex literals, and bracket/brace/paren nesting depth accurately.
//! 2. Splits top-level statements at depth 0 (`;` and ASI newlines).
//! 3. Hoists top-level `const`/`let`/`var` and `function`/`async function`
//!    bindings onto `globalThis`.
//! 4. If the script contains no top-level `return` and its last non-empty
//!    statement is an expression, rewrites that statement to `return (<stmt>);`
//!    so bare expressions return their value automatically.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Whitespace,
    Comment,
    String,
    Template,
    Regex,
    Ident,
    Number,
    Punct,
}

#[derive(Debug, Clone, Copy)]
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
    /// Nesting depth BEFORE this token is processed for open/close adjustment:
    /// specifically, the depth at which this token lives (opening delimiters and
    /// their matching closing delimiters both live at the outer depth).
    depth: usize,
    has_newline: bool,
}

impl Token {
    fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }

    fn is_trivia(&self) -> bool {
        matches!(self.kind, TokenKind::Whitespace | TokenKind::Comment)
    }
}

/// Transforms a user JS script so top-level bindings persist on `globalThis`
/// and a trailing expression automatically becomes a `return (<expr>);`.
pub fn transform_script(source: &str) -> String {
    let tokens = tokenize(source);
    if !tokens.iter().any(|t| !t.is_trivia()) {
        return source.to_string();
    }

    let statements = split_statements(source, &tokens);
    if statements.is_empty() {
        return source.to_string();
    }

    let has_top_level_return = statements
        .iter()
        .any(|stmt| stmt_has_top_level_return(source, &tokens[stmt.start..stmt.end]));

    let last_non_empty_idx = statements
        .iter()
        .rposition(|stmt| has_significant_tokens(source, &tokens[stmt.start..stmt.end]));

    let mut out = String::with_capacity(source.len() + 64);

    for (idx, stmt) in statements.iter().enumerate() {
        let slice = &tokens[stmt.start..stmt.end];
        let is_last = Some(idx) == last_non_empty_idx;
        let auto_return = !has_top_level_return && is_last && is_expression_stmt(source, slice);
        rewrite_statement(source, slice, auto_return, &mut out);
    }

    out
}

#[derive(Debug, Clone, Copy)]
struct StmtSpan {
    /// Start index in `tokens` (inclusive).
    start: usize,
    /// End index in `tokens` (exclusive).
    end: usize,
}

/// Tracks open braces so template `${...}` expressions resume template scanning
/// when their matching `}` is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    Normal,
    TemplateExpr,
}

fn tokenize(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens: Vec<Token> = Vec::new();
    let mut depth: usize = 0;
    let mut brace_stack: Vec<BraceKind> = Vec::new();

    // Track last non-trivia token for regex-vs-division disambiguation.
    let mut last_sig: Option<(TokenKind, usize, usize)> = None;
    let push_tok = |tokens: &mut Vec<Token>, kind, start, end, d, has_newline| {
        tokens.push(Token {
            kind,
            start,
            end,
            depth: d,
            has_newline,
        });
    };

    while i < len {
        let b = bytes[i];

        // Whitespace
        if b.is_ascii_whitespace() {
            let start = i;
            let mut has_newline = false;
            while i < len && bytes[i].is_ascii_whitespace() {
                if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    has_newline = true;
                }
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Whitespace,
                start,
                end: i,
                depth,
                has_newline,
            });
            continue;
        }

        // Line comment `//...`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Comment,
                start,
                end: i,
                depth,
                has_newline: false,
            });
            continue;
        }

        // Block comment `/*...*/`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            let mut has_newline = false;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    has_newline = true;
                }
                i += 1;
            }
            i = (i + 2).min(len);
            push_tok(
                &mut tokens,
                TokenKind::Comment,
                start,
                i,
                depth,
                has_newline,
            );
            continue;
        }

        // String literal `'...'` or `"..."`
        if b == b'\'' || b == b'"' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                let c = bytes[i];
                if c == b'\\' {
                    i = (i + 2).min(len);
                } else if c == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            push_tok(&mut tokens, TokenKind::String, start, i, depth, false);
            last_sig = Some((TokenKind::String, start, i));
            continue;
        }

        // Template literal start `` `... ``
        if b == b'`' {
            let start = i;
            i += 1;
            let (end, opened_expr) = scan_template_chunk(bytes, i);
            i = end;
            let tok_depth = depth;
            if opened_expr {
                depth += 1;
                brace_stack.push(BraceKind::TemplateExpr);
            }
            push_tok(&mut tokens, TokenKind::Template, start, i, tok_depth, false);
            last_sig = if opened_expr {
                Some((TokenKind::Punct, i.saturating_sub(1), i))
            } else {
                Some((TokenKind::Template, start, i))
            };
            continue;
        }

        // Closing `}` that may resume a template literal
        if b == b'}' {
            if brace_stack.last() == Some(&BraceKind::TemplateExpr) {
                brace_stack.pop();
                depth = depth.saturating_sub(1);
                let start = i;
                i += 1;
                let (end, opened_expr) = scan_template_chunk(bytes, i);
                i = end;
                let tok_depth = depth;
                if opened_expr {
                    depth += 1;
                    brace_stack.push(BraceKind::TemplateExpr);
                }
                push_tok(&mut tokens, TokenKind::Template, start, i, tok_depth, false);
                last_sig = if opened_expr {
                    Some((TokenKind::Punct, i.saturating_sub(1), i))
                } else {
                    Some((TokenKind::Template, start, i))
                };
                continue;
            } else {
                if brace_stack.last() == Some(&BraceKind::Normal) {
                    brace_stack.pop();
                }
                depth = depth.saturating_sub(1);
                let start = i;
                i += 1;
                push_tok(&mut tokens, TokenKind::Punct, start, i, depth, false);
                last_sig = Some((TokenKind::Punct, start, i));
                continue;
            }
        }

        // Opening delimiters
        if b == b'{' || b == b'(' || b == b'[' {
            let start = i;
            i += 1;
            let tok_depth = depth;
            depth += 1;
            if b == b'{' {
                brace_stack.push(BraceKind::Normal);
            }
            push_tok(&mut tokens, TokenKind::Punct, start, i, tok_depth, false);
            last_sig = Some((TokenKind::Punct, start, i));
            continue;
        }

        // Closing `)` or `]`
        if b == b')' || b == b']' {
            depth = depth.saturating_sub(1);
            let start = i;
            i += 1;
            push_tok(&mut tokens, TokenKind::Punct, start, i, depth, false);
            last_sig = Some((TokenKind::Punct, start, i));
            continue;
        }

        // Regex literal vs division `/`
        if b == b'/' && can_start_regex(src, last_sig) {
            let start = i;
            i += 1;
            let mut in_class = false;
            while i < len {
                let c = bytes[i];
                if c == b'\\' {
                    i = (i + 2).min(len);
                } else if c == b'[' {
                    in_class = true;
                    i += 1;
                } else if c == b']' {
                    in_class = false;
                    i += 1;
                } else if c == b'/' && !in_class {
                    i += 1;
                    while i < len && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                } else if c == b'\n' || c == b'\r' {
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(Token {
                kind: TokenKind::Regex,
                start,
                end: i,
                depth,
                has_newline: false,
            });
            last_sig = Some((TokenKind::Regex, start, i));
            continue;
        }

        // Identifier or keyword (ASCII or UTF-8 non-ASCII identifier char)
        if is_ident_start(src, i) {
            let start = i;
            i = advance_ident(src, i);
            tokens.push(Token {
                kind: TokenKind::Ident,
                start,
                end: i,
                depth,
                has_newline: false,
            });
            last_sig = Some((TokenKind::Ident, start, i));
            continue;
        }

        // Number literal
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            i = scan_number(bytes, i);
            tokens.push(Token {
                kind: TokenKind::Number,
                start,
                end: i,
                depth,
                has_newline: false,
            });
            last_sig = Some((TokenKind::Number, start, i));
            continue;
        }

        // Multi-character punctuation / operators
        let start = i;
        let step = punct_len(src, i);
        i += step;
        tokens.push(Token {
            kind: TokenKind::Punct,
            start,
            end: i,
            depth,
            has_newline: false,
        });
        last_sig = Some((TokenKind::Punct, start, i));
    }

    tokens
}

/// Scans template body after `` ` `` or `}` until closing `` ` `` or `${`.
/// Returns `(new_index, opened_interpolation)`.
fn scan_template_chunk(bytes: &[u8], mut i: usize) -> (usize, bool) {
    let len = bytes.len();
    while i < len {
        let c = bytes[i];
        if c == b'\\' {
            i = (i + 2).min(len);
        } else if c == b'`' {
            return (i + 1, false);
        } else if c == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
            return (i + 2, true);
        } else {
            i += 1;
        }
    }
    (len, false)
}

fn can_start_regex(src: &str, last_sig: Option<(TokenKind, usize, usize)>) -> bool {
    let Some((kind, start, end)) = last_sig else {
        return true;
    };
    let text = &src[start..end];
    match kind {
        TokenKind::Number | TokenKind::String | TokenKind::Template | TokenKind::Regex => false,
        TokenKind::Ident => matches!(
            text,
            "return"
                | "typeof"
                | "void"
                | "delete"
                | "in"
                | "of"
                | "instanceof"
                | "new"
                | "case"
                | "throw"
                | "yield"
                | "await"
                | "else"
                | "do"
        ),
        TokenKind::Punct => !matches!(text, ")" | "]" | "++" | "--"),
        TokenKind::Whitespace | TokenKind::Comment => true,
    }
}

fn is_ident_start(src: &str, i: usize) -> bool {
    let b = src.as_bytes()[i];
    if b < 0x80 {
        b.is_ascii_alphabetic() || b == b'_' || b == b'$'
    } else {
        src[i..].chars().next().is_some_and(char::is_alphanumeric)
    }
}

fn advance_ident(src: &str, start: usize) -> usize {
    let mut i = start;
    for ch in src[start..].chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '$' {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    if i == start {
        start + src[start..].chars().next().map_or(0, char::len_utf8)
    } else {
        i
    }
}

fn scan_number(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    if bytes[i] == b'0'
        && i + 1 < len
        && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        i += 2;
        while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
        if i < len && bytes[i] == b'n' {
            i += 1;
        }
        return i;
    }
    while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i < len && bytes[i] == b'.' {
        i += 1;
        while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < len && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < len && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < len && bytes[i] == b'n' {
        i += 1;
    }
    i
}

fn punct_len(src: &str, i: usize) -> usize {
    let bytes = src.as_bytes();
    if bytes[i] >= 0x80 {
        return src[i..].chars().next().map_or(1, char::len_utf8);
    }
    let rem = &bytes[i..];
    if rem.len() >= 4 && rem.starts_with(b">>>=") {
        return 4;
    }
    if rem.len() >= 3 {
        let s3 = &rem[..3];
        if matches!(
            s3,
            b"===" | b"!==" | b"..." | b">>>" | b"<<=" | b">>=" | b"**=" | b"&&=" | b"||=" | b"??="
        ) {
            return 3;
        }
    }
    if rem.len() >= 2 {
        let s2 = &rem[..2];
        if matches!(
            s2,
            b"=>"
                | b"=="
                | b"!="
                | b"<="
                | b">="
                | b"&&"
                | b"||"
                | b"??"
                | b"?."
                | b"++"
                | b"--"
                | b"**"
                | b"<<"
                | b">>"
                | b"+="
                | b"-="
                | b"*="
                | b"/="
                | b"%="
                | b"&="
                | b"|="
                | b"^="
        ) {
            return 2;
        }
    }
    1
}

fn next_significant(tokens: &[Token], from: usize) -> Option<usize> {
    (from..tokens.len()).find(|&idx| !tokens[idx].is_trivia())
}

fn split_statements(src: &str, tokens: &[Token]) -> Vec<StmtSpan> {
    let mut statements = Vec::new();
    let mut stmt_start = 0usize;
    let mut first_sig: Option<usize> = None;
    let mut last_sig: Option<usize> = None;

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i];

        if !tok.is_trivia() {
            if first_sig.is_none() {
                first_sig = Some(i);
            }
            last_sig = Some(i);

            // Explicit semicolon at depth 0 ends the statement.
            if tok.depth == 0 && tok.kind == TokenKind::Punct && tok.text(src) == ";" {
                statements.push(StmtSpan {
                    start: stmt_start,
                    end: i + 1,
                });
                stmt_start = i + 1;
                first_sig = None;
                last_sig = None;
                i += 1;
                continue;
            }

            // Closing `}` at depth 0 for block/compound statements can end the
            // statement immediately even without a newline or semicolon.
            if tok.depth == 0 && tok.kind == TokenKind::Punct && tok.text(src) == "}" {
                if let Some(fs) = first_sig {
                    let first_text = tokens[fs].text(src);
                    let is_block_stmt = is_block_leading_keyword(src, tokens, fs);
                    if is_block_stmt {
                        let next_sig = next_significant(tokens, i + 1);
                        let continues = next_sig.is_some_and(|ni| {
                            let nt = tokens[ni].text(src);
                            matches!(nt, "else" | "catch" | "finally" | ";")
                                || (first_text == "do" && nt == "while")
                        });
                        if !continues {
                            statements.push(StmtSpan {
                                start: stmt_start,
                                end: i + 1,
                            });
                            stmt_start = i + 1;
                            first_sig = None;
                            last_sig = None;
                            i += 1;
                            continue;
                        }
                    }
                }
            }

            i += 1;
            continue;
        }

        // Trivia with newline at depth 0: check ASI statement boundary.
        if tok.depth == 0 && tok.has_newline {
            if let (Some(fs), Some(ls)) = (first_sig, last_sig) {
                if should_split_on_newline(src, tokens, fs, ls, i) {
                    statements.push(StmtSpan {
                        start: stmt_start,
                        end: i,
                    });
                    stmt_start = i;
                    first_sig = None;
                    last_sig = None;
                }
            }
        }

        i += 1;
    }

    if stmt_start < tokens.len() {
        statements.push(StmtSpan {
            start: stmt_start,
            end: tokens.len(),
        });
    }

    statements
}

fn is_block_leading_keyword(src: &str, tokens: &[Token], first_sig: usize) -> bool {
    let t = tokens[first_sig].text(src);
    if matches!(
        t,
        "if" | "for" | "while" | "do" | "switch" | "try" | "function" | "class" | "{"
    ) {
        return true;
    }
    if t == "async" {
        if let Some(next) = next_significant(tokens, first_sig + 1) {
            return tokens[next].text(src) == "function";
        }
    }
    false
}

fn should_split_on_newline(
    src: &str,
    tokens: &[Token],
    first_sig: usize,
    last_sig: usize,
    newline_idx: usize,
) -> bool {
    let prev = tokens[last_sig];
    let prev_text = prev.text(src);

    const CONT_PUNCT: &[&str] = &[
        "=", "+=", "-=", "*=", "/=", "%=", "**=", "&=", "|=", "^=", "<<=", ">>=", ">>>=", "&&=",
        "||=", "??=", "+", "-", "*", "/", "%", "**", "&", "|", "^", "<<", ">>", ">>>", "&&", "||",
        "??", "==", "!=", "===", "!==", "<", ">", "<=", ">=", "?", ":", ",", ".", "?.", "=>", "!",
        "~", "...", "(", "[", "{",
    ];
    const CONT_IDENT: &[&str] = &[
        "const",
        "let",
        "var",
        "new",
        "typeof",
        "void",
        "delete",
        "in",
        "of",
        "instanceof",
        "case",
        "else",
        "do",
        "try",
        "catch",
        "finally",
        "class",
        "extends",
        "function",
        "async",
        "await",
    ];

    // Previous token clearly expects continuation.
    if (prev.kind == TokenKind::Punct && CONT_PUNCT.contains(&prev_text))
        || (prev.kind == TokenKind::Ident && CONT_IDENT.contains(&prev_text))
    {
        return false;
    }

    // `if (cond)\n  body` / `for (...)\n  body` / `while (...)\n  body`
    let first_text = tokens[first_sig].text(src);
    if matches!(first_text, "if" | "for" | "while" | "with")
        && prev.kind == TokenKind::Punct
        && prev_text == ")"
    {
        // Check if this `)` is the closing paren of the header (no body tokens after it yet).
        if let Some(after_kw) = next_significant(tokens, first_sig + 1) {
            if tokens[after_kw].text(src) == "(" {
                // Find the matching `)` at depth 0.
                let mut header_close = None;
                for (idx, tok) in tokens.iter().enumerate().skip(after_kw + 1) {
                    if tok.depth == 0 && tok.text(src) == ")" {
                        header_close = Some(idx);
                        break;
                    }
                }
                if header_close == Some(last_sig) {
                    return false;
                }
            }
        }
    }

    let Some(next_idx) = next_significant(tokens, newline_idx + 1) else {
        return false;
    };
    let next = tokens[next_idx];
    let next_text = next.text(src);

    // Next token continues the current statement.
    if next.kind == TokenKind::Ident {
        if matches!(
            next_text,
            "else" | "catch" | "finally" | "extends" | "instanceof" | "in"
        ) {
            return false;
        }
        if first_text == "do" && next_text == "while" {
            return false;
        }
    }

    if next.kind == TokenKind::Punct
        && matches!(
            next_text,
            "." | "?."
                | "?"
                | ":"
                | ","
                | ";"
                | "&&"
                | "||"
                | "??"
                | "=="
                | "!="
                | "==="
                | "!=="
                | "<"
                | ">"
                | "<="
                | ">="
                | "*"
                | "/"
                | "%"
                | "**"
                | "&"
                | "|"
                | "^"
                | "<<"
                | ">>"
                | ">>>"
                | "="
                | "+="
                | "-="
                | "*="
                | "/="
                | "%="
                | "**="
                | "&="
                | "|="
                | "^="
                | "<<="
                | ">>="
                | ">>>="
                | "&&="
                | "||="
                | "??="
                | ")"
                | "]"
                | "}"
        )
    {
        return false;
    }

    true
}

fn has_significant_tokens(src: &str, slice: &[Token]) -> bool {
    slice
        .iter()
        .any(|t| !t.is_trivia() && !(t.kind == TokenKind::Punct && t.text(src) == ";"))
}

fn stmt_has_top_level_return(src: &str, slice: &[Token]) -> bool {
    slice
        .iter()
        .any(|t| t.depth == 0 && t.kind == TokenKind::Ident && t.text(src) == "return")
}

fn is_expression_stmt(src: &str, slice: &[Token]) -> bool {
    let sigs: Vec<&Token> = slice.iter().filter(|t| !t.is_trivia()).collect();
    let Some(first) = sigs.first() else {
        return false;
    };
    let text = first.text(src);
    if matches!(
        text,
        "if" | "for"
            | "while"
            | "do"
            | "switch"
            | "try"
            | "throw"
            | "class"
            | "break"
            | "continue"
            | "function"
            | "const"
            | "let"
            | "var"
            | "{"
            | "debugger"
            | "return"
            | "import"
            | "export"
            | ";"
    ) {
        return false;
    }
    if text == "async" {
        if let Some(second) = sigs.get(1) {
            if second.text(src) == "function" {
                return false;
            }
        }
    }
    // Labeled statement: `label: stmt`
    if first.kind == TokenKind::Ident {
        if let Some(second) = sigs.get(1) {
            if second.kind == TokenKind::Punct && second.text(src) == ":" {
                return false;
            }
        }
    }
    true
}

fn rewrite_statement(src: &str, slice: &[Token], auto_return: bool, out: &mut String) {
    let Some(first_sig_rel) = slice.iter().position(|t| !t.is_trivia()) else {
        // Pure trivia/comments: emit verbatim.
        if let (Some(first), Some(last)) = (slice.first(), slice.last()) {
            out.push_str(&src[first.start..last.end]);
        }
        return;
    };
    let last_sig_rel = slice.iter().rposition(|t| !t.is_trivia()).unwrap();

    let lead_start = slice[0].start;
    let core_start = slice[first_sig_rel].start;
    let core_end = slice[last_sig_rel].end;
    let trail_end = slice[slice.len() - 1].end;

    // Emit leading trivia verbatim.
    out.push_str(&src[lead_start..core_start]);

    let core_tokens = &slice[first_sig_rel..=last_sig_rel];
    let first_text = core_tokens[0].text(src);
    let core_out_start = out.len();

    if auto_return {
        let has_semi = core_tokens
            .last()
            .is_some_and(|t| t.kind == TokenKind::Punct && t.text(src) == ";");
        let expr_tokens = if has_semi {
            &core_tokens[..core_tokens.len() - 1]
        } else {
            core_tokens
        };
        let ends_with_line_comment = expr_tokens
            .iter()
            .rev()
            .find(|t| t.kind != TokenKind::Whitespace)
            .is_some_and(|t| t.kind == TokenKind::Comment && t.text(src).starts_with("//"));
        let core_str = src[core_start..core_end].trim_end();
        let stripped = core_str.strip_suffix(';').unwrap_or(core_str).trim_end();
        out.push_str("return (");
        out.push_str(stripped);
        if ends_with_line_comment {
            out.push('\n');
        }
        out.push_str(");");
    } else if matches!(first_text, "const" | "let" | "var") {
        rewrite_var_decl(src, core_tokens, out);
    } else if first_text == "function" {
        rewrite_fn_decl(src, core_tokens, false, out);
    } else if first_text == "async"
        && next_significant(core_tokens, 1)
            .is_some_and(|idx| core_tokens[idx].text(src) == "function")
    {
        rewrite_fn_decl(src, core_tokens, true, out);
    } else {
        out.push_str(&src[core_start..core_end]);
    }

    // Keep every line where it was, so an error's line number in the
    // transformed script is its line in the script the model wrote: a
    // rewrite that dropped line breaks (`const x =\n  1, y = 2`) gets them
    // back at its end.
    let lines_in = src[core_start..core_end].matches('\n').count();
    let lines_out = out[core_out_start..].matches('\n').count();
    for _ in lines_out..lines_in {
        out.push('\n');
    }

    // Emit trailing trivia verbatim.
    out.push_str(&src[core_end..trail_end]);
}

fn rewrite_fn_decl(src: &str, core_tokens: &[Token], is_async: bool, out: &mut String) {
    let full = &src[core_tokens[0].start..core_tokens[core_tokens.len() - 1].end];
    let fn_kw_idx = if is_async {
        next_significant(core_tokens, 1).unwrap()
    } else {
        0
    };
    // Skip optional `*` for generator functions.
    let mut name_idx = next_significant(core_tokens, fn_kw_idx + 1);
    if let Some(idx) = name_idx {
        if core_tokens[idx].kind == TokenKind::Punct && core_tokens[idx].text(src) == "*" {
            name_idx = next_significant(core_tokens, idx + 1);
        }
    }
    if let Some(idx) = name_idx {
        if core_tokens[idx].kind == TokenKind::Ident {
            let name = core_tokens[idx].text(src);
            out.push_str(full);
            out.push_str(" globalThis.");
            out.push_str(name);
            out.push_str(" = ");
            out.push_str(name);
            out.push(';');
            return;
        }
    }
    out.push_str(full);
}

fn rewrite_var_decl(src: &str, core_tokens: &[Token], out: &mut String) {
    let full_start = core_tokens[0].start;
    let full_end = core_tokens[core_tokens.len() - 1].end;
    let has_semi = core_tokens
        .last()
        .is_some_and(|t| t.kind == TokenKind::Punct && t.text(src) == ";");
    let body_end_idx = if has_semi {
        core_tokens.len() - 1
    } else {
        core_tokens.len()
    };

    // Tokens after `const`/`let`/`var` (excluding trailing `;`).
    let rest = &core_tokens[1..body_end_idx];

    // Split declarators at depth 0 on `,`.
    let mut declarators: Vec<&[Token]> = Vec::new();
    let mut start = 0usize;
    for (idx, tok) in rest.iter().enumerate() {
        if tok.depth == 0 && tok.kind == TokenKind::Punct && tok.text(src) == "," {
            declarators.push(&rest[start..idx]);
            start = idx + 1;
        }
    }
    if start < rest.len() {
        declarators.push(&rest[start..]);
    }

    // Check if every declarator is a simple identifier binding (`x = expr` or `x`).
    let mut simple_rewrites: Vec<String> = Vec::new();
    let mut all_simple = !declarators.is_empty();

    for decl in &declarators {
        let Some(first) = decl.iter().position(|t| !t.is_trivia()) else {
            all_simple = false;
            break;
        };
        let last = decl.iter().rposition(|t| !t.is_trivia()).unwrap();
        let d = &decl[first..=last];
        if d[0].kind != TokenKind::Ident {
            all_simple = false;
            break;
        }
        let name = d[0].text(src);
        let eq_pos = d[1..]
            .iter()
            .position(|t| t.depth == 0 && t.kind == TokenKind::Punct && t.text(src) == "=");
        // Keep every line break the declarator spanned, so the rewritten
        // script reports errors on the same lines as the user's.
        let decl_start = decl[0].start;
        let decl_end = decl[decl.len() - 1].end;
        if let Some(eq_rel) = eq_pos {
            let eq_idx = eq_rel + 1;
            let rhs_start = d.get(eq_idx + 1).map(|t| t.start).unwrap_or(d[eq_idx].end);
            let rhs_end = d[d.len() - 1].end;
            let rhs = src[rhs_start..rhs_end].trim();
            let rhs_at = rhs_end - src[rhs_start..rhs_end].trim_start().len();
            let before = newlines(&src[decl_start..rhs_at]);
            let after = newlines(&src[rhs_end..decl_end]);
            simple_rewrites.push(format!("globalThis.{name} = {before}{rhs}{after}"));
        } else if d.len() == 1 {
            let breaks = newlines(&src[decl_start..decl_end]);
            simple_rewrites.push(format!("globalThis.{name} = undefined{breaks}"));
        } else {
            all_simple = false;
            break;
        }
    }

    if all_simple {
        out.push_str(&simple_rewrites.join("; "));
        if has_semi {
            out.push(';');
        }
        return;
    }

    // Destructuring or complex declarator list: keep original declaration and
    // copy each bound identifier to `globalThis`.
    let mut bindings = Vec::new();
    for decl in &declarators {
        let eq_pos = decl
            .iter()
            .position(|t| t.depth == 0 && t.kind == TokenKind::Punct && t.text(src) == "=");
        let pattern = match eq_pos {
            Some(pos) => &decl[..pos],
            None => *decl,
        };
        extract_pattern_bindings(src, pattern, &mut bindings);
    }

    let original = src[full_start..full_end].trim_end();
    out.push_str(original);
    if !original.ends_with(';') {
        out.push(';');
    }
    for name in bindings {
        out.push_str(" globalThis.");
        out.push_str(&name);
        out.push_str(" = ");
        out.push_str(&name);
        out.push(';');
    }
}

/// As many line breaks as `text` has.
fn newlines(text: &str) -> String {
    "\n".repeat(text.matches('\n').count())
}

/// Extracts all bound variable identifiers from a JS binding pattern
/// (`x`, `{ a, b: c = 1, [k]: v, ...rest }`, `[a, [b, c = 2], ...rest]`).
fn extract_pattern_bindings(src: &str, pattern: &[Token], out: &mut Vec<String>) {
    let sigs: Vec<&Token> = pattern.iter().filter(|t| !t.is_trivia()).collect();
    extract_sig_pattern(src, &sigs, out);
}

fn split_sig_items<'a>(src: &str, sigs: &[&'a Token], base_depth: usize) -> Vec<Vec<&'a Token>> {
    let mut items = Vec::new();
    let mut cur = Vec::new();
    for &tok in sigs {
        if tok.depth == base_depth && tok.kind == TokenKind::Punct && tok.text(src) == "," {
            if !cur.is_empty() {
                items.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(tok);
        }
    }
    if !cur.is_empty() {
        items.push(cur);
    }
    items
}

fn try_extract_rest(src: &str, item: &[&Token], out: &mut Vec<String>) -> bool {
    if item[0].kind == TokenKind::Punct && item[0].text(src) == "..." {
        if let Some(ident) = item.get(1).filter(|t| t.kind == TokenKind::Ident) {
            out.push(ident.text(src).to_string());
        }
        return true;
    }
    false
}

fn extract_object_prop_binding(
    src: &str,
    item: Vec<&Token>,
    base_depth: usize,
    out: &mut Vec<String>,
) {
    if item.is_empty() || try_extract_rest(src, &item, out) {
        return;
    }
    let first_colon_or_eq = item.iter().position(|t| {
        t.depth == base_depth && t.kind == TokenKind::Punct && matches!(t.text(src), ":" | "=")
    });
    if let Some(colon_idx) = first_colon_or_eq.filter(|&idx| item[idx].text(src) == ":") {
        extract_sig_pattern(src, &item[colon_idx + 1..], out);
        return;
    }
    if item[0].kind == TokenKind::Ident {
        out.push(item[0].text(src).to_string());
    }
}

fn extract_array_elem_binding(
    src: &str,
    item: Vec<&Token>,
    _base_depth: usize,
    out: &mut Vec<String>,
) {
    if item.is_empty() || try_extract_rest(src, &item, out) {
        return;
    }
    extract_sig_pattern(src, &item, out);
}

fn extract_sig_pattern(src: &str, sigs: &[&Token], out: &mut Vec<String>) {
    if sigs.is_empty() {
        return;
    }
    let base_depth = sigs[0].depth;
    // Strip `= default` at `base_depth`.
    let pat = match sigs
        .iter()
        .position(|t| t.depth == base_depth && t.kind == TokenKind::Punct && t.text(src) == "=")
    {
        Some(pos) => &sigs[..pos],
        None => sigs,
    };
    if pat.is_empty() {
        return;
    }
    let first = pat[0].text(src);
    if first == "{" && pat.last().is_some_and(|t| t.text(src) == "}") {
        let inner = &pat[1..pat.len() - 1];
        let inner_depth = pat[0].depth + 1;
        for item in split_sig_items(src, inner, inner_depth) {
            extract_object_prop_binding(src, item, inner_depth, out);
        }
    } else if first == "[" && pat.last().is_some_and(|t| t.text(src) == "]") {
        let inner = &pat[1..pat.len() - 1];
        let inner_depth = pat[0].depth + 1;
        for item in split_sig_items(src, inner, inner_depth) {
            extract_array_elem_binding(src, item, inner_depth, out);
        }
    } else if pat[0].kind == TokenKind::Ident {
        out.push(pat[0].text(src).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_expression_auto_returns() {
        assert_eq!(transform_script("1 + 2"), "return (1 + 2);");
        assert_eq!(transform_script("x + 5;"), "return (x + 5);");
        assert_eq!(
            transform_script("await p.snapshot()"),
            "return (await p.snapshot());"
        );
    }

    #[test]
    fn hoists_const_let_var_and_returns_last_expr() {
        assert_eq!(
            transform_script("const x = 10;\nx + 5"),
            "globalThis.x = 10;\nreturn (x + 5);"
        );
        assert_eq!(
            transform_script("let a = 1; var b = 2; a + b"),
            "globalThis.a = 1; globalThis.b = 2; return (a + b);"
        );
        assert_eq!(transform_script("const x = 10;"), "globalThis.x = 10;");
        assert_eq!(transform_script("let x;"), "globalThis.x = undefined;");
    }

    #[test]
    fn hoists_destructuring_object_and_array() {
        assert_eq!(
            transform_script("const { a, b: c } = obj;"),
            "const { a, b: c } = obj; globalThis.a = a; globalThis.c = c;"
        );
        assert_eq!(
            transform_script("const [a, b] = arr;"),
            "const [a, b] = arr; globalThis.a = a; globalThis.b = b;"
        );
        assert_eq!(
            transform_script("const { a = 1, b: { c, d: e = 2 }, ...rest } = obj"),
            "const { a = 1, b: { c, d: e = 2 }, ...rest } = obj; globalThis.a = a; globalThis.c = c; globalThis.e = e; globalThis.rest = rest;"
        );
        assert_eq!(
            transform_script("const [first, , [nested = 3], ...tail] = list;"),
            "const [first, , [nested = 3], ...tail] = list; globalThis.first = first; globalThis.nested = nested; globalThis.tail = tail;"
        );
    }

    #[test]
    fn hoists_function_and_async_function() {
        assert_eq!(
            transform_script("function add(a, b) { return a + b; }"),
            "function add(a, b) { return a + b; } globalThis.add = add;"
        );
        assert_eq!(
            transform_script(
                "async function fetchTitle(p) { return await p.eval(() => document.title); }"
            ),
            "async function fetchTitle(p) { return await p.eval(() => document.title); } globalThis.fetchTitle = fetchTitle;"
        );
        assert_eq!(
            transform_script("function add(a, b) { return a + b; }\nadd(2, 3)"),
            "function add(a, b) { return a + b; } globalThis.add = add;\nreturn (add(2, 3));"
        );
    }

    #[test]
    fn auto_return_inserts_newline_before_closing_paren_after_line_comment() {
        let src = "1 + 2 // note\n;";
        let out = transform_script(src);
        assert_eq!(out, "return (1 + 2 // note\n);");
        assert_eq!(out.matches('\n').count(), src.matches('\n').count());

        let multi = "foo() // first\n  // second\n;";
        let multi_out = transform_script(multi);
        assert_eq!(multi_out, "return (foo() // first\n  // second\n);");
        assert_eq!(multi_out.matches('\n').count(), multi.matches('\n').count());

        // `//` inside a string literal must not be mistaken for a line comment.
        assert_eq!(
            transform_script("\"https://example.com\";"),
            "return (\"https://example.com\");"
        );
    }

    #[test]
    fn fn_decl_preserves_hoisting_and_avoids_asi_hazard() {
        assert_eq!(
            transform_script("function f(x) { return x; }\n[1, 2].map(f)"),
            "function f(x) { return x; } globalThis.f = f;\nreturn ([1, 2].map(f));"
        );
        assert_eq!(
            transform_script("const r = add(2, 3);\nfunction add(a, b) { return a + b; }\nr"),
            "globalThis.r = add(2, 3);\nfunction add(a, b) { return a + b; } globalThis.add = add;\nreturn (r);"
        );
        assert_eq!(
            transform_script("function* gen() { yield 1; }"),
            "function* gen() { yield 1; } globalThis.gen = gen;"
        );
    }

    #[test]
    fn object_destructuring_default_with_ternary_binds_lhs() {
        assert_eq!(
            transform_script("const { a = cond ? b : c } = obj;"),
            "const { a = cond ? b : c } = obj; globalThis.a = a;"
        );
        assert_eq!(
            transform_script("const { key: a = cond ? b : c, d = x ? y : z } = obj;"),
            "const { key: a = cond ? b : c, d = x ? y : z } = obj; globalThis.a = a; globalThis.d = d;"
        );
        assert_eq!(
            transform_script(
                "const { [k ? \"x\" : \"y\"]: v = a ? b : c, nested: { p = q ? r : s } = {} } = obj;"
            ),
            "const { [k ? \"x\" : \"y\"]: v = a ? b : c, nested: { p = q ? r : s } = {} } = obj; globalThis.v = v; globalThis.p = p;"
        );
    }

    #[test]
    fn nested_declarations_inside_blocks_are_untouched() {
        let for_src = "for (const x of arr) { console.log(x); }";
        assert_eq!(transform_script(for_src), for_src);

        let if_src = "if (a) { const b = 1; }";
        assert_eq!(transform_script(if_src), if_src);

        let try_src = "try { const x = risky(); } catch (e) { console.error(e); }";
        assert_eq!(transform_script(try_src), try_src);
    }

    #[test]
    fn explicit_top_level_return_disables_auto_return() {
        let src = "const x = 1;\nreturn x + 1;";
        assert_eq!(transform_script(src), "globalThis.x = 1;\nreturn x + 1;");

        let early = "if (ok) return 1;\nconst y = 2;\ny + 3";
        assert_eq!(
            transform_script(early),
            "if (ok) return 1;\nglobalThis.y = 2;\ny + 3"
        );
    }

    #[test]
    fn handles_template_literals_comments_and_regex() {
        let src = r#"// top comment
const msg = `hello ${a + { x: 1 }.x} world`;
/* block
   comment */
const re = /foo\/bar/gi;
msg.match(re)"#;
        let expected = r#"// top comment
globalThis.msg = `hello ${a + { x: 1 }.x} world`;
/* block
   comment */
globalThis.re = /foo\/bar/gi;
return (msg.match(re));"#;
        assert_eq!(transform_script(src), expected);
    }

    #[test]
    fn multiline_chained_expression_does_not_split_prematurely() {
        let src = "const x = await orbit\n  .open(\"https://example.com\")\nx.id";
        assert_eq!(
            transform_script(src),
            "globalThis.x = await orbit\n  .open(\"https://example.com\")\nreturn (x.id);"
        );
    }

    #[test]
    fn rewrites_keep_every_line_break() {
        let sources = [
            "const x =\n  1,\n  y = 2;\nfoo()",
            "let a = 1\nconst b =\n  await orbit.open(\"u\")\nthrow new Error(\"x\")",
            "const { a,\n  b } = obj\nfunction f(\n) {\n}\na\n  + b\n;",
            "var x\n\n// note\nx",
        ];
        for src in sources {
            let out = transform_script(src);
            assert_eq!(
                out.matches('\n').count(),
                src.matches('\n').count(),
                "{src:?} became {out:?}"
            );
        }
        // A statement after a shrunk one stays on its line.
        let out = transform_script("const x =\n  1;\nboom()");
        assert_eq!(out.lines().nth(2), Some("return (boom());"), "{out:?}");
    }

    #[test]
    fn empty_or_comment_only_script_is_preserved() {
        assert_eq!(transform_script(""), "");
        assert_eq!(
            transform_script("   \n// just a comment\n"),
            "   \n// just a comment\n"
        );
    }

    #[test]
    fn keeps_every_line_where_it_was() {
        let src = "const a =\n  1,\n  b = 2;\nlet c\nfoo(a)\n  .bar(b);\nconst { d } =\n  obj;\nundefinedThing.foo()";
        let out = transform_script(src);
        assert_eq!(out.lines().count(), src.lines().count(), "{out}");
        for (got, want) in out.lines().zip(src.lines()) {
            for name in ["undefinedThing", ".bar", "obj"] {
                assert_eq!(
                    got.contains(name),
                    want.contains(name),
                    "{got:?} vs {want:?}"
                );
            }
        }
        assert!(out.contains("globalThis.a = \n1"), "{out}");
    }

    #[test]
    fn non_ascii_punctuation_and_emoji_outside_strings_do_not_panic() {
        let cases = [
            "const s = “hello”;",
            "const a = 1 — 2;",
            "const x = 1， y = 2；",
            "const icon = 🚀 + 😀;",
            "“” — ，； 🔥",
        ];
        for src in cases {
            let tokens = tokenize(src);
            assert!(!tokens.is_empty(), "{src:?}");
            for tok in &tokens {
                // Every token span must sit on valid UTF-8 char boundaries.
                let _ = tok.text(src);
            }
            let out = transform_script(src);
            assert!(!out.is_empty(), "{src:?}");
        }
        // Smart quotes, em-dash, CJK punctuation, and emoji tokenize as Punct.
        let punct_only = tokenize("“”—，；🚀");
        assert_eq!(punct_only.len(), 6);
        assert!(punct_only.iter().all(|t| t.kind == TokenKind::Punct));
        // Non-ASCII identifier characters still hoist normally.
        assert_eq!(
            transform_script("const 变量 = 1;\n变量 + 2"),
            "globalThis.变量 = 1;\nreturn (变量 + 2);"
        );
    }
}
