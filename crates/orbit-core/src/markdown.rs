//! Clean Markdown extraction and conversion for pages and agent context.

use serde_json::Value;

/// Maximum Markdown payload size returned by fallback/resource extraction.
pub const MAX_MARKDOWN_BYTES: usize = 64 * 1024;

const TRUNCATION_NOTICE: &str = "\n\n...(truncated at 64 KB)";

/// Normalizes runs of blank lines (including whitespace-only lines) into at most
/// a single blank line, and trims trailing spaces per line.
fn normalize_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut blank_run = 0usize;
    for raw_line in input.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            if !out.is_empty() {
                blank_run += 1;
            }
            continue;
        }
        if !out.is_empty() {
            if blank_run > 0 {
                out.push_str("\n\n");
            } else {
                out.push('\n');
            }
        }
        blank_run = 0;
        out.push_str(line);
    }
    out
}

/// Caps `markdown` at `max_bytes` UTF-8 bytes, appending a truncation notice
/// when shortened.
pub fn cap_markdown_bytes(markdown: String, max_bytes: usize) -> String {
    if markdown.len() <= max_bytes {
        return markdown;
    }
    if max_bytes <= TRUNCATION_NOTICE.len() {
        let mut end = max_bytes;
        while end > 0 && !markdown.is_char_boundary(end) {
            end -= 1;
        }
        return markdown[..end].to_string();
    }
    let budget = max_bytes - TRUNCATION_NOTICE.len();
    let mut end = budget.min(markdown.len());
    while end > 0 && !markdown.is_char_boundary(end) {
        end -= 1;
    }
    // Prefer cutting at a line or word boundary if it doesn't lose too much.
    let slice = &markdown[..end];
    let cut = slice
        .rfind('\n')
        .filter(|&pos| pos * 2 >= end)
        .unwrap_or(end);
    let mut out = markdown[..cut].trim_end().to_string();
    out.push_str(TRUNCATION_NOTICE);
    out
}

fn escape_link_text(text: &str) -> String {
    text.replace('[', "\\[").replace(']', "\\]")
}

fn escape_link_url(url: &str) -> String {
    url.replace(')', "%29").replace(' ', "%20")
}

fn inline_code(text: &str) -> String {
    if !text.contains('`') {
        return format!("`{text}`");
    }
    let mut longest = 0usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest + 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn runs_to_markdown(runs: &Value) -> String {
    let Some(list) = runs.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for run in list {
        let Some(text) = run.get("t").and_then(Value::as_str) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let is_code = run.get("c") == Some(&Value::Bool(true));
        let is_bold = run.get("b") == Some(&Value::Bool(true));
        let is_italic = run.get("i") == Some(&Value::Bool(true));
        let link = run.get("h").and_then(Value::as_str);

        let styled = if is_code {
            inline_code(text)
        } else {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                text.to_string()
            } else {
                let lead_len = text.len() - text.trim_start().len();
                let trail_len = text.len() - text.trim_end().len();
                let lead = &text[..lead_len];
                let trail = &text[text.len() - trail_len..];
                let core = match (is_bold, is_italic) {
                    (true, true) => format!("***{trimmed}***"),
                    (true, false) => format!("**{trimmed}**"),
                    (false, true) => format!("*{trimmed}*"),
                    (false, false) => trimmed.to_string(),
                };
                format!("{lead}{core}{trail}")
            }
        };

        if let Some(href) = link {
            let label = if is_code {
                styled
            } else {
                escape_link_text(&styled)
            };
            out.push_str(&format!("[{label}]({})", escape_link_url(href)));
        } else {
            out.push_str(&styled);
        }
    }
    out
}

fn fenced_code_block(text: &str) -> String {
    let mut longest = 2usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest + 1);
    let body = text.trim_matches('\n');
    format!("{fence}\n{body}\n{fence}")
}

