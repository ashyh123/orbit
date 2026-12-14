//! Reader mode's article, on its way from a web page to `sedna://reader`.
//!
//! The script in `page_scripts/reader.js` runs inside the page, so a hostile
//! page can send anything at all. What it sends becomes a short list of plain
//! blocks here: known kinds, text, and web addresses. `extensions/reader.js`
//! then builds nodes from those, never markup.

use serde_json::{json, Map, Value};

/// Finds the article and reports it. See the script's own comments.
const SCRIPT: &str = include_str!("reader.js");
/// What the script's messages start with.
pub const MESSAGE_PREFIX: &str = "orbit-reader:";

/// The script, marked so that only its messages count for this request. It
/// runs in the main frame, which an iframe of another origin cannot look into.
pub fn script(nonce: &str) -> String {
    SCRIPT.replace("ORBIT_READER_NONCE", nonce)
}

const MAX_PIECES: usize = 256;
const MAX_PIECE: usize = 64 * 1024;
const MAX_BLOCKS: usize = 5000;
const MAX_RUNS: usize = 2000;
const MAX_ITEMS: usize = 1000;
const MAX_TITLE: usize = 500;
const MAX_URL: usize = 2048;
/// Shorter than this there is nothing to gain from reader mode: the "article"
/// is a stray caption on a page that has none.
const MIN_TEXT: usize = 200;

const TEXT_BLOCKS: &[&str] = &["h2", "h3", "h4", "p", "quote"];
const LIST_BLOCKS: &[&str] = &["ul", "ol"];

/// Puts the script's pieces back together, in whatever order they come.
#[derive(Default)]
pub struct Pieces {
    parts: Vec<Option<String>>,
}

impl Pieces {
    /// Takes one message, without its prefix: `index:count:text`. Gives the
    /// whole text once it has every piece. `Err` means the page is not playing
    /// by the rules, and the article is off.
    #[allow(clippy::result_unit_err)]
    pub fn add(&mut self, message: &str) -> Result<Option<String>, ()> {
        let mut parts = message.splitn(3, ':');
        let index: usize = parts.next().and_then(|n| n.parse().ok()).ok_or(())?;
        let count: usize = parts.next().and_then(|n| n.parse().ok()).ok_or(())?;
        let text = parts.next().ok_or(())?;
        if count == 0 || count > MAX_PIECES || index >= count || text.len() > MAX_PIECE {
            return Err(());
        }
        if self.parts.is_empty() {
            self.parts = vec![None; count];
        }
        if self.parts.len() != count {
            return Err(());
        }
        self.parts[index] = Some(text.to_string());
        if self.parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(self.parts.drain(..).flatten().collect()))
    }
}

fn clipped(value: &Value, limit: usize) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(limit)
        .collect()
}

fn web_address(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|url| url.len() <= MAX_URL)
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
}

/// Text with its styles. Only `true` turns a style on, and a link has to go
/// to the web.
fn run(value: &Value) -> Option<Value> {
    let text = value["t"].as_str().filter(|text| !text.is_empty())?;
    let mut run = Map::new();
    run.insert("t".into(), text.into());
    for style in ["b", "i", "c"] {
        if value[style] == true {
            run.insert(style.into(), true.into());
        }
    }
    if let Some(link) = web_address(&value["h"]) {
        run.insert("h".into(), link.into());
    }
    Some(Value::Object(run))
}

fn runs(value: &Value) -> Vec<Value> {
    let list = value.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter().take(MAX_RUNS).filter_map(run).collect()
}

fn text_of(runs: &[Value]) -> usize {
    runs.iter()
        .filter_map(|run| run["t"].as_str())
        .map(|text| text.trim().len())
        .sum()
}

/// A block that means something, and how much there is to read in it.
fn block(value: &Value) -> Option<(Value, usize)> {
    let kind = value["k"].as_str()?;
    if TEXT_BLOCKS.contains(&kind) {
        let content = runs(&value["c"]);
        let length = text_of(&content);
        (length > 0).then(|| (json!({ "k": kind, "c": content }), length))
    } else if LIST_BLOCKS.contains(&kind) {
        let items: Vec<_> = value["items"]
            .as_array()?
            .iter()
            .take(MAX_ITEMS)
            .map(runs)
            .filter(|item| text_of(item) > 0)
            .collect();
        let length = items.iter().map(|item| text_of(item)).sum();
        (length > 0).then(|| (json!({ "k": kind, "items": items }), length))
    } else if kind == "pre" {
        let text = value["t"].as_str().filter(|text| !text.trim().is_empty())?;
        Some((json!({ "k": "pre", "t": text }), text.len()))
    } else if kind == "img" {
        let source = web_address(&value["src"])?;
        Some((
            json!({ "k": "img", "src": source, "alt": clipped(&value["alt"], MAX_TITLE) }),
            0,
        ))
    } else {
        None
    }
}

