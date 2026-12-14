// Finds the article in a page, the way Readability does, and sends it to the
// browser as plain data rather than markup: reader.js builds its own nodes
// from a short list of kinds. This runs in the page, whose scripts can change
// everything it sees, so what it sends is checked again in reader.rs.
(() => {
  const NOISE = /comment|sidebar|footer|masthead|menu|share|social|promo|advert|sponsor|cookie|banner|related|subscribe|newsletter|popup|modal|breadcrumb|links-block/i;
  const LIKELY = /article|body|content|main|post|entry|story|text|prose|text-block|image-block|subheadline-block/i;
  const SKIPPED = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'IFRAME', 'FORM', 'NAV', 'ASIDE', 'FOOTER', 'BUTTON', 'SVG', 'CANVAS', 'INPUT', 'SELECT', 'TEXTAREA', 'OBJECT', 'EMBED', 'TEMPLATE']);
  const HEADINGS = { H1: 'h2', H2: 'h2', H3: 'h3', H4: 'h3', H5: 'h4', H6: 'h4' };
  const ANCESTOR_WEIGHTS = [1, 1 / 2, 1 / 3, 1 / 4, 1 / 5, 1 / 6];
  const SHORTEST_PARAGRAPH = 25;
  // How close to the best candidate a sibling has to come to be part of it.
  const SIBLING_SHARE = 0.2;
  const MAX_LINK_DENSITY = 0.5;
  const SMALLEST_IMAGE = 64;
  const PIECE = 16000;
  const NONCE = 'ORBIT_READER_NONCE';

  const tagOf = (node) => (node.tagName ?? '').toUpperCase();
  const attr = (node, name) => (typeof node.getAttribute === 'function' ? node.getAttribute(name) ?? '' : '');
  const label = (node) => `${node.id ?? ''} ${typeof node.className === 'string' ? node.className : ''}`;
  const isNoise = (node) => {
    const component = `${attr(node, 'data-component')} ${attr(node, 'data-testid')}`;
    if (NOISE.test(component)) return true;
    const name = label(node);
    return NOISE.test(name) && !LIKELY.test(name);
  };
  const isHidden = (node) => {
    const style = getComputedStyle(node);
    return style.display === 'none' || style.visibility === 'hidden';
  };
  const insideNoise = (node) => {
    for (let at = node; at && at !== document.body; at = at.parentElement) {
      if (SKIPPED.has(tagOf(at)) || isNoise(at) || isHidden(at)) return true;
    }
    return false;
  };
  const linkDensity = (node) => {
    const total = node.textContent.length || 1;
    let linked = 0;
    for (const link of node.querySelectorAll('a')) linked += link.textContent.length;
    return linked / total;
  };

  const baseScore = (node) => {
    const tag = tagOf(node);
    let bonus = 0;
    if (tag === 'ARTICLE') bonus += 35;
    if (tag === 'MAIN' || attr(node, 'role') === 'main') bonus += 25;
    if (LIKELY.test(`${label(node)} ${attr(node, 'data-component')} ${attr(node, 'data-testid')}`)) bonus += 25;
    return bonus;
  };

  const semanticAncestor = (node) => {
    for (let at = node; at && at !== document.body && at !== document.documentElement; at = at.parentElement) {
      const tag = tagOf(at);
      const isSemantic = tag === 'ARTICLE' || tag === 'MAIN' || attr(at, 'role') === 'main';
      if (isSemantic && !isNoise(at) && linkDensity(at) < MAX_LINK_DENSITY) return at;
    }
    return null;
  };

  const unwrapSingleParent = (node) => {
    let at = node;
    while (at.parentElement && at.parentElement !== document.body && at.parentElement.children.length === 1) {
      at = at.parentElement;
    }
    return at;
  };

  const isContentBlock = (node) => {
    const tag = tagOf(node);
    if (HEADINGS[tag] || tag === 'FIGURE' || tag === 'PICTURE' || tag === 'IMG' || tag === 'BLOCKQUOTE') return true;
    if (tag === 'P') return node.textContent.trim().length > 0;
    return node.querySelector('figure, picture, img, h2, h3, h4, h5, h6, blockquote') !== null;
  };

  const mergeSiblings = (best, scores, bestScore) => {
    const anchor = unwrapSingleParent(best);
    const siblings = [...(anchor.parentElement?.children ?? [anchor])];
    const threshold = bestScore * SIBLING_SHARE;
    const qualifies = (node) => node === anchor || node === best || (scores.get(node) ?? 0) >= threshold;
    let first = -1;
    let last = -1;
    for (let i = 0; i < siblings.length; i += 1) {
      if (!qualifies(siblings[i])) continue;
      if (first < 0) first = i;
      last = i;
    }
    if (first < 0) return [anchor];
    const kept = [];
    for (let i = first; i <= last; i += 1) {
      const sibling = siblings[i];
      if (SKIPPED.has(tagOf(sibling)) || isNoise(sibling) || isHidden(sibling)) continue;
      if (linkDensity(sibling) >= MAX_LINK_DENSITY) continue;
      if (qualifies(sibling) || isContentBlock(sibling)) kept.push(sibling);
    }
    return kept;
  };

  const findArticle = () => {
    const scores = new Map();
    const add = (node, amount) => {
      if (!node || node === document.documentElement) return;
      scores.set(node, (scores.get(node) ?? baseScore(node)) + amount);
    };
    for (const paragraph of document.body.querySelectorAll('p, pre, blockquote, td')) {
      const text = paragraph.textContent.trim();
      if (text.length < SHORTEST_PARAGRAPH || insideNoise(paragraph)) continue;
      const score = 1 + text.split(/[,，、]/).length + Math.min(text.length / 100, 3);
      let parent = paragraph.parentElement;
      for (const weight of ANCESTOR_WEIGHTS) {
        if (!parent || parent === document.documentElement) break;
        add(parent, score * weight);
        parent = parent.parentElement;
      }
    }
    let best = null;
    let bestScore = 0;
    for (const [node, score] of scores) {
      const adjusted = score * (1 - linkDensity(node));
      scores.set(node, adjusted);
      if (adjusted > bestScore) {
        best = node;
        bestScore = adjusted;
      }
    }
    if (!best) return [];
    const semantic = semanticAncestor(best);
    if (semantic) return [semantic];
    return mergeSiblings(best, scores, bestScore);
  };

  const absolute = (address) => {
    try {
      return new URL(address, document.baseURI).href;
    } catch {
      return '';
    }
  };

  const inline = (node, style, runs) => {
    for (const child of node.childNodes) {
      if (child.nodeType === Node.TEXT_NODE) {
        const text = child.textContent.replace(/\s+/g, ' ');
        if (text) runs.push({ ...style, t: text });
      } else if (child.nodeType === Node.ELEMENT_NODE && !SKIPPED.has(child.tagName.toUpperCase()) && !isHidden(child)) {
        const next = { ...style };
        if (child.tagName === 'BR') runs.push({ t: '\n' });
        else if (child.tagName === 'A' && child.href) next.h = child.href;
        else if (child.tagName === 'B' || child.tagName === 'STRONG') next.b = true;
        else if (child.tagName === 'I' || child.tagName === 'EM') next.i = true;
        else if (child.tagName === 'CODE') next.c = true;
        inline(child, next, runs);
      }
    }
    return runs;
  };

  const firstSrcsetUrl = (srcset) => {
    if (!srcset) return '';
    return srcset.split(',')[0]?.trim().split(/\s+/)[0] ?? '';
  };

  const imageSource = (node) => {
    const direct = node.currentSrc || attr(node, 'src') || node.src || attr(node, 'data-src');
    if (direct) return absolute(direct);
    const imgSrcset = firstSrcsetUrl(attr(node, 'srcset') || node.srcset);
    if (imgSrcset) return absolute(imgSrcset);
    const picture = typeof node.closest === 'function' ? node.closest('picture') : null;
    if (picture) {
      for (const source of picture.querySelectorAll('source')) {
        const url = firstSrcsetUrl(attr(source, 'srcset') || source.srcset);
        if (url) return absolute(url);
      }
    }
    return '';
  };

  const image = (node) => {
    const source = imageSource(node);
    const small = node.naturalWidth > 0 && node.naturalWidth < SMALLEST_IMAGE;
    return source && !small ? { k: 'img', src: source, alt: node.alt ?? attr(node, 'alt') } : null;
  };

  const emitImages = (node, found) => {
    for (const img of node.querySelectorAll('img')) {
      const block = image(img);
      if (block) found.push(block);
    }
  };

  const emitFigure = (node, found) => {
    emitImages(node, found);
    for (const caption of node.querySelectorAll('figcaption')) {
      if (isHidden(caption)) continue;
      const runs = inline(caption, {}, []);
      if (runs.length > 0 && caption.textContent.trim()) found.push({ k: 'p', c: runs });
    }
  };

  const hasBlocks = (node) =>
    node.querySelector('p, div, ul, ol, pre, blockquote, table, section, article, figure, picture, h1, h2, h3, h4, h5, h6') !== null;

  const emitList = (node, tag, found) => {
    const items = [...node.children].filter((item) => tagOf(item) === 'LI');
    found.push({ k: tag.toLowerCase(), items: items.map((item) => inline(item, {}, [])) });
  };

  const emitSingleImage = (node, found) => {
    const block = image(node);
    if (block) found.push(block);
  };

  const emitBlock = (child, tag, found) => {
    if (HEADINGS[tag]) return found.push({ k: HEADINGS[tag], c: inline(child, {}, []) });
    if (tag === 'FIGURE') return emitFigure(child, found);
    if (tag === 'PICTURE') return emitImages(child, found);
    if (tag === 'P') {
      emitImages(child, found);
      return found.push({ k: 'p', c: inline(child, {}, []) });
    }
    if (tag === 'IMG') return emitSingleImage(child, found);
    if (tag === 'PRE') return found.push({ k: 'pre', t: child.textContent });
    if (tag === 'BLOCKQUOTE') return found.push({ k: 'quote', c: inline(child, {}, []) });
    if (tag === 'UL' || tag === 'OL') return emitList(child, tag, found);
    if (hasBlocks(child)) return blocks(child, found);
    if (child.textContent.trim()) return found.push({ k: 'p', c: inline(child, {}, []) });
    const picture = child.querySelector('img');
    if (picture) emitSingleImage(picture, found);
  };

  const blocks = (node, found) => {
    for (const child of node.children) {
      const tag = tagOf(child);
      if (!SKIPPED.has(tag) && !isNoise(child) && !isHidden(child)) emitBlock(child, tag, found);
    }
    return found;
  };

  const meta = (selector) => document.querySelector(selector)?.content ?? '';

  const jsonLdItems = () => {
    const items = [];
    for (const script of document.querySelectorAll('script[type="application/ld+json"]')) {
      try {
        const data = JSON.parse(script.textContent || '');
        if (Array.isArray(data)) items.push(...data);
        else if (data && Array.isArray(data['@graph'])) items.push(...data['@graph']);
        else if (data) items.push(data);
      } catch {
        // Ignore malformed JSON-LD blocks.
      }
    }
    return items;
  };

  const namesOf = (value) => {
    if (!value) return [];
    if (typeof value === 'string') return [value.trim()].filter(Boolean);
    if (Array.isArray(value)) return value.flatMap(namesOf);
    if (typeof value.name === 'string') return [value.name.trim()].filter(Boolean);
    return [];
  };

  const ldPublisher = (items) => {
    for (const item of items) {
      const names = namesOf(item?.publisher);
      if (names.length > 0) return names[0];
    }
    return '';
  };

  const ldAuthors = (items) => {
    for (const item of items) {
      const names = namesOf(item?.author);
      if (names.length > 0) return names.join(', ');
    }
    return '';
  };

  const isUrl = (value) => /^https?:\/\//i.test(value.trim());

  const findByline = (items) => {
    const authorMeta = meta('meta[name="author"]').trim();
    if (authorMeta) return authorMeta;
    const articleAuthor = meta('meta[property="article:author"]').trim();
    if (articleAuthor && !isUrl(articleAuthor)) return articleAuthor;
    const fromLd = ldAuthors(items);
    if (fromLd) return fromLd;
    const el = document.querySelector('[rel="author"], [itemprop="author"]');
    return el ? el.textContent.trim() : '';
  };

  const findSite = (items) => {
    const fromMeta = meta('meta[property="og:site_name"]').trim() || meta('meta[name="application-name"]').trim();
    if (fromMeta) return fromMeta;
    const fromLd = ldPublisher(items);
    if (fromLd) return fromLd;
    return (typeof location !== 'undefined' && location.hostname ? location.hostname : '').replace(/^www\./, '');
  };

  const ldItems = jsonLdItems();
  const article = {
    title: meta('meta[property="og:title"]') || document.title,
    byline: findByline(ldItems),
    site: findSite(ldItems),
    blocks: findArticle().flatMap((node) => blocks(node, [])),
  };

  // In pieces, because a console line is not meant to hold a whole article.
  // Plain ASCII first, so a cut cannot land inside a character.
  const text = JSON.stringify(article).replace(
    /[\u0080-\uffff]/g,
    (unit) => `\\u${unit.charCodeAt(0).toString(16).padStart(4, '0')}`,
  );
  const pieces = Math.max(1, Math.ceil(text.length / PIECE));
  for (let index = 0; index < pieces; index += 1) {
    const piece = text.slice(index * PIECE, (index + 1) * PIECE);
    console.debug(`gpui-cef:message:orbit-reader:${NONCE}:${index}:${pieces}:${piece}`);
  }
})();