/// Converts a sanitized `reader::article(...)` JSON value into clean Markdown.
pub fn article_to_markdown(article: &Value) -> String {
    let mut sections: Vec<String> = Vec::new();

    let title = article
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !title.is_empty() {
        sections.push(format!("# {title}"));
    }

    let byline = article
        .get("byline")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let site = article
        .get("site")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let url = article
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();

    let mut meta_lines: Vec<String> = Vec::new();
    match (byline.is_empty(), site.is_empty()) {
        (false, false) => meta_lines.push(format!("*{byline} — {site}*")),
        (false, true) => meta_lines.push(format!("*{byline}*")),
        (true, false) => meta_lines.push(format!("*{site}*")),
        (true, true) => {}
    }
    if !url.is_empty() {
        meta_lines.push(format!("Source: {url}"));
    }
    if !meta_lines.is_empty() {
        sections.push(meta_lines.join("\n"));
    }

    if let Some(blocks) = article.get("blocks").and_then(Value::as_array) {
        for block in blocks {
            let Some(kind) = block.get("k").and_then(Value::as_str) else {
                continue;
            };
            let rendered = match kind {
                "h2" => {
                    let text = runs_to_markdown(&block["c"]);
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then(|| format!("## {trimmed}"))
                }
                "h3" => {
                    let text = runs_to_markdown(&block["c"]);
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then(|| format!("### {trimmed}"))
                }
                "h4" => {
                    let text = runs_to_markdown(&block["c"]);
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then(|| format!("#### {trimmed}"))
                }
                "p" => {
                    let text = runs_to_markdown(&block["c"]);
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                }
                "quote" => {
                    let text = runs_to_markdown(&block["c"]);
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        let quoted = trimmed
                            .lines()
                            .map(|line| format!("> {line}"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        Some(quoted)
                    }
                }
                "ul" => block
                    .get("items")
                    .and_then(Value::as_array)
                    .and_then(|items| {
                        let lines: Vec<String> = items
                            .iter()
                            .map(runs_to_markdown)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .map(|s| format!("- {s}"))
                            .collect();
                        (!lines.is_empty()).then(|| lines.join("\n"))
                    }),
                "ol" => block
                    .get("items")
                    .and_then(Value::as_array)
                    .and_then(|items| {
                        let lines: Vec<String> = items
                            .iter()
                            .map(runs_to_markdown)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .enumerate()
                            .map(|(idx, s)| format!("{}. {s}", idx + 1))
                            .collect();
                        (!lines.is_empty()).then(|| lines.join("\n"))
                    }),
                "pre" => block
                    .get("t")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(fenced_code_block),
                "img" => block
                    .get("src")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|src| {
                        let alt = block
                            .get("alt")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default();
                        format!("![{}]({})", escape_link_text(alt), escape_link_url(src))
                    }),
                _ => None,
            };
            if let Some(block_md) = rendered {
                sections.push(block_md);
            }
        }
    }

    normalize_blank_lines(&sections.join("\n\n"))
}

/// Converts a page title, URL, optional selection, and fallback body text into
/// clean Markdown, preferring `selection` when non-empty and capping at 64 KB.
pub fn fallback_to_markdown(
    title: &str,
    url: &str,
    selection: Option<&str>,
    body_text: &str,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    let clean_title = title.trim();
    if !clean_title.is_empty() {
        sections.push(format!("# {clean_title}"));
    }
    let clean_url = url.trim();
    if !clean_url.is_empty() {
        sections.push(format!("Source: {clean_url}"));
    }
    let chosen = selection
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(body_text);
    let normalized_body = normalize_blank_lines(chosen);
    if !normalized_body.is_empty() {
        sections.push(normalized_body);
    }
    cap_markdown_bytes(sections.join("\n\n"), MAX_MARKDOWN_BYTES)
}