fn is_heading(block: &Value, title: &str) -> bool {
    let text = block["c"].as_array().map(|runs| {
        runs.iter()
            .filter_map(|run| run["t"].as_str())
            .collect::<String>()
    });
    block["k"] == "h2" && text.is_some_and(|text| text.trim() == title.trim())
}

/// The article in what the script sent, if there is one worth reading. `url`
/// is where the tab is, whatever the page claims.
pub fn article(text: &str, url: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    let title = clipped(&value["title"], MAX_TITLE);
    let mut length = 0;
    let mut blocks: Vec<_> = value["blocks"]
        .as_array()?
        .iter()
        .take(MAX_BLOCKS)
        .filter_map(block)
        .map(|(block, size)| {
            length += size;
            block
        })
        .collect();
    // Most articles open with their own title, which the page already shows.
    if blocks
        .first()
        .is_some_and(|first| is_heading(first, &title))
    {
        blocks.remove(0);
    }
    (length >= MIN_TEXT).then(|| {
        json!({
            "title": title,
            "byline": clipped(&value["byline"], MAX_TITLE),
            "site": clipped(&value["site"], MAX_TITLE),
            "url": url,
            "blocks": blocks,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_request_marks_its_script() {
        assert!(script("abc123").contains("const NONCE = 'abc123';"));
    }

    fn paragraph(text: &str) -> Value {
        json!({ "k": "p", "c": [{ "t": text }] })
    }

    fn long() -> Value {
        paragraph(&"words ".repeat(50))
    }

    #[test]
    fn pieces_come_together_in_any_order() {
        let mut pieces = Pieces::default();
        assert_eq!(pieces.add("1:3:b:c"), Ok(None));
        assert_eq!(pieces.add("0:3:a"), Ok(None));
        assert_eq!(pieces.add("2:3:d"), Ok(Some("ab:cd".into())));
    }

    #[test]
    fn a_page_that_breaks_the_rules_loses_its_article() {
        let mut pieces = Pieces::default();
        assert!(pieces.add("nonsense").is_err());
        assert!(pieces.add("0:0:x").is_err());
        assert!(pieces.add("5:3:x").is_err());
        assert!(pieces.add("0:999999:x").is_err());
        assert!(pieces
            .add(&format!("0:1:{}", "x".repeat(MAX_PIECE + 1)))
            .is_err());
        assert_eq!(pieces.add("0:2:x"), Ok(None));
        assert!(pieces.add("1:3:x").is_err());
    }

    #[test]
    fn only_known_blocks_get_through() {
        let text = json!({
            "title": "T",
            "blocks": [long(), { "k": "script", "t": "alert(1)" }, { "k": "iframe" }, 7],
        })
        .to_string();
        let article = article(&text, "https://example.com/").unwrap();
        assert_eq!(article["blocks"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn links_and_images_must_go_to_the_web() {
        let text = json!({
            "blocks": [
                long(),
                { "k": "p", "c": [
                    { "t": "bad", "h": "javascript:alert(1)" },
                    { "t": "good", "h": "https://a.example/", "b": true, "i": "yes" },
                ]},
                { "k": "img", "src": "javascript:alert(1)" },
                { "k": "img", "src": "data:image/svg+xml,x" },
                { "k": "img", "src": "https://a.example/i.png", "alt": 3 },
            ],
        })
        .to_string();
        let article = article(&text, "https://example.com/").unwrap();
        let blocks = article["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[1]["c"][0], json!({ "t": "bad" }));
        assert_eq!(
            blocks[1]["c"][1],
            json!({ "t": "good", "h": "https://a.example/", "b": true })
        );
        assert_eq!(blocks[2]["alt"], "");
    }

    #[test]
    fn a_block_cannot_carry_anything_extra() {
        let text = json!({
            "blocks": [long(), { "k": "h2", "c": [{ "t": "x", "onclick": "y" }], "style": "z" }],
        })
        .to_string();
        let article = article(&text, "https://example.com/").unwrap();
        assert_eq!(
            article["blocks"][1],
            json!({ "k": "h2", "c": [{ "t": "x" }] })
        );
    }

    #[test]
    fn the_address_is_the_tabs_and_not_what_the_page_says() {
        let text = json!({ "url": "https://evil.example/", "blocks": [long()] }).to_string();
        let article = article(&text, "https://real.example/").unwrap();
        assert_eq!(article["url"], "https://real.example/");
    }

    #[test]
    fn a_page_with_too_little_to_read_has_no_article() {
        let text = json!({ "blocks": [paragraph("Just a caption")] }).to_string();
        assert_eq!(article(&text, "https://example.com/"), None);
        assert_eq!(article("not json", "https://example.com/"), None);
        assert_eq!(article("{}", "https://example.com/"), None);
    }

    #[test]
    fn a_title_is_not_shown_twice() {
        let text = json!({
            "title": "Orbit",
            "blocks": [{ "k": "h2", "c": [{ "t": "Orbit" }] }, long()],
        })
        .to_string();
        let article = article(&text, "https://example.com/").unwrap();
        assert_eq!(article["blocks"].as_array().unwrap().len(), 1);
        assert_eq!(article["blocks"][0]["k"], "p");
    }

    #[test]
    fn lists_and_code_count_as_reading() {
        let text = json!({
            "blocks": [
                { "k": "pre", "t": "x".repeat(MIN_TEXT) },
                { "k": "ul", "items": [[{ "t": "one" }], [], "two"] },
            ],
        })
        .to_string();
        let article = article(&text, "https://example.com/").unwrap();
        assert_eq!(article["blocks"][1]["items"].as_array().unwrap().len(), 1);
    }

    fn run_reader_js(page_setup_js: &str, url: &str) -> Option<Value> {
        use std::process::Command;

        let has_node = Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success());
        if !has_node {
            eprintln!("skipping reader.js execution test: node not found");
            return None;
        }

        let harness = format!(
            r#"
const Node = {{ TEXT_NODE: 3, ELEMENT_NODE: 1 }};
globalThis.Node = Node;
globalThis.getComputedStyle = (el) => ({{
  display: el._style?.display ?? 'block',
  visibility: el._style?.visibility ?? 'visible',
}});

function matchesSelector(el, sel) {{
  if (!el || el.nodeType !== 1) return false;
  return sel.split(',').map((s) => s.trim()).some((part) => {{
    let rest = part;
    const attrs = [];
    rest = rest.replace(/\[([^\]]+)\]/g, (_, expr) => {{
      const eq = expr.indexOf('=');
      if (eq === -1) attrs.push([expr.trim(), null]);
      else attrs.push([expr.slice(0, eq).trim(), expr.slice(eq + 1).trim().replace(/^["']|["']$/g, '')]);
      return '';
    }});
    const tagMatch = rest.match(/^[a-zA-Z0-9-]+/);
    if (tagMatch && el.tagName !== tagMatch[0].toUpperCase()) return false;
    const idMatch = rest.match(/#([a-zA-Z0-9_-]+)/);
    if (idMatch && el.id !== idMatch[1]) return false;
    for (const [k, v] of attrs) {{
      const actual = el.getAttribute(k);
      if (actual === null) return false;
      if (v !== null && actual !== v) return false;
    }}
    return true;
  }});
}}

function textNode(text) {{
  return {{ nodeType: 3, textContent: text, childNodes: [], children: [] }};
}}

function el(tag, attrs = {{}}, children = [], style = {{}}) {{
  const node = {{
    nodeType: 1,
    tagName: tag.toUpperCase(),
    id: attrs.id ?? '',
    className: attrs.class ?? attrs.className ?? '',
    content: attrs.content ?? '',
    href: attrs.href ?? '',
    src: attrs.src ?? '',
    currentSrc: attrs.currentSrc ?? '',
    srcset: attrs.srcset ?? '',
    alt: attrs.alt ?? '',
    naturalWidth: attrs.naturalWidth ?? 800,
    _attrs: attrs,
    _style: style,
    parentElement: null,
    childNodes: [],
    children: [],
    getAttribute(name) {{
      return Object.prototype.hasOwnProperty.call(this._attrs, name) ? String(this._attrs[name]) : null;
    }},
    get textContent() {{
      return this.childNodes.map((c) => c.textContent).join('');
    }},
    querySelectorAll(sel) {{
      const out = [];
      const walk = (n) => {{
        for (const c of n.children) {{
          if (matchesSelector(c, sel)) out.push(c);
          walk(c);
        }}
      }};
      walk(this);
      return out;
    }},
    querySelector(sel) {{
      return this.querySelectorAll(sel)[0] ?? null;
    }},
    closest(sel) {{
      for (let at = this; at; at = at.parentElement) {{
        if (matchesSelector(at, sel)) return at;
      }}
      return null;
    }},
  }};
  for (const child of children) {{
    const c = typeof child === 'string' ? textNode(child) : child;
    c.parentElement = node;
    node.childNodes.push(c);
    if (c.nodeType === 1) node.children.push(c);
  }}
  return node;
}}

const page = (() => {{
{page_setup_js}
}})();

globalThis.location = {{ hostname: page.hostname ?? 'www.example.com' }};
globalThis.document = {{
  title: page.title ?? '',
  baseURI: page.baseURI ?? 'https://www.example.com/news/story',
  head: page.head,
  body: page.body,
  documentElement: el('html', {{}}, [page.head, page.body]),
  querySelectorAll(sel) {{
    return this.documentElement.querySelectorAll(sel);
  }},
  querySelector(sel) {{
    return this.documentElement.querySelector(sel);
  }},
}};

const captured = [];
const origDebug = console.debug;
console.debug = (msg) => {{
  if (typeof msg === 'string' && msg.startsWith('gpui-cef:message:orbit-reader:')) {{
    captured.push(msg);
  }} else {{
    origDebug(msg);
  }}
}};

{script}

const payload = captured.map((line) => line.split(':').slice(6).join(':')).join('');
process.stdout.write(payload);
"#,
            page_setup_js = page_setup_js,
            script = script("testnonce")
        );

        let output = Command::new("node")
            .arg("-e")
            .arg(&harness)
            .output()
            .expect("failed to execute node");
        assert!(
            output.status.success(),
            "node failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let raw = String::from_utf8(output.stdout).expect("utf8 stdout");
        Some(article(&raw, url).expect("reader::article should accept extracted payload"))
    }

    fn blocks_text(article: &Value) -> String {
        article["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["c"].as_array())
            .flat_map(|runs| runs.iter().filter_map(|r| r["t"].as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn extracts_bbc_style_componentized_article() {
        let setup = r#"
const head = el('head', {}, [
  el('meta', { property: 'og:title', content: 'Global summit opens in Geneva' }),
  el('meta', { property: 'article:author', content: 'https://www.bbc.com/news/authors/jane-reporter' }),
  el('script', { type: 'application/ld+json' }, [JSON.stringify({
    '@type': 'NewsArticle',
    author: [{ '@type': 'Person', name: 'Jane Reporter' }],
    publisher: { '@type': 'NewsMediaOrganization', name: 'BBC News' },
  })]),
]);
const tailParagraphs = Array.from({ length: 8 }, (_, i) =>
  el('p', {}, [`Tail paragraph ${i + 1}, with detailed reporting, context, and analysis from our correspondent.`])
);
const body = el('body', {}, [
  el('main', {}, [
    el('article', {}, [
      el('div', { 'data-component': 'text-block' }, [
        el('div', {}, [
          el('p', {}, ['Intro paragraph opening the story, explaining the core facts, and setting the scene clearly.']),
        ]),
      ]),
      el('div', { 'data-component': 'image-block' }, [
        el('figure', {}, [
          el('picture', {}, [
            el('source', { srcset: 'https://ichef.bbci.co.uk/news/1024/hero.jpg 1024w, https://ichef.bbci.co.uk/news/640/hero.jpg 640w' }),
            el('img', { alt: 'Summit hall' }),
          ]),
          el('figcaption', {}, ['Delegates gather ahead of the opening plenary session.']),
        ]),
      ]),
      el('div', { 'data-component': 'subheadline-block' }, [
        el('h2', {}, ['What happens next']),
      ]),
      el('div', { 'data-component': 'text-block' }, [
        el('p', {}, ['Middle paragraph covering key negotiations, timeline updates, and official responses.']),
      ]),
      el('div', { 'data-component': 'links-block', class: 'story-links' }, [
        el('a', { href: 'https://www.bbc.com/news/related-1' }, ['Related story one']),
        el('a', { href: 'https://www.bbc.com/news/related-2' }, ['Related story two']),
      ]),
      el('div', { class: 'related-topics' }, [
        el('a', { href: 'https://www.bbc.com/news/topic' }, ['Noise topic link']),
      ]),
      el('div', { 'data-component': 'text-block' }, tailParagraphs),
    ]),
  ]),
]);
return { head, body, title: 'Global summit opens in Geneva', hostname: 'www.bbc.com', baseURI: 'https://www.bbc.com/news/world-1' };
"#;
        let Some(article) = run_reader_js(setup, "https://www.bbc.com/news/world-1") else {
            return;
        };
        assert_eq!(article["byline"], "Jane Reporter");
        assert_eq!(article["site"], "BBC News");
        let text = blocks_text(&article);
        assert!(text.contains("Intro paragraph opening the story"));
        assert!(text.contains("Delegates gather ahead of the opening plenary session."));
        assert!(text.contains("What happens next"));
        assert!(text.contains("Middle paragraph covering key negotiations"));
        assert!(text.contains("Tail paragraph 1"));
        assert!(text.contains("Tail paragraph 8"));
        assert!(!text.contains("Related story one"));
        assert!(!text.contains("Noise topic link"));
        let imgs: Vec<_> = article["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["k"] == "img")
            .collect();
        assert_eq!(imgs.len(), 1);
        assert_eq!(
            imgs[0]["src"],
            "https://ichef.bbci.co.uk/news/1024/hero.jpg"
        );
        assert_eq!(imgs[0]["alt"], "Summit hall");
    }

    #[test]
    fn extracts_chinese_long_form_article() {
        let setup = r#"
const head = el('head', {}, [
  el('meta', { property: 'og:title', content: '深度报道：城市更新的挑战' }),
]);
const body = el('body', {}, [
  el('article', {}, [
    el('span', { rel: 'author' }, ['张记者']),
    el('p', {}, ['过去十年间，随着城市化进程不断加快，许多老旧街区面临基础设施老化、公共空间不足、以及居民生活需求升级等多重挑战。']),
    el('p', {}, ['规划团队通过走访居民、整理历史档案、评估交通流量，提出了一套兼顾保护与发展的改造方案，并分阶段推进实施。']),
    el('p', {}, ['在首批试点项目中，社区公园、无障碍通道、以及共享活动中心陆续建成，居民的日常出行和休闲体验得到了明显改善。']),
  ]),
]);
return { head, body, title: '深度报道：城市更新的挑战', hostname: 'www.news.cn', baseURI: 'https://www.news.cn/story' };
"#;
        let Some(article) = run_reader_js(setup, "https://www.news.cn/story") else {
            return;
        };
        assert_eq!(article["byline"], "张记者");
        assert_eq!(article["site"], "news.cn");
        let text = blocks_text(&article);
        assert!(text.contains("基础设施老化"));
        assert!(text.contains("兼顾保护与发展的改造方案"));
        assert!(text.contains("共享活动中心陆续建成"));
    }

    #[test]
    fn extracts_standard_single_container_article() {
        let setup = r#"
const head = el('head', {}, [
  el('meta', { property: 'og:title', content: 'Simple Article' }),
  el('meta', { name: 'author', content: 'Alice Writer' }),
  el('meta', { property: 'og:site_name', content: 'Example Journal' }),
]);
const body = el('body', {}, [
  el('div', { id: 'content' }, [
    el('h1', {}, ['Simple Article']),
    el('p', {}, ['This is the first paragraph of a straightforward single-container article, with commas, clauses, and enough words to score well.']),
    el('p', {}, ['This is the second paragraph continuing the explanation, providing examples, and completing the reading test payload.']),
  ]),
]);
return { head, body, title: 'Simple Article', hostname: 'example.com', baseURI: 'https://example.com/post' };
"#;
        let Some(article) = run_reader_js(setup, "https://example.com/post") else {
            return;
        };
        assert_eq!(article["byline"], "Alice Writer");
        assert_eq!(article["site"], "Example Journal");
        let blocks = article["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        let text = blocks_text(&article);
        assert!(text.contains("first paragraph"));
        assert!(text.contains("second paragraph"));
    }
}