/// Builds a self-contained IIFE JavaScript expression that extracts
/// `{ title, url, selection, article, fallbackText }` without console side effects.
pub fn build_extract_expression(prefer_selection: bool) -> String {
    let prefer = if prefer_selection { "true" } else { "false" };
    format!(
        r#"(() => {{
  const preferSelection = {prefer};
  const title = document.title || '';
  const url = location.href || '';
  let selection = '';
  if (preferSelection && window.getSelection) {{
    selection = String(window.getSelection() || '').trim();
  }}
  if (preferSelection && selection) {{
    return {{ title, url, selection, article: null, fallbackText: '' }};
  }}

  const NOISE = /comment|sidebar|footer|masthead|menu|share|social|promo|advert|sponsor|cookie|banner|related|subscribe|newsletter|popup|modal|breadcrumb/i;
  const LIKELY = /article|body|content|main|post|entry|story|text|prose/i;
  const SKIPPED = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'IFRAME', 'FORM', 'NAV', 'ASIDE', 'FOOTER', 'BUTTON', 'SVG', 'CANVAS', 'INPUT', 'SELECT', 'TEXTAREA', 'OBJECT', 'EMBED', 'TEMPLATE']);
  const HEADINGS = {{ H1: 'h2', H2: 'h2', H3: 'h3', H4: 'h3', H5: 'h4', H6: 'h4' }};
  const SHORTEST_PARAGRAPH = 25;
  const SIBLING_SHARE = 0.2;
  const SMALLEST_IMAGE = 64;

  const isHidden = (node) => {{
    if (!(node instanceof Element)) return false;
    if (node.hasAttribute('hidden') || node.getAttribute('aria-hidden') === 'true') return true;
    const style = getComputedStyle(node);
    return style.display === 'none' || style.visibility === 'hidden';
  }};
  const label = (node) => `${{node.id || ''}} ${{typeof node.className === 'string' ? node.className : ''}}`;
  const isNoise = (node) => {{
    const name = label(node);
    return NOISE.test(name) && !LIKELY.test(name);
  }};
  const insideNoise = (node) => {{
    for (let at = node; at && at !== document.body; at = at.parentElement) {{
      if (SKIPPED.has(at.tagName.toUpperCase()) || isNoise(at) || isHidden(at)) return true;
    }}
    return false;
  }};
  const linkDensity = (node) => {{
    const total = (node.textContent || '').length || 1;
    let linked = 0;
    for (const link of node.querySelectorAll('a')) linked += (link.textContent || '').length;
    return linked / total;
  }};
  const findArticle = () => {{
    if (!document.body) return [];
    const scores = new Map();
    const add = (node, amount) => {{
      if (!node || node === document.documentElement) return;
      const start = LIKELY.test(label(node)) ? 25 : 0;
      scores.set(node, (scores.get(node) ?? start) + amount);
    }};
    for (const paragraph of document.body.querySelectorAll('p, pre, blockquote, td')) {{
      const text = (paragraph.textContent || '').trim();
      if (text.length < SHORTEST_PARAGRAPH || insideNoise(paragraph)) continue;
      const score = 1 + text.split(',').length + Math.min(text.length / 100, 3);
      add(paragraph.parentElement, score);
      add(paragraph.parentElement?.parentElement, score / 2);
      add(paragraph.parentElement?.parentElement?.parentElement, score / 3);
    }}
    let best = null;
    let bestScore = 0;
    for (const [node, score] of scores) {{
      const adjusted = score * (1 - linkDensity(node));
      scores.set(node, adjusted);
      if (adjusted > bestScore) {{
        best = node;
        bestScore = adjusted;
      }}
    }}
    if (!best) return [];
    const kept = [];
    for (const sibling of best.parentElement?.children ?? [best]) {{
      if (sibling === best || (scores.get(sibling) ?? 0) >= bestScore * SIBLING_SHARE) {{
        kept.push(sibling);
      }}
    }}
    return kept;
  }};
  const absolute = (address) => {{
    try {{ return new URL(address, document.baseURI).href; }} catch {{ return ''; }}
  }};
  const inline = (node, style, out) => {{
    for (const child of node.childNodes) {{
      if (child.nodeType === Node.TEXT_NODE) {{
        const text = child.nodeValue.replace(/\s+/g, ' ');
        if (text) out.push({{ ...style, t: text }});
      }} else if (child.nodeType === Node.ELEMENT_NODE) {{
        const tag = child.tagName.toUpperCase();
        if (SKIPPED.has(tag) || isHidden(child)) continue;
        if (tag === 'BR') {{ out.push({{ t: '\n' }}); continue; }}
        const next = {{ ...style }};
        if (tag === 'STRONG' || tag === 'B') next.b = true;
        else if (tag === 'EM' || tag === 'I') next.i = true;
        else if (tag === 'CODE' || tag === 'KBD') next.c = true;
        else if (tag === 'A' && child.getAttribute('href')) {{
          const href = absolute(child.getAttribute('href'));
          if (href) next.h = href;
        }}
        inline(child, next, out);
      }}
    }}
    return out;
  }};
  const image = (node) => {{
    const src = absolute(node.currentSrc || node.getAttribute('src') || '');
    if (!src) return null;
    const rect = node.getBoundingClientRect();
    const w = rect.width || node.naturalWidth || 0;
    const h = rect.height || node.naturalHeight || 0;
    if ((w && w < SMALLEST_IMAGE) || (h && h < SMALLEST_IMAGE)) return null;
    return {{ k: 'img', src, alt: (node.getAttribute('alt') || '').trim() }};
  }};
  const blocks = (node, found) => {{
    for (const child of node.children) {{
      const tag = child.tagName.toUpperCase();
      if (SKIPPED.has(tag) || isNoise(child) || isHidden(child)) continue;
      if (HEADINGS[tag]) found.push({{ k: HEADINGS[tag], c: inline(child, {{}}, []) }});
      else if (tag === 'P') found.push({{ k: 'p', c: inline(child, {{}}, []) }});
      else if (tag === 'BLOCKQUOTE') found.push({{ k: 'quote', c: inline(child, {{}}, []) }});
      else if (tag === 'PRE') found.push({{ k: 'pre', t: child.textContent || '' }});
      else if (tag === 'UL' || tag === 'OL') {{
        const items = [];
        for (const li of child.children) {{
          if (li.tagName.toUpperCase() === 'LI') items.push(inline(li, {{}}, []));
        }}
        if (items.length) found.push({{ k: tag.toLowerCase(), items }});
      }} else if (tag === 'IMG') {{
        const block = image(child);
        if (block) found.push(block);
      }} else if (child.querySelector('p, h1, h2, h3, h4, h5, h6, ul, ol, pre, blockquote')) {{
        blocks(child, found);
      }} else if ((child.textContent || '').trim()) {{
        found.push({{ k: 'p', c: inline(child, {{}}, []) }});
      }} else {{
        const picture = child.querySelector('img');
        const block = picture && image(picture);
        if (block) found.push(block);
      }}
    }}
    return found;
  }};

  const meta = (selector) => document.querySelector(selector)?.content ?? '';
  const articleBlocks = findArticle().flatMap((node) => blocks(node, []));
  const article = articleBlocks.length
    ? {{
        title: meta('meta[property="og:title"]') || title,
        byline: meta('meta[name="author"]'),
        site: meta('meta[property="og:site_name"]'),
        blocks: articleBlocks,
      }}
    : null;

  const FALLBACK_SKIP = new Set(['NAV', 'FOOTER', 'SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'SVG']);
  const BLOCK_TAGS = new Set(['P', 'DIV', 'SECTION', 'ARTICLE', 'MAIN', 'HEADER', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'LI', 'TR', 'BLOCKQUOTE', 'PRE']);
  const parts = [];
  const walkFallback = (node) => {{
    if (!node) return;
    if (node.nodeType === Node.TEXT_NODE) {{
      const text = node.nodeValue.replace(/\s+/g, ' ').trim();
      if (text) parts.push(text);
      return;
    }}
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const tag = node.tagName.toUpperCase();
    if (FALLBACK_SKIP.has(tag) || isHidden(node)) return;
    if (tag === 'BR') {{ parts.push('\n'); return; }}
    const isBlock = BLOCK_TAGS.has(tag);
    if (isBlock) parts.push('\n');
    for (const child of node.childNodes) walkFallback(child);
    if (isBlock) parts.push('\n');
  }};
  walkFallback(document.body || document.documentElement);
  const fallbackText = parts.join(' ').replace(/ *\n */g, '\n').replace(/\n{{3,}}/g, '\n\n').trim();

  return {{ title, url, selection, article, fallbackText }};
}})()"#
    )
}

/// Converts an extraction payload from `build_extract_expression` into clean
/// Markdown using `reader::article` + `article_to_markdown` + `fallback_to_markdown`.
pub fn extract_payload_to_markdown(
    payload: &Value,
    tab_title: &str,
    tab_url: &str,
    prefer_selection: bool,
) -> String {
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tab_title);
    let url = if !tab_url.trim().is_empty() {
        tab_url.trim()
    } else {
        payload
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
    };
    let selection = payload
        .get("selection")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if prefer_selection && selection.is_some() {
        return fallback_to_markdown(title, url, selection, "");
    }

    if let Some(article_val) = payload.get("article").filter(|v| v.is_object()) {
        if let Some(sanitized) = crate::reader::article(&article_val.to_string(), url) {
            return cap_markdown_bytes(article_to_markdown(&sanitized), MAX_MARKDOWN_BYTES);
        }
    }

    let fallback_text = payload
        .get("fallbackText")
        .and_then(Value::as_str)
        .unwrap_or_default();
    fallback_to_markdown(
        title,
        url,
        if prefer_selection { selection } else { None },
        fallback_text,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn article_to_markdown_renders_blocks_and_inline_styles() {
        let article = json!({
            "title": "Orbit Architecture",
            "byline": "Jane Doe",
            "site": "Orbit Blog",
            "url": "https://example.com/orbit",
            "blocks": [
                { "k": "h2", "c": [{ "t": "Overview" }] },
                { "k": "h3", "c": [{ "t": "Details" }] },
                { "k": "h4", "c": [{ "t": "Notes" }] },
                { "k": "p", "c": [
                    { "t": "Read " },
                    { "t": "bold", "b": true },
                    { "t": ", " },
                    { "t": "italic", "i": true },
                    { "t": ", " },
                    { "t": "code", "c": true },
                    { "t": ", and " },
                    { "t": "docs", "h": "https://example.com/docs" },
                    { "t": "." }
                ]},
                { "k": "quote", "c": [{ "t": "Fast and clean." }] },
                { "k": "ul", "items": [[{ "t": "First" }], [{ "t": "Second" }]] },
                { "k": "ol", "items": [[{ "t": "Step one" }], [{ "t": "Step two" }]] },
                { "k": "pre", "t": "fn main() {\n    println!(\"hi\");\n}" },
                { "k": "img", "src": "https://example.com/fig.png", "alt": "Diagram" }
            ]
        });

        let md = article_to_markdown(&article);
        assert!(md.contains("# Orbit Architecture"));
        assert!(md.contains("*Jane Doe — Orbit Blog*"));
        assert!(md.contains("Source: https://example.com/orbit"));
        assert!(md.contains("## Overview"));
        assert!(md.contains("### Details"));
        assert!(md.contains("#### Notes"));
        assert!(
            md.contains("Read **bold**, *italic*, `code`, and [docs](https://example.com/docs).")
        );
        assert!(md.contains("> Fast and clean."));
        assert!(md.contains("- First\n- Second"));
        assert!(md.contains("1. Step one\n2. Step two"));
        assert!(md.contains("```\nfn main() {\n    println!(\"hi\");\n}\n```"));
        assert!(md.contains("![Diagram](https://example.com/fig.png)"));
    }

    #[test]
    fn fallback_to_markdown_normalizes_blank_lines_and_prefers_selection() {
        let md = fallback_to_markdown(
            "My Page",
            "https://example.com",
            Some("Selected   \n\n\n\ntext"),
            "Full body text",
        );
        assert!(md.contains("# My Page"));
        assert!(md.contains("Source: https://example.com"));
        assert!(md.contains("Selected\n\ntext"));
        assert!(!md.contains("Full body text"));
        assert!(!md.contains("\n\n\n"));
    }

    #[test]
    fn fallback_to_markdown_caps_at_64kb_with_truncation_notice() {
        let big = "a".repeat(MAX_MARKDOWN_BYTES + 4096);
        let md = fallback_to_markdown("Big", "https://example.com", None, &big);
        assert!(md.len() <= MAX_MARKDOWN_BYTES);
        assert!(md.ends_with(TRUNCATION_NOTICE));
    }

    #[test]
    fn build_extract_expression_embeds_prefer_selection_flag() {
        let with_sel = build_extract_expression(true);
        assert!(with_sel.contains("const preferSelection = true;"));
        assert!(with_sel.contains("FALLBACK_SKIP"));
        let without_sel = build_extract_expression(false);
        assert!(without_sel.contains("const preferSelection = false;"));
    }

    #[test]
    fn extract_payload_to_markdown_uses_article_or_fallback() {
        let long_para = "words ".repeat(50);
        let payload = json!({
            "title": "Article Title",
            "url": "https://example.com/post",
            "selection": "",
            "article": {
                "title": "Article Title",
                "byline": "",
                "site": "",
                "blocks": [{ "k": "p", "c": [{ "t": long_para }] }]
            },
            "fallbackText": "Fallback body"
        });
        let md =
            extract_payload_to_markdown(&payload, "Tab Title", "https://example.com/post", false);
        assert!(md.contains("# Article Title"));
        assert!(!md.contains("Fallback body"));

        let fallback_payload = json!({
            "title": "",
            "url": "",
            "selection": "Picked text",
            "article": null,
            "fallbackText": "Fallback body"
        });
        let sel_md = extract_payload_to_markdown(
            &fallback_payload,
            "Tab Title",
            "https://example.com/a",
            true,
        );
        assert!(sel_md.contains("# Tab Title"));
        assert!(sel_md.contains("Picked text"));
        assert!(!sel_md.contains("Fallback body"));

        let body_md = extract_payload_to_markdown(
            &fallback_payload,
            "Tab Title",
            "https://example.com/a",
            false,
        );
        assert!(body_md.contains("Fallback body"));
    }
}
