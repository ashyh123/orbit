(function(notifyDirty, notifyWatch) {
  'use strict';

  // --- Capture ALL native JS & DOM primitives before any page script runs ---
  // CRITICAL: Do NOT touch document.documentElement or document.body here!
  const call = Function.prototype.call.bind(Function.prototype.call);
  const getOwnPropDesc = Object.getOwnPropertyDescriptor;
  const getProtoOf = Object.getPrototypeOf;
  const jsonParse = JSON.parse;
  const jsonStringify = JSON.stringify;
  const _WeakMap = WeakMap;
  const _Map = Map;
  const _WeakRef = WeakRef;
  const _FinalizationRegistry =
    typeof FinalizationRegistry === 'function' ? FinalizationRegistry : null;
  const _Set = Set;
  const _MutationObserver = MutationObserver;
  const _navigation = typeof navigation !== 'undefined' ? navigation : null;
  const _Event = Event;
  const _InputEvent = typeof InputEvent !== 'undefined' ? InputEvent : null;
  const _MouseEvent = typeof MouseEvent !== 'undefined' ? MouseEvent : null;
  const _PointerEvent = typeof PointerEvent !== 'undefined' ? PointerEvent : null;
  const _Promise = Promise;
  const _queueMicrotask = typeof queueMicrotask === 'function' ? queueMicrotask : null;
  const _parseInt = parseInt;
  const _parseFloat = parseFloat;
  const _isNaN = Number.isNaN;
  const _isFinite = Number.isFinite;
  const mathMax = Math.max;
  const mathMin = Math.min;
  const mathRound = Math.round;
  const mathFloor = Math.floor;

  const arrayIsArray = Array.isArray;
  const arraySlice = Array.prototype.slice;
  const arrayIndexOf = Array.prototype.indexOf;
  const arrayPop = Array.prototype.pop;

  const strToLowerCase = String.prototype.toLowerCase;
  const strSlice = String.prototype.slice;
  const strStartsWith = String.prototype.startsWith;
  const strCharCodeAt = String.prototype.charCodeAt;
  const strTrim = String.prototype.trim;
  const strIndexOf = String.prototype.indexOf;
  const strAt = String.prototype.at;

  const wmGet = WeakMap.prototype.get;
  const wmSet = WeakMap.prototype.set;
  const mapGet = Map.prototype.get;
  const mapSet = Map.prototype.set;
  const mapDelete = Map.prototype.delete;
  const mapClear = Map.prototype.clear;
  const mapForEach = Map.prototype.forEach;
  const getMapSize = findGetter(Map.prototype, 'size');
  const wrDeref = WeakRef.prototype.deref;
  const frRegister = _FinalizationRegistry ? _FinalizationRegistry.prototype.register : null;
  const setHas = Set.prototype.has;
  const setAdd = Set.prototype.add;
  const setClear = Set.prototype.clear;
  const setForEach = Set.prototype.forEach;
  const moObserve = MutationObserver.prototype.observe;
  const moDisconnect = MutationObserver.prototype.disconnect;
  const promiseResolve = _Promise.resolve.bind(_Promise);
  const promiseThen = _Promise.prototype.then;

  const doc = document;
  const win = window;

  function findDesc(obj, prop) {
    let cur = obj;
    while (cur !== null && cur !== undefined) {
      const d = getOwnPropDesc(cur, prop);
      if (d) return d;
      cur = getProtoOf(cur);
    }
    return null;
  }

  function bindGetters(proto, props) {
    const out = {};
    if (!proto) return out;
    for (let i = 0; i < props.length; i++) {
      out[props[i]] = findGetter(proto, props[i]);
    }
    return out;
  }

  function safeGet(getter, obj, fallback) {
    if (!getter || !obj) return fallback;
    try {
      return call(getter, obj);
    } catch (_) {
      return fallback;
    }
  }

  function safeCall(fn, obj, fallback, a, b) {
    if (!fn || !obj) return fallback;
    try {
      return call(fn, obj, a, b);
    } catch (_) {
      return fallback;
    }
  }

  function findGetter(obj, prop) {
    const d = findDesc(obj, prop);
    return d && typeof d.get === 'function' ? d.get : null;
  }

  function findSetter(obj, prop) {
    const d = findDesc(obj, prop);
    return d && typeof d.set === 'function' ? d.set : null;
  }

  // Prototype references
  const DocProto = Document.prototype;
  const NodeProto = Node.prototype;
  const ElProto = Element.prototype;
  const HtmlElProto = HTMLElement.prototype;
  const InputProto = HTMLInputElement.prototype;
  const TextAreaProto = HTMLTextAreaElement.prototype;
  const SelectProto = HTMLSelectElement.prototype;
  const OptionProto = HTMLOptionElement.prototype;
  const ButtonProto = HTMLButtonElement.prototype;
  const AnchorProto = HTMLAnchorElement.prototype;
  const ImageProto = HTMLImageElement.prototype;
  const IFrameProto = HTMLIFrameElement.prototype;
  const ShadowRootProto = typeof ShadowRoot !== 'undefined' ? ShadowRoot.prototype : null;
  const LocationProto = typeof Location !== 'undefined' ? Location.prototype : null;
  const CSSStyleProto = typeof CSSStyleDeclaration !== 'undefined' ? CSSStyleDeclaration.prototype : null;
  const RectProto =
    typeof DOMRectReadOnly !== 'undefined'
      ? DOMRectReadOnly.prototype
      : typeof DOMRect !== 'undefined'
        ? DOMRect.prototype
        : null;
  const HTMLCollProto = typeof HTMLCollection !== 'undefined' ? HTMLCollection.prototype : null;
  const NodeListProto = typeof NodeList !== 'undefined' ? NodeList.prototype : null;
  const RangeProto = typeof Range !== 'undefined' ? Range.prototype : null;
  const SelectionProto = typeof Selection !== 'undefined' ? Selection.prototype : null;

  // Native DOM methods
  const docQuerySelector = DocProto.querySelector;
  const docQuerySelectorAll = DocProto.querySelectorAll;
  const docElementsFromPoint = DocProto.elementsFromPoint;
  const docGetElementById = DocProto.getElementById;
  const docGetElementsByTagName = DocProto ? DocProto.getElementsByTagName : null;
  const docCreateRange = DocProto.createRange;
  const srElementsFromPoint = ShadowRootProto ? ShadowRootProto.elementsFromPoint : null;
  const srGetElementById = ShadowRootProto ? ShadowRootProto.getElementById : null;
  const srQuerySelectorAll = ShadowRootProto ? ShadowRootProto.querySelectorAll : null;
  const rangeSelectNodeContents = RangeProto ? RangeProto.selectNodeContents : null;
  const rangeDeleteContents = RangeProto ? RangeProto.deleteContents : null;
  const selRemoveAllRanges = SelectionProto ? SelectionProto.removeAllRanges : null;
  const selAddRange = SelectionProto ? SelectionProto.addRange : null;
  const winGetSelection =
    (typeof Window !== 'undefined' && Window.prototype.getSelection) || win.getSelection;

  const elGetBoundingClientRect = ElProto.getBoundingClientRect;
  const elGetAttribute = ElProto.getAttribute;
  const elSetAttribute = ElProto.setAttribute;
  const elRemoveAttribute = ElProto.removeAttribute;
  const elHasAttribute = ElProto.hasAttribute;
  const elScrollIntoView = ElProto.scrollIntoView;
  const elClosest = ElProto.closest;
  const elQuerySelector = ElProto.querySelector;
  const nodeContains = NodeProto.contains;
  const nodeGetRootNode = NodeProto.getRootNode;

  const htmlFocus = HtmlElProto.focus;
  const htmlClick = HtmlElProto.click;
  const etAddEventListener = EventTarget.prototype.addEventListener;
  const etRemoveEventListener = EventTarget.prototype.removeEventListener;
  const etDispatchEvent = EventTarget.prototype.dispatchEvent;
  const winGetComputedStyle =
    (typeof Window !== 'undefined' && Window.prototype.getComputedStyle) || win.getComputedStyle;
  const cssGetPropertyValue = CSSStyleProto ? CSSStyleProto.getPropertyValue : null;

  // Native DOM getters / setters
  const {
    tagName: getTagName, id: getElId, children: getElChildren,
    shadowRoot: getShadowRoot, scrollHeight: getElScrollHeight,
  } = bindGetters(ElProto, ['tagName', 'id', 'children', 'shadowRoot', 'scrollHeight']);

  const {
    nodeType: getNodeType, parentNode: getParentNode, textContent: getTextContent,
    firstChild: getFirstChild, nextSibling: getNextSibling,
    isConnected: getIsConnected, ownerDocument: getOwnerDocument,
  } = bindGetters(NodeProto, [
    'nodeType', 'parentNode', 'textContent', 'firstChild',
    'nextSibling', 'isConnected', 'ownerDocument',
  ]);
  const setTextContent = findSetter(NodeProto, 'textContent');

  const { host: getSrHost, children: getSrChildren } = bindGetters(ShadowRootProto, ['host', 'children']);

  const {
    title: getDocTitle, body: getDocBody, documentElement: getDocElement,
    URL: getDocURL, defaultView: getDocDefaultView,
  } = bindGetters(DocProto, ['title', 'body', 'documentElement', 'URL', 'defaultView']);
  const getLocationHref = LocationProto ? findGetter(LocationProto, 'href') : null;
  const getDocActiveElement = findGetter(DocProto, 'activeElement');
  const getSrActiveElement = ShadowRootProto ? findGetter(ShadowRootProto, 'activeElement') : null;

  const { innerHeight: getWinInnerHeight, scrollY: getWinScrollY } = bindGetters(win, ['innerHeight', 'scrollY']);

  const {
    hidden: getHtmlHidden, title: getHtmlTitle,
    isContentEditable: getIsContentEditable, innerText: getInnerText,
  } = bindGetters(HtmlElProto, ['hidden', 'title', 'isContentEditable', 'innerText']);

  const {
    value: getInputValue, type: getInputType, multiple: getInputMultiple,
    checked: getInputChecked, disabled: getInputDisabled, required: getInputRequired,
    placeholder: getInputPlaceholder, labels: getInputLabels,
  } = bindGetters(InputProto, ['value', 'type', 'multiple', 'checked', 'disabled', 'required', 'placeholder', 'labels']);
  const setInputValue = findSetter(InputProto, 'value');

  const {
    value: getTextAreaValue, disabled: getTextAreaDisabled, required: getTextAreaRequired,
    placeholder: getTextAreaPlaceholder, labels: getTextAreaLabels,
  } = bindGetters(TextAreaProto, ['value', 'disabled', 'required', 'placeholder', 'labels']);
  const setTextAreaValue = findSetter(TextAreaProto, 'value');

  const {
    value: getSelectValue, multiple: getSelectMultiple, disabled: getSelectDisabled,
    required: getSelectRequired, options: getSelectOptions,
    selectedIndex: getSelectSelectedIndex, labels: getSelectLabels,
  } = bindGetters(SelectProto, ['value', 'multiple', 'disabled', 'required', 'options', 'selectedIndex', 'labels']);
  const setSelectValue = findSetter(SelectProto, 'value');

  const {
    value: getOptionValue, label: getOptionLabel, text: getOptionText,
    selected: getOptionSelected, disabled: getOptionDisabled,
  } = bindGetters(OptionProto, ['value', 'label', 'text', 'selected', 'disabled']);
  const setOptionSelected = findSetter(OptionProto, 'selected');

  const getButtonDisabled = findGetter(ButtonProto, 'disabled');
  const getAnchorHref = findGetter(AnchorProto, 'href');
  const getImageAlt = findGetter(ImageProto, 'alt');
  const { src: getIFrameSrc, contentDocument: getIFrameContentDocument } = bindGetters(IFrameProto, ['src', 'contentDocument']);

  const {
    left: getRectLeft, top: getRectTop, bottom: getRectBottom,
    width: getRectWidth, height: getRectHeight,
  } = bindGetters(RectProto, ['left', 'top', 'bottom', 'width', 'height']);

  const getHtmlCollLength = HTMLCollProto ? findGetter(HTMLCollProto, 'length') : null;
  const getNodeListLength = NodeListProto ? findGetter(NodeListProto, 'length') : null;

  // --- Static role sets (built at init time while intrinsics are pristine) ---
  const SKIP_TAGS = new _Set([
    'SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'META', 'LINK', 'TITLE',
    'DEFS', 'CLIPPATH', 'LINEARGRADIENT', 'RADIALGRADIENT', 'STOP', 'MASK', 'FILTER', 'SYMBOL',
  ]);

  const TX_TYPE_UNSUPPORTED_INPUT_TYPES = new _Set([
    'file', 'date', 'time', 'datetime-local', 'month', 'week', 'color',
    'range', 'checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'hidden',
  ]);

  const INTERACTIVE_ROLE_LIST = [
    'button', 'link', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox',
    'listbox', 'option', 'menuitem', 'menuitemcheckbox', 'menuitemradio',
    'slider', 'spinbutton', 'switch', 'tab', 'treeitem',
    'DisclosureTriangle', 'ColorWell',
  ];
  const CONTENT_ROLE_LIST = [
    'heading', 'paragraph', 'listitem', 'article', 'region', 'main',
    'navigation', 'banner', 'contentinfo', 'complementary', 'form', 'dialog',
    'alertdialog', 'alert', 'status', 'image', 'img', 'cell',
    'columnheader', 'rowheader',
  ];

  const INTERACTIVE_ROLES = new _Set(INTERACTIVE_ROLE_LIST);
  const CONTENT_ROLES = new _Set(CONTENT_ROLE_LIST);
  const HAS_VALUE_ROLES = new _Set(['textbox', 'searchbox', 'combobox', 'slider', 'spinbutton']);
  const KNOWN_ARIA_ROLES = new _Set(
    INTERACTIVE_ROLE_LIST.slice(0, -2).concat(CONTENT_ROLE_LIST)
  );

  const MAX_NAME_LEN = 200;
  const MAX_VALUE_LEN = 500;

  // --- Private stable node registry ---
  const nodeToId = new _WeakMap();
  const idToRef = new _Map();
  let nextId = 1;

  const REF_SWEEP_THRESHOLD = 1024;
  const REF_SWEEP_INTERVAL = 256;
  let assignsSinceSweep = 0;

  const refFinalizer = _FinalizationRegistry
    ? new _FinalizationRegistry(function(id) {
        const ref = call(mapGet, idToRef, id);
        if (!ref || !call(wrDeref, ref)) {
          call(mapDelete, idToRef, id);
        }
      })
    : null;

  function sweepDeadRefs() {
    assignsSinceSweep = 0;
    const staleIds = [];
    call(mapForEach, idToRef, function(ref, id) {
      const el = call(wrDeref, ref);
      if (!el || !isElConnected(el)) {
        staleIds[staleIds.length] = id;
      }
    });
    for (let i = 0; i < staleIds.length; i++) {
      call(mapDelete, idToRef, staleIds[i]);
    }
  }

  function maybeSweepRefs() {
    assignsSinceSweep++;
    if (assignsSinceSweep < REF_SWEEP_INTERVAL) return;
    const size = getMapSize ? call(getMapSize, idToRef) : idToRef.size;
    if (size >= REF_SWEEP_THRESHOLD) {
      sweepDeadRefs();
    } else {
      assignsSinceSweep = 0;
    }
  }

  function getOrAssignId(el) {
    let id = call(wmGet, nodeToId, el);
    if (id === undefined) {
      id = nextId++;
      call(wmSet, nodeToId, el, id);
      call(mapSet, idToRef, id, new _WeakRef(el));
      if (refFinalizer && frRegister) {
        try {
          call(frRegister, refFinalizer, el, id);
        } catch (_) {}
      }
      maybeSweepRefs();
    } else if (!call(mapGet, idToRef, id)) {
      call(mapSet, idToRef, id, new _WeakRef(el));
    }
    return id;
  }

  function isElConnected(el) {
    return !!safeGet(getIsConnected, el, false);
  }

  function lookupNode(id) {
    if (typeof id !== 'number' || !_isFinite(id)) return null;
    const ref = call(mapGet, idToRef, id);
    if (!ref) return null;
    const el = call(wrDeref, ref);
    if (!el || !isElConnected(el)) {
      call(mapDelete, idToRef, id);
      return null;
    }
    return el;
  }

  // --- Lazy debounced dirty notification & lifecycle teardown ---
  let dirtyInstalled = false;
  let dirtyPending = false;
  let dirtyObserver = null;
  let teardownHookInstalled = false;
  const DIRTY_LISTENER_OPTS = { passive: true, capture: true };
  const PAGEHIDE_LISTENER_OPTS = { capture: true };

  function scheduleDirty() {
    if (!dirtyInstalled || dirtyPending) return;
    dirtyPending = true;
    const flush = function() {
      dirtyPending = false;
      if (!dirtyInstalled) return;
      try {
        if (typeof notifyDirty === 'function') notifyDirty();
      } catch (_) {}
    };
    if (_queueMicrotask) {
      _queueMicrotask(flush);
    } else {
      call(promiseThen, promiseResolve(undefined), flush);
    }
  }

  function teardownDirtyObservers() {
    if (!dirtyInstalled) return;
    dirtyInstalled = false;
    dirtyPending = false;
    if (dirtyObserver) {
      safeCall(moDisconnect, dirtyObserver, undefined);
      dirtyObserver = null;
    }
    try {
      call(etRemoveEventListener, win, 'scroll', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
    try {
      call(etRemoveEventListener, win, 'resize', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
    try {
      call(etRemoveEventListener, doc, 'input', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
    try {
      call(etRemoveEventListener, doc, 'change', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
  }

  function onPageHide() {
    teardownAll();
  }

  function ensureTeardownHook() {
    if (teardownHookInstalled) return;
    teardownHookInstalled = true;
    try {
      call(etAddEventListener, win, 'pagehide', onPageHide, PAGEHIDE_LISTENER_OPTS);
    } catch (_) {}
  }

  function ensureDirtyObservers() {
    if (dirtyInstalled) return;
    const root = getDocElement ? call(getDocElement, doc) : null;
    if (!root) return;
    dirtyInstalled = true;
    ensureTeardownHook();
    try {
      const obs = new _MutationObserver(scheduleDirty);
      call(moObserve, obs, root, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
      });
      dirtyObserver = obs;
    } catch (_) {}
    try {
      call(etAddEventListener, win, 'scroll', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
    try {
      call(etAddEventListener, win, 'resize', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
    try {
      call(etAddEventListener, doc, 'input', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
    try {
      call(etAddEventListener, doc, 'change', scheduleDirty, DIRTY_LISTENER_OPTS);
    } catch (_) {}
  }

  // --- Tamper-proof string & DOM helpers ---
  function isSpaceCode(c) {
    return c === 32 || c === 9 || c === 10 || c === 13 || c === 12 || c === 11 || c === 160;
  }

  function collapseWS(str) {
    if (typeof str !== 'string' || str.length === 0) return '';
    let out = '';
    let inSpace = true;
    for (let i = 0; i < str.length; i++) {
      const c = call(strCharCodeAt, str, i);
      if (isSpaceCode(c)) {
        if (!inSpace) {
          out += ' ';
          inSpace = true;
        }
      } else {
        out += str[i];
        inSpace = false;
      }
    }
    if (out.length > 0 && out[out.length - 1] === ' ') {
      out = call(strSlice, out, 0, out.length - 1);
    }
    return out;
  }

  function splitWS(str) {
    const tokens = [];
    if (typeof str !== 'string' || str.length === 0) return tokens;
    let start = -1;
    for (let i = 0; i < str.length; i++) {
      const c = call(strCharCodeAt, str, i);
      if (isSpaceCode(c)) {
        if (start !== -1) {
          tokens[tokens.length] = call(strSlice, str, start, i);
          start = -1;
        }
      } else if (start === -1) {
        start = i;
      }
    }
    if (start !== -1) {
      tokens[tokens.length] = call(strSlice, str, start, str.length);
    }
    return tokens;
  }

  function lower(str) {
    return typeof str === 'string' ? call(strToLowerCase, str) : '';
  }

  function truncate(str, maxLen) {
    if (typeof str !== 'string') return '';
    return str.length > maxLen ? call(strSlice, str, 0, maxLen) : str;
  }

  function getTag(el) {
    return safeGet(getTagName, el, '');
  }

  function getAttr(el, name) {
    return safeCall(elGetAttribute, el, null, name);
  }

  function hasAttr(el, name) {
    return !!safeCall(elHasAttribute, el, false, name);
  }

  function getRect(el) {
    const r = call(elGetBoundingClientRect, el);
    return {
      left: getRectLeft ? call(getRectLeft, r) : r.left,
      top: getRectTop ? call(getRectTop, r) : r.top,
      bottom: getRectBottom ? call(getRectBottom, r) : r.bottom,
      width: getRectWidth ? call(getRectWidth, r) : r.width,
      height: getRectHeight ? call(getRectHeight, r) : r.height,
    };
  }

  function getStyleProp(style, prop) {
    if (!style) return '';
    try {
      if (cssGetPropertyValue) {
        return call(cssGetPropertyValue, style, prop);
      }
      return typeof style[prop] === 'string' ? style[prop] : '';
    } catch (_) {
      return '';
    }
  }

  function getOwnerDoc(el) {
    if (!el) return doc;
    try {
      return (getOwnerDocument ? call(getOwnerDocument, el) : el.ownerDocument) || doc;
    } catch {
      // Fall back to main document if node is detached or cross-origin.
      return doc;
    }
  }

  function getOwnerWin(el) {
    try {
      const d = getOwnerDoc(el);
      return (d && getDocDefaultView ? call(getDocDefaultView, d) : d?.defaultView) || win;
    } catch {
      // Fall back to main window when defaultView cannot be read.
      return win;
    }
  }

  function getElComputedStyle(el, elWin) {
    const targetWin = elWin || getOwnerWin(el);
    try {
      return call(winGetComputedStyle, targetWin, el);
    } catch {
      // Cross-realm getComputedStyle failed; try realm method next.
    }
    try {
      if (targetWin && typeof targetWin.getComputedStyle === 'function') {
        return targetWin.getComputedStyle(el);
      }
    } catch {
      // Realm getComputedStyle unavailable; fall back to main window.
    }
    try {
      return call(winGetComputedStyle, win, el);
    } catch {
      // Style cannot be computed for detached or inaccessible elements.
      return null;
    }
  }

  function getAccessibleIframeDoc(iframeEl) {
    try {
      const childDoc = getIFrameContentDocument
        ? call(getIFrameContentDocument, iframeEl)
        : iframeEl.contentDocument;
      if (!childDoc) return null;
      // Probe access to ensure same-origin accessibility
      const root = getDocElement ? call(getDocElement, childDoc) : childDoc.documentElement;
      return root ? childDoc : null;
    } catch {
      // Cross-origin iframe throws SecurityError when accessing contentDocument.
      return null;
    }
  }

  function getFrameOffsetForElement(el) {
    let ox = 0;
    let oy = 0;
    let curWin = getOwnerWin(el);
    let guard = 0;
    while (curWin && curWin !== win && guard < 32) {
      guard++;
      let frameEl = null;
      try {
        frameEl = curWin.frameElement;
      } catch {
        // Cross-origin frame boundary; stop accumulating parent offsets.
        break;
      }
      if (!frameEl) break;
      try {
        const fr = getRect(frameEl);
        ox += fr.left;
        oy += fr.top;
      } catch {
        // Frame bounding rect unavailable; stop accumulating parent offsets.
        break;
      }
      const parentWin = getOwnerWin(frameEl);
      if (!parentWin || parentWin === curWin) break;
      curWin = parentWin;
    }
    return { x: ox, y: oy };
  }

  function readEditableText(el) {
    let raw = '';
    try {
      raw = (getInnerText ? call(getInnerText, el) : el.innerText) || '';
    } catch (_) {}
    if (!raw) {
      try {
        raw = (getTextContent ? call(getTextContent, el) : el.textContent) || '';
      } catch (_) {}
    }
    return call(strTrim, raw);
  }

  function collLength(coll) {
    if (!coll) return 0;
    try {
      if (getHtmlCollLength) return call(getHtmlCollLength, coll);
    } catch (_) {}
    try {
      if (getNodeListLength) return call(getNodeListLength, coll);
    } catch (_) {}
    return coll.length || 0;
  }

  function isSecretField(el, tag) {
    if (tag !== 'INPUT' && tag !== 'TEXTAREA') return false;
    if (tag === 'INPUT') {
      const t = lower(getAttr(el, 'type') || (getInputType ? call(getInputType, el) : ''));
      if (t === 'password') return true;
    }
    const ac = getAttr(el, 'autocomplete');
    if (ac) {
      const tokens = splitWS(lower(ac));
      for (let i = 0; i < tokens.length; i++) {
        const tok = tokens[i];
        if (
          call(strStartsWith, tok, 'cc-') ||
          tok === 'one-time-code' ||
          tok === 'current-password' ||
          tok === 'new-password'
        ) {
          return true;
        }
      }
    }
    return false;
  }

  function isEditable(el) {
    return !!safeGet(getIsContentEditable, el, false);
  }

  function computeRole(el, tag) {
    const explicitAttr = getAttr(el, 'role');
    if (explicitAttr) {
      const tokens = splitWS(lower(explicitAttr));
      for (let i = 0; i < tokens.length; i++) {
        const r = tokens[i];
        if (r === 'none' || r === 'presentation') return null;
        if (call(setHas, KNOWN_ARIA_ROLES, r)) return r;
      }
    }

    if (tag === 'A') {
      return hasAttr(el, 'href') ? 'link' : null;
    }
    if (tag === 'BUTTON' || tag === 'SUMMARY') return 'button';
    if (tag === 'INPUT') {
      const t = lower(getAttr(el, 'type') || 'text');
      if (t === 'hidden') return null;
      if (t === 'button' || t === 'submit' || t === 'reset' || t === 'image' || t === 'file') {
        return 'button';
      }
      if (t === 'checkbox') return 'checkbox';
      if (t === 'radio') return 'radio';
      if (t === 'range') return 'slider';
      if (t === 'number') return 'spinbutton';
      if (t === 'search') return 'searchbox';
      return 'textbox';
    }
    if (tag === 'TEXTAREA') return 'textbox';
    if (tag === 'SELECT') {
      try {
        return getSelectMultiple && call(getSelectMultiple, el) ? 'listbox' : 'combobox';
      } catch (_) {
        return 'combobox';
      }
    }
    if (tag === 'OPTION') return 'option';
    if (
      tag === 'H1' ||
      tag === 'H2' ||
      tag === 'H3' ||
      tag === 'H4' ||
      tag === 'H5' ||
      tag === 'H6'
    ) {
      return 'heading';
    }
    if (tag === 'P') return 'paragraph';
    if (tag === 'LI') return 'listitem';
    if (tag === 'IMG') {
      const alt = getAttr(el, 'alt');
      if (alt === '') return null;
      if (alt || getAttr(el, 'aria-label') || getAttr(el, 'title')) return 'img';
      return null;
    }
    if (tag === 'DIALOG') return 'dialog';
    if (tag === 'ARTICLE') return 'article';
    if (tag === 'MAIN') return 'main';
    if (tag === 'NAV') return 'navigation';
    if (tag === 'HEADER') return 'banner';
    if (tag === 'FOOTER') return 'contentinfo';
    if (tag === 'ASIDE') return 'complementary';
    if (tag === 'FORM') {
      if (getAttr(el, 'aria-label') || getAttr(el, 'aria-labelledby')) return 'form';
      return null;
    }
    if (tag === 'TD') return 'cell';
    if (tag === 'TH') return 'columnheader';

    if (isEditable(el)) {
      const parent = getParentNode ? call(getParentNode, el) : null;
      if (!parent || !isEditable(parent)) return 'textbox';
    }
    return null;
  }

  function getElementByIdInRoot(el, id) {
    try {
      const root = nodeGetRootNode ? call(nodeGetRootNode, el) : doc;
      if (root && root !== doc && srGetElementById) {
        const found = call(srGetElementById, root, id);
        if (found) return found;
      }
    } catch (_) {}
    const ownerDoc = getOwnerDoc(el);
    if (ownerDoc && ownerDoc !== doc) {
      try {
        const found = call(docGetElementById, ownerDoc, id);
        if (found) return found;
      } catch (_) {}
    }
    try {
      return call(docGetElementById, doc, id);
    } catch (_) {
      return null;
    }
  }

  function computeName(el, tag, role, secret) {
    // 1. aria-label
    const ariaLabel = getAttr(el, 'aria-label');
    if (ariaLabel) {
      const cleaned = collapseWS(ariaLabel);
      if (cleaned) return truncate(cleaned, MAX_NAME_LEN);
    }

    // 2. aria-labelledby
    const labelledBy = getAttr(el, 'aria-labelledby');
    if (labelledBy) {
      const ids = splitWS(labelledBy);
      let combined = '';
      for (let i = 0; i < ids.length; i++) {
        const target = getElementByIdInRoot(el, ids[i]);
        if (target && getTextContent) {
          const t = collapseWS(call(getTextContent, target) || '');
          if (t) combined = combined ? combined + ' ' + t : t;
        }
      }
      if (combined) return truncate(combined, MAX_NAME_LEN);
    }

    // 3. <label for="id"> or enclosing <label>
    let labels = null;
    try {
      if (tag === 'INPUT' && getInputLabels) labels = call(getInputLabels, el);
      else if (tag === 'TEXTAREA' && getTextAreaLabels) labels = call(getTextAreaLabels, el);
      else if (tag === 'SELECT' && getSelectLabels) labels = call(getSelectLabels, el);
    } catch (_) {}
    if (labels) {
      const len = collLength(labels);
      let combined = '';
      for (let i = 0; i < len; i++) {
        const lbl = labels[i];
        if (lbl && getTextContent) {
          const t = collapseWS(call(getTextContent, lbl) || '');
          if (t) combined = combined ? combined + ' ' + t : t;
        }
      }
      if (combined) return truncate(combined, MAX_NAME_LEN);
    } else if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
      try {
        const enclosing = call(elClosest, el, 'label');
        if (enclosing && getTextContent) {
          const t = collapseWS(call(getTextContent, enclosing) || '');
          if (t) return truncate(t, MAX_NAME_LEN);
        }
      } catch (_) {}
    }

    // 4. placeholder / alt / title
    if (tag === 'INPUT' && getInputPlaceholder) {
      try {
        const ph = collapseWS(call(getInputPlaceholder, el) || '');
        if (ph) return truncate(ph, MAX_NAME_LEN);
      } catch (_) {}
    } else if (tag === 'TEXTAREA' && getTextAreaPlaceholder) {
      try {
        const ph = collapseWS(call(getTextAreaPlaceholder, el) || '');
        if (ph) return truncate(ph, MAX_NAME_LEN);
      } catch (_) {}
    } else if (tag === 'IMG' && getImageAlt) {
      try {
        const alt = collapseWS(call(getImageAlt, el) || '');
        if (alt) return truncate(alt, MAX_NAME_LEN);
      } catch (_) {}
    }

    // HTMLElement.prototype.title throws "Illegal invocation" on SVG/MathML elements.
    const titleAttr = getAttr(el, 'title') || safeStringGetter(getHtmlTitle, el);
    if (titleAttr) {
      const t = collapseWS(titleAttr);
      if (t) return truncate(t, MAX_NAME_LEN);
    }

    // 5. Button-like <input> value
    if (tag === 'INPUT' && role === 'button' && !secret) {
      try {
        const v = collapseWS(call(getInputValue, el) || '');
        if (v) return truncate(v, MAX_NAME_LEN);
      } catch (_) {}
    }

    // 6. <option> label / text
    if (tag === 'OPTION') {
      try {
        const lbl = collapseWS(
          (getOptionLabel ? call(getOptionLabel, el) : '') ||
            (getOptionText ? call(getOptionText, el) : '') ||
            ''
        );
        if (lbl) return truncate(lbl, MAX_NAME_LEN);
      } catch (_) {}
    }

    // 7. Name from content (skip for form inputs / selects whose textContent is all options)
    if (tag !== 'INPUT' && tag !== 'TEXTAREA' && tag !== 'SELECT' && getTextContent) {
      try {
        let text;
        if (call(setHas, OWN_TEXT_NAME_ROLES, role)) {
          text = ownTextName(el);
        } else if (call(setHas, WRAPPER_TEXT_ROLES, role)) {
          // A paragraph or list item that only wraps a link or button would
          // say the same words twice; prose with an inline link keeps it all.
          text = ownTextName(el) ? nameFromContent(el) : '';
        } else {
          text = nameFromContent(el);
        }
        if (text) return truncate(text, MAX_NAME_LEN);
      } catch (_) {}
    }

    return '';
  }

  // Descendants whose contribution to an accessible name differs from their
  // textContent: replaced or labelled content (img alt, svg <title>,
  // aria-label) and content left out of the accessibility tree.
  const NAME_CONTENT_SPECIAL =
    'img,svg,[aria-label],[aria-hidden="true"],[hidden],script,style,noscript,template';
  const NAME_CONTENT_SKIP_TAGS = new _Set(['script', 'style', 'noscript', 'template']);
  const NAME_CONTENT_MAX_NODES = 2000;

  // Accessible name from an element's content (accname "name from content"):
  // text, plus the alt of descendant images, the <title> of descendant SVGs and
  // the aria-label of labelled descendants, skipping aria-hidden / hidden
  // subtrees. Falls back to the native textContent when nothing special is
  // inside, which keeps the common case as fast as before.
  // Containers named from all their text repeat every child line under them
  // (a card's title, body and footer, then each again). Like the browser's
  // own accessibility tree, they get only the text no emitted descendant
  // already shows.
  const OWN_TEXT_NAME_ROLES = new _Set([
    'article', 'region', 'main', 'navigation', 'banner', 'contentinfo', 'complementary',
  ]);
  const WRAPPER_TEXT_ROLES = new _Set(['paragraph', 'listitem']);

  function ownTextName(el) {
    const state = { out: '', budget: NAME_CONTENT_MAX_NODES, ownOnly: true };
    appendNameFromContent(el, state);
    return collapseWS(state.out);
  }

  function nameFromContent(el) {
    let special = null;
    if (elQuerySelector && getFirstChild && getNextSibling) {
      try {
        special = call(elQuerySelector, el, NAME_CONTENT_SPECIAL);
      } catch (_) {}
    }
    if (!special) return collapseWS(call(getTextContent, el) || '');
    const state = { out: '', budget: NAME_CONTENT_MAX_NODES };
    appendNameFromContent(el, state);
    return collapseWS(state.out);
  }

  function appendNameFromContent(node, state) {
    let child = call(getFirstChild, node);
    while (child) {
      if (state.budget-- <= 0 || state.out.length > MAX_NAME_LEN * 2) return;
      const type = call(getNodeType, child);
      if (type === 3) {
        state.out += call(getTextContent, child) || '';
      } else if (type === 1) {
        appendElementName(child, state);
      }
      child = call(getNextSibling, child);
    }
  }

  function appendElementName(el, state) {
    const tag = lower(getTag(el));
    if (call(setHas, NAME_CONTENT_SKIP_TAGS, tag)) return;
    if (getAttr(el, 'aria-hidden') === 'true' || hasAttr(el, 'hidden')) return;
    if (state.ownOnly) {
      const role = computeRole(el, getTag(el));
      if (role !== null && (call(setHas, INTERACTIVE_ROLES, role) || call(setHas, CONTENT_ROLES, role))) {
        return;
      }
    }
    const label = collapseWS(getAttr(el, 'aria-label') || '');
    if (label) {
      state.out += ' ' + label + ' ';
      return;
    }
    if (tag === 'img') {
      // alt="" marks a decorative image; a missing alt falls back to title.
      const alt = getAttr(el, 'alt');
      const text = alt !== null ? alt : getAttr(el, 'title') || '';
      if (text) state.out += ' ' + text + ' ';
      return;
    }
    if (tag === 'svg') {
      const kids = getElChildren ? call(getElChildren, el) : null;
      const len = collLength(kids);
      for (let i = 0; i < len; i++) {
        if (lower(getTag(kids[i])) !== 'title') continue;
        const title = collapseWS(call(getTextContent, kids[i]) || '');
        if (title) {
          state.out += ' ' + title + ' ';
          return;
        }
      }
    }
    appendNameFromContent(el, state);
  }

  function computeValue(el, tag, role, secret) {
    if (secret) return '[hidden]';
    if (!call(setHas, HAS_VALUE_ROLES, role)) return null;

    if (tag === 'INPUT') {
      try {
        return truncate(call(getInputValue, el) || '', MAX_VALUE_LEN);
      } catch (_) {
        return null;
      }
    }
    if (tag === 'TEXTAREA') {
      try {
        return truncate(call(getTextAreaValue, el) || '', MAX_VALUE_LEN);
      } catch (_) {
        return null;
      }
    }
    if (tag === 'SELECT') {
      try {
        const opts = getSelectOptions ? call(getSelectOptions, el) : null;
        const idx = getSelectSelectedIndex ? call(getSelectSelectedIndex, el) : -1;
        if (opts && idx >= 0 && idx < collLength(opts)) {
          const opt = opts[idx];
          const lbl = collapseWS(
            (getOptionLabel ? call(getOptionLabel, opt) : '') ||
              (getOptionText ? call(getOptionText, opt) : '') ||
              (getOptionValue ? call(getOptionValue, opt) : '')
          );
          return truncate(lbl, MAX_VALUE_LEN);
        }
        return truncate(call(getSelectValue, el) || '', MAX_VALUE_LEN);
      } catch (_) {
        return null;
      }
    }
    if (role === 'slider' || role === 'spinbutton') {
      const vt = getAttr(el, 'aria-valuetext') || getAttr(el, 'aria-valuenow');
      return vt !== null ? truncate(vt, MAX_VALUE_LEN) : null;
    }
    if (isEditable(el) && getTextContent) {
      try {
        return truncate(collapseWS(call(getTextContent, el) || ''), MAX_VALUE_LEN);
      } catch (_) {
        return null;
      }
    }
    return null;
  }

  function computeLevel(el, tag, role) {
    if (role !== 'heading') return null;
    if (tag.length === 2 && tag[0] === 'H') {
      const n = _parseInt(tag[1], 10);
      if (n >= 1 && n <= 6) return n;
    }
    const ariaLevel = getAttr(el, 'aria-level');
    if (ariaLevel) {
      const n = _parseInt(ariaLevel, 10);
      if (!_isNaN(n) && n >= 1 && n <= 6) return n;
    }
    return null;
  }

  function computeChecked(el, tag, role) {
    if (role !== 'checkbox' && role !== 'radio' && role !== 'switch') return null;
    if (tag === 'INPUT' && getInputChecked) {
      try {
        return !!call(getInputChecked, el);
      } catch (_) {}
    }
    const ac = getAttr(el, 'aria-checked');
    if (ac === 'true') return true;
    if (ac === 'false') return false;
    return null;
  }

  function computeSelected(el, tag, role) {
    if (role !== 'option' && role !== 'tab' && role !== 'treeitem') return null;
    if (tag === 'OPTION' && getOptionSelected) {
      try {
        return !!call(getOptionSelected, el);
      } catch (_) {}
    }
    const as = getAttr(el, 'aria-selected');
    if (as === 'true') return true;
    if (as === 'false') return false;
    return null;
  }

  function computeExpanded(el) {
    const ae = getAttr(el, 'aria-expanded');
    if (ae === 'true') return true;
    if (ae === 'false') return false;
    return null;
  }

  function computeDisabled(el, tag) {
    try {
      if (tag === 'INPUT' && getInputDisabled && call(getInputDisabled, el)) return true;
      if (tag === 'TEXTAREA' && getTextAreaDisabled && call(getTextAreaDisabled, el)) return true;
      if (tag === 'SELECT' && getSelectDisabled && call(getSelectDisabled, el)) return true;
      if (tag === 'OPTION' && getOptionDisabled && call(getOptionDisabled, el)) return true;
      if (tag === 'BUTTON' && getButtonDisabled && call(getButtonDisabled, el)) return true;
    } catch (_) {
      // Ignore native getter errors on custom or detached nodes; fall back to aria-disabled.
    }
    return getAttr(el, 'aria-disabled') === 'true';
  }

  function computeRequired(el, tag) {
    try {
      if (tag === 'INPUT' && getInputRequired && call(getInputRequired, el)) return true;
      if (tag === 'TEXTAREA' && getTextAreaRequired && call(getTextAreaRequired, el)) return true;
      if (tag === 'SELECT' && getSelectRequired && call(getSelectRequired, el)) return true;
    } catch (_) {
      // Ignore native getter errors on custom or detached nodes; fall back to aria-required.
    }
    return getAttr(el, 'aria-required') === 'true';
  }

  function isContainedAcrossShadows(ancestor, descendant) {
    if (!ancestor || !descendant) return false;
    if (ancestor === descendant) return true;
    try {
      if (call(nodeContains, ancestor, descendant)) return true;
    } catch (_) {}
    let cur = descendant;
    let guard = 0;
    while (cur && guard < 128) {
      guard++;
      if (cur === ancestor) return true;
      let next = null;
      try {
        next = getParentNode ? call(getParentNode, cur) : null;
      } catch (_) {}
      if (!next && getSrHost) {
        try {
          next = call(getSrHost, cur);
        } catch (_) {}
      }
      cur = next;
    }
    return false;
  }

  function describeCover(el) {
    const tag = lower(getTag(el) || 'element');
    let id = '';
    try {
      id = getElId ? call(getElId, el) || '' : '';
    } catch (_) {}
    let text = '';
    try {
      text = getTextContent ? truncate(collapseWS(call(getTextContent, el) || ''), 40) : '';
    } catch (_) {}
    let desc = tag;
    if (id) desc += '#' + id;
    if (text) desc += ' "' + text + '"';
    return desc;
  }

  function getDocRootElement(targetDoc) {
    if (!targetDoc) return null;
    return (
      (getDocBody ? call(getDocBody, targetDoc) : targetDoc.body) ||
      (getDocElement ? call(getDocElement, targetDoc) : targetDoc.documentElement) ||
      null
    );
  }

  function pushCollectionReverse(stack, coll) {
    if (!coll) return;
    const len = collLength(coll);
    for (let i = len - 1; i >= 0; i--) {
      if (coll[i]) stack[stack.length] = coll[i];
    }
  }

  function getElChildrenSafe(el) {
    try {
      return getElChildren ? call(getElChildren, el) : null;
    } catch (_) {
      // Ignore children getter failures on non-standard or detached nodes.
      return null;
    }
  }

  function getShadowRootSafe(el) {
    try {
      return getShadowRoot ? call(getShadowRoot, el) : null;
    } catch (_) {
      // Ignore shadowRoot getter failures on elements without open shadow roots.
      return null;
    }
  }

  function getShadowChildrenSafe(sr) {
    try {
      return getSrChildren ? call(getSrChildren, sr) : null;
    } catch (_) {
      // Ignore shadowRoot children getter failures on detached shadow trees.
      return null;
    }
  }

  function pushChildrenAndShadow(stack, el) {
    pushCollectionReverse(stack, getElChildrenSafe(el));
    const sr = getShadowRootSafe(el);
    if (sr) {
      pushCollectionReverse(stack, getShadowChildrenSafe(sr));
    }
  }

  function isHtmlHiddenSafe(el) {
    try {
      return !!(getHtmlHidden && call(getHtmlHidden, el));
    } catch (_) {
      // Non-HTMLElement nodes (e.g. SVG) may throw on HTMLElement.prototype.hidden.
      return false;
    }
  }

  function isExtractNodeHidden(el, ownerWin) {
    if (hasAttr(el, 'hidden') || isHtmlHiddenSafe(el)) return true;
    if (getAttr(el, 'aria-hidden') === 'true') return true;
    const cStyle = getElComputedStyle(el, ownerWin);
    if (!cStyle) return false;
    const disp = getStyleProp(cStyle, 'display');
    if (disp === 'none') return true;
    const vis = getStyleProp(cStyle, 'visibility');
    return vis === 'hidden' || vis === 'collapse';
  }

  function recordVisibleIframe(el, baseX, baseY, depth, iframes) {
    try {
      const cr = getRect(el);
      if (cr.width <= 0 || cr.height <= 0) return;
      const accX = baseX + cr.left;
      const accY = baseY + cr.top;
      const cSrc = (getIFrameSrc ? call(getIFrameSrc, el) : '') || getAttr(el, 'src') || '';
      iframes[iframes.length] = {
        src: cSrc,
        x: accX,
        y: accY,
        w: cr.width,
        h: cr.height,
      };
      const nestedDoc = getAccessibleIframeDoc(el);
      if (nestedDoc) {
        collectNestedIframes(nestedDoc, accX, accY, depth + 1, iframes);
      }
    } catch (_) {
      // Ignore layout or cross-origin access errors while recording nested iframes.
    }
  }

  function collectNestedIframes(iframeDoc, baseX, baseY, depth, iframes) {
    if (!iframeDoc || depth >= 16) return;
    const iframeRoot = getDocRootElement(iframeDoc);
    if (!iframeRoot) return;
    const iframeWin = getOwnerWin(iframeRoot);
    const subStack = [iframeRoot];
    while (subStack.length > 0) {
      const cur = call(arrayPop, subStack);
      const cTag = getTag(cur);
      if (!cTag || call(setHas, SKIP_TAGS, cTag)) continue;
      if (isExtractNodeHidden(cur, iframeWin)) continue;
      if (cTag === 'IFRAME') {
        recordVisibleIframe(cur, baseX, baseY, depth, iframes);
      }
      pushChildrenAndShadow(subStack, cur);
    }
  }

  // --- WebMCP detection ---
  function detectWebMcpToolNames() {
    try {
      const mc =
        (typeof navigator !== 'undefined' && navigator.modelContext) ||
        (doc && doc.modelContext);
      if (!mc) return [];

      let raw = null;
      if (typeof mc.getTools === 'function') {
        const res = mc.getTools();
        if (arrayIsArray(res)) raw = res;
      }
      if (!raw && mc.tools !== undefined && mc.tools !== null) {
        raw = mc.tools;
      }
      if (!raw && typeof mc.listTools === 'function') {
        const res = mc.listTools();
        if (arrayIsArray(res)) raw = res;
      }
      if (!raw) return [];

      const names = [];
      if (arrayIsArray(raw)) {
        for (let i = 0; i < raw.length && names.length < 32; i++) {
          const t = raw[i];
          if (t && typeof t.name === 'string' && t.name.length > 0) {
            names[names.length] = t.name;
          }
        }
      } else if (typeof Symbol !== 'undefined' && typeof raw[Symbol.iterator] === 'function') {
        for (const entry of raw) {
          if (names.length >= 32) break;
          if (entry && typeof entry.name === 'string' && entry.name.length > 0) {
            names[names.length] = entry.name;
          } else if (
            arrayIsArray(entry) &&
            entry.length >= 2 &&
            entry[1] &&
            typeof entry[1].name === 'string' &&
            entry[1].name.length > 0
          ) {
            names[names.length] = entry[1].name;
          } else if (arrayIsArray(entry) && typeof entry[0] === 'string' && entry[0].length > 0) {
            names[names.length] = entry[0];
          }
        }
      }
      return names;
    } catch (_) {
      return [];
    }
  }

  // --- Op 1: extract ---
  function opExtract(params) {
    ensureDirtyObservers();

    const interactiveOnly = params.interactive !== false;
    const scope = typeof params.scope === 'string' ? params.scope : 'viewport';
    const selector = typeof params.selector === 'string' && params.selector.length > 0 ? params.selector : null;
    const rootNodeId = typeof params.root_node_id === 'number' ? params.root_node_id : null;
    const maxRefs =
      typeof params.max_refs === 'number' && params.max_refs > 0 ? params.max_refs : 400;

    let root = null;
    if (rootNodeId !== null) {
      root = lookupNode(rootNodeId);
      if (!root) {
        return { ok: false, gone: true, error: 'Root element is no longer on the page.' };
      }
    } else if (selector !== null) {
      try {
        root = call(docQuerySelector, doc, selector);
      } catch (_) {
        return { ok: false, error: 'Invalid CSS selector.' };
      }
      if (!root) {
        return { ok: false, error: 'Selector did not match any element.' };
      }
    } else {
      root = (getDocBody ? call(getDocBody, doc) : null) || (getDocElement ? call(getDocElement, doc) : null);
    }

    const title = getDocTitle ? call(getDocTitle, doc) || '' : '';
    const url = getDocURL ? call(getDocURL, doc) || '' : '';
    const scrollY = mathRound(getWinScrollY ? call(getWinScrollY, win) : 0);
    const viewportH = mathRound(getWinInnerHeight ? call(getWinInnerHeight, win) : 0);

    const docEl = getDocElement ? call(getDocElement, doc) : null;
    const docBody = getDocBody ? call(getDocBody, doc) : null;
    const docElH = docEl && getElScrollHeight ? call(getElScrollHeight, docEl) : 0;
    const bodyH = docBody && getElScrollHeight ? call(getElScrollHeight, docBody) : 0;
    const pageH = mathRound(mathMax(docElH, bodyH, viewportH));

    const nodes = [];
    const iframes = [];
    let aboveCount = 0;
    let belowCount = 0;

    if (!root) {
      const emptyOut = {
        ok: true,
        title: title,
        url: url,
        scroll_y: scrollY,
        viewport_h: viewportH,
        page_h: pageH,
        above_count: 0,
        below_count: 0,
        nodes: nodes,
        iframes: iframes,
      };
      const webmcpNames = detectWebMcpToolNames();
      if (webmcpNames.length > 0) emptyOut.webmcp = webmcpNames;
      return emptyOut;
    }

    const baseOffset = getFrameOffsetForElement(root);

    // Iterative DFS stack: parallel arrays [stackEl, stackInVisibleSelect]
    const stackEl = [root];
    const stackSel = [false];

    let hasIframes = true;
    try {
      if (docGetElementsByTagName) hasIframes = collLength(call(docGetElementsByTagName, doc, 'iframe')) > 0;
    } catch (_) {}

    while (stackEl.length > 0) {
      if (scope === 'full' && nodes.length >= maxRefs && !hasIframes) break;

      const idx = stackEl.length - 1;
      const el = stackEl[idx];
      const inVisibleSelect = stackSel[idx];
      stackEl.length = idx;
      stackSel.length = idx;

      const tag = getTag(el);
      if (!tag || call(setHas, SKIP_TAGS, tag)) continue;

      // Skip [hidden] and aria-hidden="true"
      if (hasAttr(el, 'hidden')) continue;
      try {
        if (getHtmlHidden && call(getHtmlHidden, el)) continue;
      } catch (_) {}
      if (getAttr(el, 'aria-hidden') === 'true') continue;

      // Skip display:none and visibility:hidden
      const style = getElComputedStyle(el);
      if (style) {
        const display = getStyleProp(style, 'display');
        if (display === 'none') continue;
        const vis = getStyleProp(style, 'visibility');
        if (vis === 'hidden' || vis === 'collapse') continue;
      }

      // Record visible <iframe> elements (including nested same-origin iframes) for browser-side coordinate mapping
      if (tag === 'IFRAME') {
        try {
          const r = getRect(el);
          if (r.width > 0 && r.height > 0) {
            const accX = baseOffset.x + r.left;
            const accY = baseOffset.y + r.top;
            const src = (getIFrameSrc ? call(getIFrameSrc, el) : '') || getAttr(el, 'src') || '';
            iframes[iframes.length] = {
              src: src,
              x: accX,
              y: accY,
              w: r.width,
              h: r.height,
            };
            const childDoc = getAccessibleIframeDoc(el);
            if (childDoc) {
              collectNestedIframes(childDoc, accX, accY, 1, iframes);
            }
          }
        } catch (_) {}
      }

      let childInVisibleSelect = inVisibleSelect;
      if (!(scope === 'full' && nodes.length >= maxRefs)) {
        const role = computeRole(el, tag);
        if (role !== null) {
          const isInteractive = call(setHas, INTERACTIVE_ROLES, role);
          const shouldEmit = interactiveOnly
            ? isInteractive
            : isInteractive || call(setHas, CONTENT_ROLES, role);

          if (shouldEmit) {
            let visibleInViewport = true;
            if (scope === 'viewport') {
              if (tag === 'OPTION' && inVisibleSelect) {
                visibleInViewport = true;
              } else {
                const r = getRect(el);
                if (r.width === 0 && r.height === 0) {
                  visibleInViewport = false;
                } else if (r.bottom <= 0) {
                  aboveCount++;
                  visibleInViewport = false;
                } else if (r.top >= viewportH) {
                  belowCount++;
                  visibleInViewport = false;
                } else if (tag === 'SELECT') {
                  childInVisibleSelect = true;
                }
              }
            } else if (tag === 'SELECT') {
              childInVisibleSelect = true;
            }

            if (visibleInViewport && nodes.length < maxRefs) {
              const secret = isSecretField(el, tag);
              const name = computeName(el, tag, role, secret);
              const value = computeValue(el, tag, role, secret);
              // Skip unnamed non-interactive content wrappers like empty <p> or <li>
              if (isInteractive || name.length > 0 || (value !== null && value.length > 0)) {
                nodes[nodes.length] = {
                  id: getOrAssignId(el),
                  role: role,
                  name: name,
                  value: value,
                  hidden: secret,
                  level: computeLevel(el, tag, role),
                  checked: computeChecked(el, tag, role),
                  selected: computeSelected(el, tag, role),
                  expanded: computeExpanded(el),
                  disabled: computeDisabled(el, tag),
                  required: computeRequired(el, tag),
                  interactive: isInteractive,
                  url: role === 'link' ? linkUrl(el) : null,
                };
              }
            }
          }
        }
      }

      // Push light DOM children in reverse order so DFS pops in document order
      let children = null;
      try {
        children = getElChildren ? call(getElChildren, el) : null;
      } catch (_) {}
      if (children) {
        const len = collLength(children);
        for (let i = len - 1; i >= 0; i--) {
          const child = children[i];
          if (child) {
            stackEl[stackEl.length] = child;
            stackSel[stackSel.length] = childInVisibleSelect;
          }
        }
      }

      // Push open shadowRoot children in reverse order (visited before light DOM)
      let sr = null;
      try {
        sr = getShadowRoot ? call(getShadowRoot, el) : null;
      } catch (_) {}
      if (sr) {
        let srChildren = null;
        try {
          srChildren = getSrChildren ? call(getSrChildren, sr) : null;
        } catch (_) {}
        if (srChildren) {
          const len = collLength(srChildren);
          for (let i = len - 1; i >= 0; i--) {
            const child = srChildren[i];
            if (child) {
              stackEl[stackEl.length] = child;
              stackSel[stackSel.length] = childInVisibleSelect;
            }
          }
        }
      }
    }

    const out = {
      ok: true,
      title: title,
      url: url,
      scroll_y: scrollY,
      viewport_h: viewportH,
      page_h: pageH,
      above_count: aboveCount,
      below_count: belowCount,
      nodes: nodes,
      iframes: iframes,
    };
    const webmcpNames = detectWebMcpToolNames();
    if (webmcpNames.length > 0) out.webmcp = webmcpNames;
    return out;
  }

  // --- Click watch ---
  // Whether a click started a navigation of this window. The Navigation API's
  // `navigate` event fires synchronously while the click is dispatched (a
  // link, a form submit, a script setting `location`), so once the browser has
  // the click acknowledged, `click_effects` can answer without waiting to see.
  let clickWatchInstalled = false;
  let clickWatchArmed = false;
  let clickWatchNavigated = false;

  function onClickWatchNavigate() {
    if (!clickWatchArmed) return;
    clickWatchNavigated = true;
    try {
      if (typeof notifyDirty === 'function') notifyDirty('nav');
    } catch (_) {}
  }

  function teardownClickWatch() {
    clickWatchArmed = false;
    clickWatchNavigated = false;
    if (clickWatchInstalled && _navigation) {
      try {
        call(etRemoveEventListener, _navigation, 'navigate', onClickWatchNavigate);
      } catch (_) {}
    }
    clickWatchInstalled = false;
  }

  function armClickWatch() {
    clickWatchArmed = false;
    clickWatchNavigated = false;
    if (!_navigation) return;
    if (!clickWatchInstalled) {
      try {
        call(etAddEventListener, _navigation, 'navigate', onClickWatchNavigate);
        clickWatchInstalled = true;
        ensureTeardownHook();
      } catch (_) {
        return;
      }
    }
    clickWatchArmed = true;
  }

  function opClickEffects() {
    const watched = clickWatchArmed;
    const navigated = clickWatchNavigated;
    clickWatchArmed = false;
    clickWatchNavigated = false;
    return { ok: true, watched: watched, navigated: navigated };
  }

  // --- Op 2: aim ---
  function aimElement(el, params) {
    if (params.watch && win === win.top) armClickWatch();

    try {
      call(elScrollIntoView, el, { block: 'center', inline: 'center', behavior: 'instant' });
    } catch (_) {}

    const r = getRect(el);
    if (r.width <= 0 || r.height <= 0) {
      return {
        ok: false,
        error: 'The element takes up no room on the page, so there is nowhere to click it.',
      };
    }

    const localX = r.left + r.width / 2;
    const localY = r.top + r.height / 2;
    const elDoc = getOwnerDoc(el);

    if (!params.force) {
      let hits = null;
      try {
        hits = call(docElementsFromPoint, elDoc, localX, localY);
      } catch (_) {}
      if (hits && hits.length > 0) {
        let top = hits[0];
        // Drill into open shadow roots at (localX, localY) unless we already hit el
        let guard = 0;
        while (top && top !== el && guard < 16) {
          guard++;
          let sr = null;
          try {
            sr = getShadowRoot ? call(getShadowRoot, top) : null;
          } catch (_) {}
          if (!sr || !srElementsFromPoint) break;
          let srHits = null;
          try {
            srHits = call(srElementsFromPoint, sr, localX, localY);
          } catch (_) {}
          if (!srHits || srHits.length === 0 || srHits[0] === top) break;
          top = srHits[0];
        }

        if (
          top &&
          top !== el &&
          !isContainedAcrossShadows(el, top) &&
          !isContainedAcrossShadows(top, el)
        ) {
          return { ok: false, covered: describeCover(top) };
        }
      }
    }

    const frameOffset = getFrameOffsetForElement(el);
    const x = localX + frameOffset.x;
    const y = localY + frameOffset.y;

    return {
      ok: true,
      x: x,
      y: y,
      localX: localX,
      localY: localY,
      frame_offset: frameOffset,
      watched: clickWatchArmed,
      rect: {
        left: r.left + frameOffset.x,
        top: r.top + frameOffset.y,
        width: r.width,
        height: r.height,
      },
    };
  }

  function opAim(params) {
    const el = lookupNode(params.node_id);
    if (!el) return { ok: false, gone: true };
    const aimed = aimElement(el, params);
    if (!aimed.ok) return aimed;
    return {
      ok: true,
      x: aimed.x,
      y: aimed.y,
      frame_offset: aimed.frame_offset,
      watched: aimed.watched,
      rect: aimed.rect,
    };
  }

  // Inputs whose value is a structured string (a time, a date, a colour):
  // typed keys go to segments or a picker, so the value is set as a whole.
  const VALUE_SET_INPUT_TYPES = new _Set(['date', 'time', 'datetime-local', 'month', 'week', 'color', 'range']);

  // Whether el holds focus in its own document or shadow root.
  function holdsFocus(el) {
    try {
      const root = nodeGetRootNode ? call(nodeGetRootNode, el) : getOwnerDoc(el);
      const isShadow = ShadowRootProto && root instanceof ShadowRoot;
      const getter = isShadow ? getSrActiveElement : getDocActiveElement;
      return Boolean(getter) && call(getter, root) === el;
    } catch (_) {
      return false;
    }
  }

  // Sets an input or textarea's value with the native setter and the events
  // a user's edit fires, for when keys cannot be typed into it.
  function setFieldValue(el, value) {
    const isTextArea = getTag(el) === 'TEXTAREA';
    const getVal = isTextArea ? getTextAreaValue : getInputValue;
    const setVal = isTextArea ? setTextAreaValue : setInputValue;
    if (!getVal || !setVal) return false;
    const prev = call(getVal, el) || '';
    call(setVal, el, value);
    const tracker = el._valueTracker;
    if (tracker && typeof tracker.setValue === 'function') tracker.setValue(prev);
    call(etDispatchEvent, el, new (_InputEvent || _Event)('input', { bubbles: true, composed: true, inputType: 'insertReplacementText', data: value }));
    call(etDispatchEvent, el, new _Event('change', { bubbles: true }));
    return true;
  }

  // --- Op 3: focus_clear ---
  // With `text`, answers `set: true` when it put the text in itself: for a
  // time or date input, or a field that did not take focus (in a closed
  // <details>, say), where typed keys would land in whatever else has it.
  function opFocusClear(params) {
    const el = lookupNode(params.node_id);
    if (!el) return { ok: false, gone: true };

    try {
      call(elScrollIntoView, el, { block: 'center', inline: 'center', behavior: 'instant' });
    } catch (_) {}

    const r = getRect(el);
    const frameOffset = getFrameOffsetForElement(el);
    const x = r.left + r.width / 2 + frameOffset.x;
    const y = r.top + r.height / 2 + frameOffset.y;

    try {
      call(htmlFocus, el);
    } catch (_) {}

    if (params.clear) {
      const tag = getTag(el);
      if (tag === 'INPUT' && setInputValue) {
        try {
          call(setInputValue, el, '');
          call(etDispatchEvent, el, new _Event('input', { bubbles: true }));
        } catch (_) {}
      } else if (tag === 'TEXTAREA' && setTextAreaValue) {
        try {
          call(setTextAreaValue, el, '');
          call(etDispatchEvent, el, new _Event('input', { bubbles: true }));
        } catch (_) {}
      } else if (isEditable(el)) {
        const elDoc = getOwnerDoc(el);
        const elWin = getOwnerWin(el);
        try {
          const range = docCreateRange ? call(docCreateRange, elDoc) : elDoc.createRange();
          if (rangeSelectNodeContents) {
            call(rangeSelectNodeContents, range, el);
          } else {
            range.selectNodeContents(el);
          }
          const sel = winGetSelection ? call(winGetSelection, elWin) : elWin.getSelection();
          if (sel) {
            if (selRemoveAllRanges) {
              call(selRemoveAllRanges, sel);
            } else {
              sel.removeAllRanges();
            }
            if (selAddRange) {
              call(selAddRange, sel, range);
            } else {
              sel.addRange(range);
            }
          }
          if (rangeDeleteContents) {
            call(rangeDeleteContents, range);
          } else {
            range.deleteContents();
          }
          const remaining = getTextContent ? call(getTextContent, el) || '' : el.textContent || '';
          if (remaining.length > 0) {
            if (setTextContent) {
              call(setTextContent, el, '');
            } else {
              el.textContent = '';
            }
          }
          call(etDispatchEvent, el, new _Event('input', { bubbles: true }));
        } catch {
          // Range selection/delete failed on this contenteditable; fall back to clearing textContent.
          try {
            if (setTextContent) {
              call(setTextContent, el, '');
            } else {
              el.textContent = '';
            }
            call(etDispatchEvent, el, new _Event('input', { bubbles: true }));
          } catch {
            // Ignore secondary fallback errors if the element became detached.
          }
        }
      }
    }

    const focused = holdsFocus(el);
    if (typeof params.text === 'string') {
      const tag = getTag(el);
      if (tag === 'INPUT' || tag === 'TEXTAREA') {
        const type = tag === 'INPUT' ? lower((getInputType ? call(getInputType, el) : '') || getAttr(el, 'type') || 'text') : '';
        if (!focused || call(setHas, VALUE_SET_INPUT_TYPES, type)) {
          const getVal = tag === 'TEXTAREA' ? getTextAreaValue : getInputValue;
          const prev = params.clear || !getVal ? '' : call(getVal, el) || '';
          try {
            if (setFieldValue(el, prev + params.text)) return { ok: true, x: x, y: y, focused: focused, set: true };
          } catch (_) {}
        }
      }
    }
    return { ok: true, x: x, y: y, focused: focused };
  }

  // --- Op 4: verify_value ---
  function opVerifyValue(params) {
    const el = lookupNode(params.node_id);
    if (!el) return { ok: false, gone: true };

    const tag = getTag(el);
    const editable = tag !== 'INPUT' && tag !== 'TEXTAREA' && isEditable(el);
    if (tag !== 'INPUT' && tag !== 'TEXTAREA' && !editable) {
      return { ok: true };
    }

    const expected = typeof params.expected === 'string' ? params.expected : '';
    const wasClear = !!params.was_clear;
    let current;
    if (editable) {
      current = readEditableText(el);
    } else if (tag === 'TEXTAREA') {
      current = (getTextAreaValue ? call(getTextAreaValue, el) : '') || '';
    } else {
      current = (getInputValue ? call(getInputValue, el) : '') || '';
    }

    const expectedCmp = editable ? call(strTrim, expected) : expected;
    const mismatch = wasClear
      ? current !== expectedCmp
      : expectedCmp.length > 0 && current.length === 0;

    if (mismatch) {
      try {
        if (editable) {
          if (setTextContent) {
            call(setTextContent, el, expected);
          } else {
            el.textContent = expected;
          }
        } else if (tag === 'TEXTAREA' && setTextAreaValue) {
          call(setTextAreaValue, el, expected);
        } else if (tag === 'INPUT' && setInputValue) {
          call(setInputValue, el, expected);
        }
        call(etDispatchEvent, el, new _Event('input', { bubbles: true }));
        call(etDispatchEvent, el, new _Event('change', { bubbles: true }));
      } catch (_) {}
    }

    // Read the value back so the agent hears when the field didn't take the
    // text (a time or date input given text it can't parse stays empty).
    let kind;
    let type = '';
    let value;
    try {
      if (editable) {
        kind = 'editable';
        value = readEditableText(el);
      } else if (tag === 'TEXTAREA') {
        kind = 'textarea';
        value = (getTextAreaValue ? call(getTextAreaValue, el) : '') || '';
      } else {
        kind = 'input';
        type = lower((getInputType ? call(getInputType, el) : '') || getAttr(el, 'type') || 'text');
        value = (getInputValue ? call(getInputValue, el) : '') || '';
      }
    } catch (_) {
      return { ok: true };
    }
    return { ok: true, kind: kind, type: type, value: typeof value === 'string' ? value : '' };
  }

  // --- Op 5: select ---
  function opSelect(params) {
    const target = resolveTargetEl(params);
    if (!target.ok) return target;
    const el = target.el;

    if (getTag(el) !== 'SELECT') {
      return {
        ok: false,
        error: "That isn't a select element. Click it, and then click the choice it shows.",
      };
    }

    const rawWanted = params.wanted;
    const wanted = arrayIsArray(rawWanted)
      ? rawWanted
      : typeof rawWanted === 'string'
        ? [rawWanted]
        : [];

    const isMultiple = getSelectMultiple ? !!call(getSelectMultiple, el) : false;
    const opts = getSelectOptions ? call(getSelectOptions, el) : null;
    const len = collLength(opts);
    const chosen = [];

    for (let i = 0; i < len; i++) {
      const opt = opts[i];
      if (!opt) continue;
      const val = getOptionValue ? call(getOptionValue, opt) : '';
      const lbl = collapseWS(
        (getOptionLabel ? call(getOptionLabel, opt) : '') ||
          (getOptionText ? call(getOptionText, opt) : '')
      );
      const pick =
        call(arrayIndexOf, wanted, val) !== -1 || call(arrayIndexOf, wanted, lbl) !== -1;

      if (isMultiple) {
        if (setOptionSelected) call(setOptionSelected, opt, pick);
      } else if (pick && chosen.length === 0) {
        if (setSelectValue) call(setSelectValue, el, val);
      }
      if (pick) {
        chosen[chosen.length] = lbl || val;
      }
    }

    if (chosen.length === 0) {
      return {
        ok: false,
        error: 'None of its options has such a value or label. Take a snapshot to see them.',
      };
    }

    try {
      call(etDispatchEvent, el, new _Event('input', { bubbles: true }));
      call(etDispatchEvent, el, new _Event('change', { bubbles: true }));
    } catch (_) {}

    return {
      ok: true,
      chosen: isMultiple ? chosen : call(arraySlice, chosen, 0, 1),
    };
  }

  // --- Op 6: mark_file_input ---
  function opMarkFileInput(params) {
    const el = lookupNode(params.node_id);
    if (!el || !isElConnected(el)) {
      return { ok: false, error: 'stale_ref' };
    }
    const tag = lower(getTag(el));
    const type = lower(getAttr(el, 'type') || (getInputType ? call(getInputType, el) : ''));
    if (tag !== 'input' || type !== 'file') {
      return { ok: false, error: 'Target element is not <input type="file">.' };
    }
    const token = String(params.token || '');
    if (elSetAttribute) {
      call(elSetAttribute, el, 'data-orbit-upload', token);
    } else {
      el.setAttribute('data-orbit-upload', token);
    }
    let multiple = false;
    try {
      multiple = Boolean(getInputMultiple ? call(getInputMultiple, el) : el.multiple);
    } catch (_) {
      multiple = false;
    }
    return { ok: true, multiple: multiple };
  }

  // --- Op 7: unmark_file_input ---
  function opUnmarkFileInput(params) {
    const el = lookupNode(params.node_id);
    if (el && isElConnected(el)) {
      try {
        if (elRemoveAttribute) {
          call(elRemoveAttribute, el, 'data-orbit-upload');
        } else {
          el.removeAttribute('data-orbit-upload');
        }
      } catch (_) {}
    }
    return { ok: true };
  }

  // --- Op 8: locate ---
  function unquoteStr(s) {
    if (typeof s !== 'string' || s.length < 2) return null;
    const first = s[0];
    const last = call(strAt, s, -1);
    if ((first !== '"' && first !== "'") || first !== last) return null;
    const inner = call(strSlice, s, 1, s.length - 1);
    let out = '';
    for (let i = 0; i < inner.length; i++) {
      if (inner[i] === '\\' && i + 1 < inner.length) {
        const next = inner[i + 1];
        if (next === '\\' || next === '"' || next === "'") {
          out += next;
          i++;
          continue;
        }
      }
      out += inner[i];
    }
    return out;
  }

  function parseTextLocator(rest) {
    const unquoted = unquoteStr(rest);
    if (unquoted !== null) {
      const t = call(strTrim, unquoted);
      return {
        kind: 'text_exact',
        text: t,
        collapsed: collapseWS(t),
      };
    }
    const sub = lower(call(strTrim, rest));
    if (sub.length === 0) return null;
    return { kind: 'text_substr', text: sub };
  }

  function parseRoleLocator(rawRest) {
    const rest = call(strTrim, rawRest);
    if (rest.length === 0) return null;
    const bracketIdx = call(strIndexOf, rest, '[');
    if (bracketIdx === -1 || call(strAt, rest, -1) !== ']') {
      return {
        kind: 'role',
        role: lower(rest),
        name: null,
        nameCollapsed: '',
        nameLower: '',
      };
    }
    const rolePart = lower(call(strTrim, call(strSlice, rest, 0, bracketIdx)));
    if (rolePart.length === 0) return null;
    const inner = call(strTrim, call(strSlice, rest, bracketIdx + 1, rest.length - 1));
    const eqIdx = call(strIndexOf, inner, '=');
    if (eqIdx === -1) return null;
    const attrKey = lower(call(strTrim, call(strSlice, inner, 0, eqIdx)));
    if (attrKey !== 'name') return null;
    const rawVal = call(strTrim, call(strSlice, inner, eqIdx + 1));
    const unq = unquoteStr(rawVal);
    const nameVal = call(strTrim, unq === null ? rawVal : unq);
    return {
      kind: 'role',
      role: rolePart,
      name: nameVal,
      nameCollapsed: collapseWS(nameVal),
      nameLower: lower(collapseWS(nameVal)),
    };
  }

  function parseCssLocator(rawRest) {
    const selector = call(strTrim, rawRest);
    return selector.length === 0 ? null : { kind: 'css', selector: selector };
  }

  function parseHrefLocator(rawRest) {
    const rest = call(strTrim, rawRest);
    const unq = unquoteStr(rest);
    const sub = lower(unq === null ? rest : unq);
    return sub.length === 0 ? null : { kind: 'href', substr: sub };
  }

  function parseLocator(raw) {
    if (typeof raw !== 'string') return null;
    const trimmed = call(strTrim, raw);
    if (trimmed.length === 0) return null;
    if (call(strStartsWith, trimmed, 'text=')) {
      return parseTextLocator(call(strSlice, trimmed, 5));
    }
    if (call(strStartsWith, trimmed, 'role:')) {
      return parseRoleLocator(call(strSlice, trimmed, 5));
    }
    if (call(strStartsWith, trimmed, 'css:')) {
      return parseCssLocator(call(strSlice, trimmed, 4));
    }
    if (call(strStartsWith, trimmed, 'href:')) {
      return parseHrefLocator(call(strSlice, trimmed, 5));
    }
    return null;
  }

  function safeStringGetter(getter, el) {
    if (!getter) return '';
    try {
      return call(getter, el) || '';
    } catch {
      // Native property getter failed on detached or non-matching element.
      return '';
    }
  }

  function getSelectValueText(el) {
    try {
      const opts = getSelectOptions ? call(getSelectOptions, el) : null;
      const idx = getSelectSelectedIndex ? call(getSelectSelectedIndex, el) : -1;
      if (opts && idx >= 0 && idx < collLength(opts)) {
        const opt = opts[idx];
        return (
          safeStringGetter(getOptionLabel, opt) ||
          safeStringGetter(getOptionText, opt) ||
          safeStringGetter(getOptionValue, opt)
        );
      }
      return safeStringGetter(getSelectValue, el);
    } catch {
      // Return empty text if select option lookup throws on detached element.
      return '';
    }
  }

  function getLocateValueText(el, tag, secret) {
    if (secret) return '';
    if (tag === 'INPUT') return safeStringGetter(getInputValue, el);
    if (tag === 'TEXTAREA') return safeStringGetter(getTextAreaValue, el);
    if (tag === 'SELECT') return getSelectValueText(el);
    return '';
  }

  function buildLocateMatch(el, tag, role, name, offsetX, offsetY, frameId) {
    const isInteractive = role !== null && call(setHas, INTERACTIVE_ROLES, role);
    return {
      el: el,
      tag: lower(tag),
      role: role,
      name: name,
      interactive: isInteractive,
      offsetX: offsetX,
      offsetY: offsetY,
      frameId: frameId,
    };
  }

  function hasPreferredDescendantMatch(matches, idx) {
    const candidate = matches[idx];
    for (let j = 0; j < matches.length; j++) {
      if (j === idx) continue;
      const other = matches[j];
      if (candidate.el !== other.el && isContainedAcrossShadows(candidate.el, other.el)) {
        // Prefer deeper interactive element over any ancestor, and drop non-interactive ancestors.
        if (other.interactive || !candidate.interactive) {
          return true;
        }
      }
    }
    return false;
  }

  function isInsideSurvivingInteractive(matches, drop, idx) {
    const child = matches[idx];
    for (let j = 0; j < matches.length; j++) {
      if (j === idx || drop[j] || !matches[j].interactive) continue;
      if (matches[j].el !== child.el && isContainedAcrossShadows(matches[j].el, child.el)) {
        return true;
      }
    }
    return false;
  }

  function filterDeepestTextMatches(matches) {
    if (matches.length <= 1) return matches;
    const len = matches.length;
    const drop = [];
    for (let i = 0; i < len; i++) {
      drop[i] = hasPreferredDescendantMatch(matches, i);
    }
    // If a non-interactive match is inside a surviving interactive match (e.g. <button><span>Save</span></button>),
    // prefer the interactive ancestor so we don't report a false ambiguity.
    for (let i = 0; i < len; i++) {
      if (!drop[i] && !matches[i].interactive && isInsideSurvivingInteractive(matches, drop, i)) {
        drop[i] = true;
      }
    }
    const filtered = [];
    for (let i = 0; i < len; i++) {
      if (!drop[i]) filtered[filtered.length] = matches[i];
    }
    return filtered;
  }

  function checkLocateSelfVisible(el, elWin, includeHidden) {
    if (includeHidden) return true;
    if (hasAttr(el, 'hidden') || isHtmlHiddenSafe(el)) return false;
    const style = getElComputedStyle(el, elWin);
    if (style) {
      const display = getStyleProp(style, 'display');
      if (display === 'none') return false;
      const vis = getStyleProp(style, 'visibility');
      if (vis === 'hidden' || vis === 'collapse') return false;
    }
    try {
      const r = getRect(el);
      return r.width > 0 && r.height > 0;
    } catch {
      // Treat elements whose bounding rect cannot be read as not visible.
      return false;
    }
  }

  function isLocateSubtreeHidden(el, elWin, includeHidden) {
    if (includeHidden) return false;
    if (hasAttr(el, 'hidden') || isHtmlHiddenSafe(el)) return true;
    const style = getElComputedStyle(el, elWin);
    return !!(style && getStyleProp(style, 'display') === 'none');
  }

  function queryRootSelector(rootObj, isShadow, selector) {
    try {
      if (isShadow) {
        return srQuerySelectorAll
          ? call(srQuerySelectorAll, rootObj, selector)
          : rootObj.querySelectorAll(selector);
      }
      return call(docQuerySelectorAll, rootObj, selector);
    } catch {
      // Selector query failed on this root (e.g. detached shadow root); skip matches for this root.
      return null;
    }
  }

  function collectCssMatches(found, ownerWin, offsetX, offsetY, ctx) {
    if (!found) return;
    const fLen = collLength(found);
    for (let i = 0; i < fLen; i++) {
      const el = found[i];
      if (!el || call(setHas, ctx.seen, el)) continue;
      call(setAdd, ctx.seen, el);
      const tag = getTag(el);
      if (!tag || call(setHas, SKIP_TAGS, tag)) continue;
      if (!checkLocateSelfVisible(el, ownerWin, ctx.includeHidden)) continue;
      const role = computeRole(el, tag);
      const secret = isSecretField(el, tag);
      const name = computeName(el, tag, role, secret);
      ctx.matches[ctx.matches.length] = buildLocateMatch(
        el,
        tag,
        role,
        name,
        offsetX,
        offsetY,
        ctx.frameId
      );
    }
  }

  function initCssWalkStack(rootObj, isShadow) {
    const walkStack = [];
    if (isShadow) {
      pushCollectionReverse(walkStack, getShadowChildrenSafe(rootObj));
    } else {
      const startEl = getDocRootElement(rootObj);
      if (startEl) walkStack[0] = startEl;
    }
    return walkStack;
  }

  function visitCssIframe(iframeEl, offsetX, offsetY, depth, ctx) {
    const childDoc = getAccessibleIframeDoc(iframeEl);
    if (!childDoc) return;
    try {
      const ir = getRect(iframeEl);
      if (!ctx.includeHidden && (ir.width <= 0 || ir.height <= 0)) return;
      const childDocEl = getDocElement ? call(getDocElement, childDoc) : childDoc.documentElement;
      const childWin = getOwnerWin(childDocEl || childDoc);
      visitCssRoot(childDoc, false, childWin, offsetX + ir.left, offsetY + ir.top, depth + 1, ctx);
    } catch {
      // Ignore layout or cross-origin errors when descending into iframe for CSS locate.
    }
  }

  function visitCssRoot(rootObj, isShadow, ownerWin, offsetX, offsetY, depth, ctx) {
    if (!rootObj || depth >= 16) return;
    const found = queryRootSelector(rootObj, isShadow, ctx.parsed.selector);
    collectCssMatches(found, ownerWin, offsetX, offsetY, ctx);

    // Walk light DOM inside rootObj to discover open Shadow DOMs and accessible same-origin iframes
    const walkStack = initCssWalkStack(rootObj, isShadow);
    while (walkStack.length > 0) {
      const cur = call(arrayPop, walkStack);
      const cTag = getTag(cur);
      if (!cTag || call(setHas, SKIP_TAGS, cTag)) continue;
      if (isLocateSubtreeHidden(cur, ownerWin, ctx.includeHidden)) continue;
      if (cTag === 'IFRAME') {
        visitCssIframe(cur, offsetX, offsetY, depth, ctx);
      }
      const sr = getShadowRootSafe(cur);
      if (sr) {
        visitCssRoot(sr, true, ownerWin, offsetX, offsetY, depth, ctx);
      }
      pushCollectionReverse(walkStack, getElChildrenSafe(cur));
    }
  }

  function matchRoleElement(el, tag, offsetX, offsetY, ctx) {
    if (!ctx.includeHidden && getAttr(el, 'aria-hidden') === 'true') return;
    const role = computeRole(el, tag);
    if (!role || lower(role) !== ctx.parsed.role) return;
    const secret = isSecretField(el, tag);
    const name = computeName(el, tag, role, secret);
    const entry = buildLocateMatch(el, tag, role, name, offsetX, offsetY, ctx.frameId);
    if (ctx.parsed.name === null) {
      ctx.roleExactMatches[ctx.roleExactMatches.length] = entry;
      return;
    }
    const nameCollapsed = collapseWS(name);
    if (name === ctx.parsed.name || nameCollapsed === ctx.parsed.nameCollapsed) {
      ctx.roleExactMatches[ctx.roleExactMatches.length] = entry;
      return;
    }
    const nameLower = lower(nameCollapsed);
    if (nameLower === ctx.parsed.nameLower) {
      ctx.roleCiExactMatches[ctx.roleCiExactMatches.length] = entry;
    } else if (
      ctx.parsed.nameLower.length > 0 &&
      call(strIndexOf, nameLower, ctx.parsed.nameLower) !== -1
    ) {
      ctx.roleCiSubstrMatches[ctx.roleCiSubstrMatches.length] = entry;
    }
  }

  // A link's address as the page wrote it (short, relative kept), so the
  // agent can open it without reading the DOM; none for script or # links.
  function linkUrl(el) {
    if (!hasAttr(el, 'href')) return null;
    const raw = call(strTrim, getAttr(el, 'href') || '');
    if (raw.length === 0 || raw.length > 200) return null;
    const low = lower(raw);
    if (call(strStartsWith, low, 'javascript:') || call(strStartsWith, raw, '#')) return null;
    return raw;
  }

  function matchHrefElement(el, tag, offsetX, offsetY, ctx) {
    if (!hasAttr(el, 'href')) return;
    const rawHref = getAttr(el, 'href') || '';
    const resolvedHref = tag === 'A' ? safeStringGetter(getAnchorHref, el) : '';
    const rawMatch = call(strIndexOf, lower(rawHref), ctx.parsed.substr) !== -1;
    const resolvedMatch =
      resolvedHref.length > 0 && call(strIndexOf, lower(resolvedHref), ctx.parsed.substr) !== -1;
    if (!rawMatch && !resolvedMatch) return;
    const role = computeRole(el, tag);
    const secret = isSecretField(el, tag);
    const name = computeName(el, tag, role, secret);
    ctx.matches[ctx.matches.length] = buildLocateMatch(
      el,
      tag,
      role,
      name,
      offsetX,
      offsetY,
      ctx.frameId
    );
  }

  function matchesExactText(parsed, name, textContent, valText) {
    if (name === parsed.text || name === parsed.collapsed) return true;
    const tcTrim = call(strTrim, textContent);
    const tcCollapsed = collapseWS(textContent);
    if (tcTrim === parsed.text || tcCollapsed === parsed.collapsed) return true;
    if (valText.length === 0) return false;
    return call(strTrim, valText) === parsed.text || collapseWS(valText) === parsed.collapsed;
  }

  function matchesSubstrText(needle, name, textContent, valText) {
    if (name.length > 0 && call(strIndexOf, lower(name), needle) !== -1) return true;
    if (textContent.length > 0 && call(strIndexOf, lower(collapseWS(textContent)), needle) !== -1) {
      return true;
    }
    return valText.length > 0 && call(strIndexOf, lower(valText), needle) !== -1;
  }

  function matchTextElement(el, tag, offsetX, offsetY, ctx) {
    const role = computeRole(el, tag);
    const secret = isSecretField(el, tag);
    const name = computeName(el, tag, role, secret);
    const isFormControl = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
    const textContent = isFormControl ? '' : safeStringGetter(getTextContent, el);
    const valText = getLocateValueText(el, tag, secret);
    const matched =
      ctx.parsed.kind === 'text_exact'
        ? matchesExactText(ctx.parsed, name, textContent, valText)
        : matchesSubstrText(ctx.parsed.text, name, textContent, valText);
    if (matched) {
      ctx.matches[ctx.matches.length] = buildLocateMatch(
        el,
        tag,
        role,
        name,
        offsetX,
        offsetY,
        ctx.frameId
      );
    }
  }

  function evaluateLocateNode(el, tag, offsetX, offsetY, ctx) {
    if (ctx.parsed.kind === 'role') {
      matchRoleElement(el, tag, offsetX, offsetY, ctx);
    } else if (ctx.parsed.kind === 'href') {
      matchHrefElement(el, tag, offsetX, offsetY, ctx);
    } else if (ctx.parsed.kind === 'text_exact' || ctx.parsed.kind === 'text_substr') {
      matchTextElement(el, tag, offsetX, offsetY, ctx);
    }
  }

  function visitTreeIframe(el, offsetX, offsetY, depth, ctx) {
    const childDoc = getAccessibleIframeDoc(el);
    if (!childDoc) return;
    try {
      const ir = getRect(el);
      if (!ctx.includeHidden && (ir.width <= 0 || ir.height <= 0)) return;
      const childRoot = getDocRootElement(childDoc);
      if (childRoot) {
        visitTree(childRoot, getOwnerWin(childRoot), offsetX + ir.left, offsetY + ir.top, depth + 1, ctx);
      }
    } catch (_) {
      // Ignore layout or cross-origin access errors when descending into nested iframes.
    }
  }

  function visitTree(rootEl, ownerWin, offsetX, offsetY, depth, ctx) {
    if (!rootEl || depth >= 16) return;
    const stack = [rootEl];
    while (stack.length > 0) {
      const el = call(arrayPop, stack);
      const tag = getTag(el);
      if (!tag || call(setHas, SKIP_TAGS, tag)) continue;
      if (isLocateSubtreeHidden(el, ownerWin, ctx.includeHidden)) continue;
      if (tag === 'IFRAME') {
        visitTreeIframe(el, offsetX, offsetY, depth, ctx);
      }
      if (checkLocateSelfVisible(el, ownerWin, ctx.includeHidden)) {
        evaluateLocateNode(el, tag, offsetX, offsetY, ctx);
      }
      pushChildrenAndShadow(stack, el);
    }
  }

  function collectLocateMatches(ctx) {
    if (ctx.parsed.kind === 'css') {
      // Validate selector syntax up front on main doc
      try {
        call(docQuerySelectorAll, doc, ctx.parsed.selector);
      } catch {
        // Invalid CSS selector syntax reported explicitly to the caller.
        return {
          ok: false,
          code: 'invalid_selector',
          message: 'Invalid CSS selector: ' + ctx.parsed.selector,
        };
      }
      ctx.seen = new _Set();
      visitCssRoot(doc, false, win, 0, 0, 0, ctx);
      return null;
    }
    const rootEl = getDocRootElement(doc);
    if (rootEl) {
      visitTree(rootEl, win, 0, 0, 0, ctx);
    }
    if (ctx.parsed.kind === 'role') {
      if (ctx.roleExactMatches.length > 0) {
        ctx.matches = ctx.roleExactMatches;
      } else if (ctx.roleCiExactMatches.length > 0) {
        ctx.matches = ctx.roleCiExactMatches;
      } else {
        ctx.matches = ctx.roleCiSubstrMatches;
      }
    } else if (ctx.parsed.kind === 'text_exact' || ctx.parsed.kind === 'text_substr') {
      ctx.matches = filterDeepestTextMatches(ctx.matches);
    }
    return null;
  }

  function selectLocateMatch(matches, locator, hasNth, nth, strict) {
    if (matches.length === 0) {
      return {
        ok: false,
        code: 'not_found',
        message: 'No element matched locator: ' + locator,
      };
    }
    if (hasNth) {
      const invalidNth =
        typeof nth !== 'number' ||
        !_isFinite(nth) ||
        mathFloor(nth) !== nth ||
        nth < 0 ||
        nth >= matches.length;
      if (invalidNth) {
        return {
          ok: false,
          code: 'not_found',
          message:
            'Locator matched ' +
            matches.length +
            ' element(s), but nth=' +
            nth +
            ' is out of range: ' +
            locator,
        };
      }
      return { ok: true, chosen: matches[nth] };
    }
    if (strict && matches.length > 1) {
      const candidates = [];
      const cap = mathMin(matches.length, 5);
      for (let i = 0; i < cap; i++) {
        const m = matches[i];
        candidates[candidates.length] = {
          role: m.role,
          name: m.name,
          tag: m.tag,
        };
      }
      return {
        ok: false,
        code: 'ambiguous',
        count: matches.length,
        message: 'Locator matched ' + matches.length + ' elements (expected 1): ' + locator,
        candidates: candidates,
      };
    }
    return { ok: true, chosen: matches[0] };
  }

  function resolveLocateMatch(params) {
    ensureDirtyObservers();

    const locator = typeof params.locator === 'string' ? params.locator : '';
    const parsed = parseLocator(locator);
    if (!parsed) {
      return {
        ok: false,
        code: 'invalid_locator',
        message: 'Invalid or unsupported locator: ' + locator,
      };
    }

    const hasNth = params.nth !== undefined && params.nth !== null;
    const nth = hasNth ? params.nth : null;
    const strict = params.strict !== false;
    const includeHidden = params.includeHidden === true || params.include_hidden === true;
    const frameId =
      typeof params.frame_id === 'string' && params.frame_id.length > 0 ? params.frame_id : 'main';

    const ctx = {
      parsed: parsed,
      includeHidden: includeHidden,
      frameId: frameId,
      matches: [],
      roleExactMatches: [],
      roleCiExactMatches: [],
      roleCiSubstrMatches: [],
      seen: null,
    };

    const collectError = collectLocateMatches(ctx);
    if (collectError) return collectError;

    return selectLocateMatch(ctx.matches, locator, hasNth, nth, strict);
  }

  function resolveTargetEl(params) {
    if (params.node_id !== undefined && params.node_id !== null) {
      const el = lookupNode(params.node_id);
      if (!el) return { ok: false, gone: true };
      const tag = getTag(el);
      const role = computeRole(el, tag);
      const secret = isSecretField(el, tag);
      const name = computeName(el, tag, role, secret) || '';
      return {
        ok: true,
        el: el,
        node_id: params.node_id,
        role: role,
        name: name,
      };
    }
    if (typeof params.locator === 'string') {
      const selection = resolveLocateMatch(params);
      if (!selection.ok) return selection;
      const chosen = selection.chosen;
      const nodeId = getOrAssignId(chosen.el);
      return {
        ok: true,
        el: chosen.el,
        node_id: nodeId,
        role: chosen.role,
        name: chosen.name || '',
      };
    }
    return { ok: false, gone: true };
  }

  function opLocate(params) {
    const selection = resolveLocateMatch(params);
    if (!selection.ok) return selection;

    const chosen = selection.chosen;
    const nodeId = getOrAssignId(chosen.el);
    const r = getRect(chosen.el);

    return {
      ok: true,
      node_id: nodeId,
      frame_id: chosen.frameId,
      // What the browser adds to this renderer's points. aim, tx_click and
      // the rest already include same-origin frame offsets, so nothing here.
      frame_offset: { x: 0, y: 0 },
      rect: {
        x: r.left + chosen.offsetX,
        y: r.top + chosen.offsetY,
        width: r.width,
        height: r.height,
      },
      role: chosen.role,
      name: chosen.name,
      tag: chosen.tag,
    };
  }

  // --- Renderer Native Transaction Engine (tx, tx_type, tx_click) ---
  function opTxType(params) {
    const target = resolveTargetEl(params);
    if (!target.ok) return target;
    const el = target.el;

    try {
      call(elScrollIntoView, el, { block: 'center', inline: 'center', behavior: 'instant' });
    } catch (_) {}

    const r = getRect(el);
    const frameOffset = getFrameOffsetForElement(el);
    const x = r.left + r.width / 2 + frameOffset.x;
    const y = r.top + r.height / 2 + frameOffset.y;

    const tag = getTag(el);
    const isInput = tag === 'INPUT';
    const isTextArea = tag === 'TEXTAREA';
    if ((!isInput && !isTextArea) || isEditable(el)) {
      return { ok: true, fallback_cdp: true, x: x, y: y, node_id: target.node_id };
    }

    let inputType = '';
    if (isInput) {
      inputType = lower((getInputType ? call(getInputType, el) : '') || getAttr(el, 'type') || 'text');
      if (call(setHas, TX_TYPE_UNSUPPORTED_INPUT_TYPES, inputType)) {
        return { ok: true, fallback_cdp: true, x: x, y: y, node_id: target.node_id };
      }
    }

    const getVal = isTextArea ? getTextAreaValue : getInputValue;
    const setVal = isTextArea ? setTextAreaValue : setInputValue;
    if (!getVal || !setVal) {
      return { ok: true, fallback_cdp: true, x: x, y: y, node_id: target.node_id };
    }

    try {
      call(htmlFocus, el);
    } catch (_) {}

    const text = typeof params.text === 'string' ? params.text : '';
    const clear = !!params.clear;
    const prevVal = call(getVal, el) || '';
    const nextVal = clear ? text : prevVal + text;

    call(setVal, el, nextVal);

    const tracker = el._valueTracker;
    if (tracker && typeof tracker.setValue === 'function') {
      tracker.setValue(prevVal);
    }

    const InputEv = _InputEvent || _Event;
    call(
      etDispatchEvent,
      el,
      new InputEv('beforeinput', {
        bubbles: true,
        cancelable: true,
        inputType: 'insertText',
        data: text,
      })
    );
    call(
      etDispatchEvent,
      el,
      new InputEv('input', {
        bubbles: true,
        composed: true,
        inputType: 'insertText',
        data: text,
      })
    );
    call(etDispatchEvent, el, new _Event('change', { bubbles: true }));

    const actual = call(getVal, el) || '';
    if (actual !== nextVal) {
      return { ok: true, fallback_cdp: true, x: x, y: y, node_id: target.node_id };
    }

    return {
      ok: true,
      x: x,
      y: y,
      kind: isTextArea ? 'textarea' : 'input',
      type: inputType,
      value: actual,
      node_id: target.node_id,
      name: target.name,
      role: target.role,
    };
  }

  function opTxClick(params) {
    const target = resolveTargetEl(params);
    if (!target.ok) return target;
    const el = target.el;

    const aimed = aimElement(el, params);
    if (!aimed.ok) return aimed;

    const ptrInit = {
      bubbles: true,
      cancelable: true,
      composed: true,
      clientX: aimed.localX,
      clientY: aimed.localY,
      button: 0,
      buttons: 1,
    };
    const PtrEv = _PointerEvent || _MouseEvent || _Event;
    const MouseEv = _MouseEvent || _Event;

    call(etDispatchEvent, el, new PtrEv('pointerdown', ptrInit));
    call(etDispatchEvent, el, new MouseEv('mousedown', ptrInit));
    if (htmlFocus) {
      try {
        call(htmlFocus, el);
      } catch (_) {}
    }
    call(etDispatchEvent, el, new PtrEv('pointerup', ptrInit));
    call(etDispatchEvent, el, new MouseEv('mouseup', ptrInit));

    if (htmlClick) {
      try {
        call(htmlClick, el);
      } catch (_) {
        if (typeof el.click === 'function') {
          el.click();
        } else {
          call(etDispatchEvent, el, new MouseEv('click', ptrInit));
        }
      }
    } else if (typeof el.click === 'function') {
      el.click();
    } else {
      call(etDispatchEvent, el, new MouseEv('click', ptrInit));
    }

    const clickEffects = opClickEffects();
    return {
      ok: true,
      x: aimed.x,
      y: aimed.y,
      watched: clickEffects.watched,
      navigated: clickEffects.navigated,
      node_id: target.node_id,
      name: target.name,
      role: target.role,
    };
  }

  function opTx(params) {
    const steps = arrayIsArray(params.steps) ? params.steps : [];
    const stopOnError = params.stop_on_error !== false;
    const results = [];
    let stoppedEarly = false;
    let fallbackFrom = null;
    let navigated = false;
    let watched = false;
    let lastPoint = null;

    for (let i = 0; i < steps.length; i++) {
      const step = steps[i] || {};
      const stepOp = step.op;
      let stepRes;

      if (stepOp === 'type') {
        stepRes = opTxType(step);
      } else if (stepOp === 'select') {
        stepRes = opSelect(step);
      } else if (stepOp === 'scroll') {
        const target = resolveTargetEl(step);
        stepRes = target.ok ? aimElement(target.el, { force: true }) : target;
      } else if (stepOp === 'click') {
        stepRes = opTxClick(step);
      } else {
        stepRes = { ok: false, error: 'Unknown tx step op: ' + String(stepOp) };
      }

      if (stepRes && typeof stepRes.x === 'number' && typeof stepRes.y === 'number') {
        lastPoint = { x: stepRes.x, y: stepRes.y };
      }

      if (stepOp === 'type' && stepRes && stepRes.fallback_cdp) {
        return {
          ok: true,
          results: results,
          stopped_early: false,
          fallback_from: i,
          navigated: navigated,
          watched: watched,
          last_point: lastPoint,
          extract: null,
        };
      }

      if (!stepRes || !stepRes.ok) {
        results[results.length] = stepRes || { ok: false, error: 'Step failed' };
        if (stopOnError) {
          stoppedEarly = true;
          break;
        }
        continue;
      }

      results[results.length] = stepRes;

      if (stepOp === 'click') {
        if (stepRes.watched) watched = true;
        if (stepRes.navigated) {
          navigated = true;
          if (i + 1 < steps.length) {
            fallbackFrom = i + 1;
            break;
          }
        }
      }
    }

    let extract = null;
    if (
      params.then_extract &&
      typeof params.then_extract === 'object' &&
      !stoppedEarly &&
      fallbackFrom === null &&
      !navigated
    ) {
      extract = opExtract(params.then_extract);
    }

    return {
      ok: true,
      results: results,
      stopped_early: stoppedEarly,
      fallback_from: fallbackFrom,
      navigated: navigated,
      watched: watched,
      last_point: lastPoint,
      extract: extract,
    };
  }

  // --- Op: watch_arm / watch_cancel (Push-based DOM & navigation watch) ---
  const activeWatches = new _Map();
  const observedWatchDocs = new _Set();
  const watchedIframes = new _Set();
  let watchObserver = null;
  let watchNavListenersInstalled = false;

  function activeWatchCount() {
    return getMapSize ? call(getMapSize, activeWatches) : activeWatches.size;
  }

  function getWatchCurrentUrl() {
    try {
      if (getLocationHref && win && win.location) {
        const href = call(getLocationHref, win.location);
        if (typeof href === 'string') return href;
      }
    } catch (_) {}
    try {
      if (getDocURL) {
        const u = call(getDocURL, doc);
        if (typeof u === 'string' && u.length > 0) return u;
      }
    } catch (_) {}
    try {
      if (win && win.location && typeof win.location.href === 'string') {
        return win.location.href;
      }
    } catch (_) {}
    return '';
  }

  function isWatchElVisible(el) {
    if (!el || !isElConnected(el)) return false;
    let rect;
    try {
      rect = getRect(el);
    } catch (_) {
      return false;
    }
    if (!rect || !(rect.width > 0 && rect.height > 0)) return false;
    const style = getElComputedStyle(el, null);
    if (!style) return false;
    const display = getStyleProp(style, 'display');
    const visibility = getStyleProp(style, 'visibility');
    if (display === 'none' || visibility === 'hidden' || visibility === 'collapse') return false;
    const opacityStr = getStyleProp(style, 'opacity');
    if (opacityStr !== '') {
      const opacity = _parseFloat(opacityStr);
      if (!_isNaN(opacity) && opacity <= 0) return false;
    }
    return true;
  }

  function collectSameOriginFrameDocs(rootDoc, maxDepth) {
    const out = [];
    const seen = new _Set();
    if (!rootDoc || !docGetElementsByTagName) return out;
    call(setAdd, seen, rootDoc);
    function visit(d, depth) {
      if (depth >= maxDepth) return;
      for (const tag of ['iframe', 'frame']) {
        let coll = null;
        try {
          coll = call(docGetElementsByTagName, d, tag);
        } catch (_) {
          continue;
        }
        const len = collLength(coll);
        for (let i = 0; i < len; i++) {
          const child = getAccessibleIframeDoc(coll[i]);
          if (child && !call(setHas, seen, child)) {
            call(setAdd, seen, child);
            out[out.length] = child;
            visit(child, depth + 1);
          }
        }
      }
    }
    visit(rootDoc, 0);
    return out;
  }

  function bodyHasText(targetDoc, text) {
    const body = getDocBody ? call(getDocBody, targetDoc) : null;
    if (!body) return false;
    let txt = null;
    if (getInnerText) {
      try {
        txt = call(getInnerText, body);
      } catch (_) {
        txt = null;
      }
    }
    if (typeof txt !== 'string' && getTextContent) {
      try {
        txt = call(getTextContent, body);
      } catch (_) {
        txt = null;
      }
    }
    return typeof txt === 'string' && call(strIndexOf, txt, text) !== -1;
  }

  function evaluateSingleWatchCondition(cond) {
    if (!cond || typeof cond !== 'object') return false;
    const kind = cond.kind;
    if (kind === 'selector') {
      const sel = typeof cond.selector === 'string' ? cond.selector : '';
      if (!sel) return false;
      let el = null;
      try {
        el = call(docQuerySelector, doc, sel);
      } catch (_) {
        return false;
      }
      const state = cond.state || 'attached';
      if (state === 'attached') return Boolean(el);
      if (state === 'detached') return !el;
      if (state === 'visible') return isWatchElVisible(el);
      if (state === 'hidden') return !isWatchElVisible(el);
      return false;
    }
    if (kind === 'text') {
      if (typeof cond.text !== 'string') return false;
      if (bodyHasText(doc, cond.text)) return true;
      for (const frameDoc of collectSameOriginFrameDocs(doc, 3)) {
        if (bodyHasText(frameDoc, cond.text)) return true;
      }
      return false;
    }
    if (kind === 'url') {
      if (typeof cond.url !== 'string') return false;
      const href = getWatchCurrentUrl();
      return call(strIndexOf, href, cond.url) !== -1;
    }
    if (kind === 'attribute') {
      const sel = typeof cond.selector === 'string' ? cond.selector : '';
      const attr = typeof cond.attribute === 'string' ? cond.attribute : '';
      if (!sel || !attr) return false;
      let el = null;
      try {
        el = call(docQuerySelector, doc, sel);
      } catch (_) {
        return false;
      }
      if (!el) return false;
      if (cond.value !== undefined && cond.value !== null) {
        return getAttr(el, attr) === String(cond.value);
      }
      return hasAttr(el, attr);
    }
    return false;
  }

  function evaluateWatchSpec(spec) {
    if (!spec || typeof spec !== 'object') return null;
    if (spec.kind === 'any') {
      const conditions = arrayIsArray(spec.conditions) ? spec.conditions : [];
      for (let i = 0; i < conditions.length; i++) {
        const cond = conditions[i];
        if (evaluateSingleWatchCondition(cond)) {
          return { kind: cond.kind, index: i };
        }
      }
      return null;
    }
    if (evaluateSingleWatchCondition(spec)) {
      return { kind: spec.kind };
    }
    return null;
  }

  function toggleWatchNavListeners(add) {
    const fn = add ? etAddEventListener : etRemoveEventListener;
    const targets = [
      [_navigation, 'navigate'],
      [_navigation, 'currententrychange'],
      [win, 'popstate'],
      [win, 'hashchange'],
    ];
    for (let i = 0; i < targets.length; i++) {
      if (targets[i][0]) {
        safeCall(fn, targets[i][0], undefined, targets[i][1], evaluateActiveWatches);
      }
    }
    watchNavListenersInstalled = add;
  }

  function onWatchMutationOrFrameLoad() {
    syncWatchFrameObservers();
    evaluateActiveWatches();
  }

  function observeWatchDoc(targetDoc) {
    if (call(setHas, observedWatchDocs, targetDoc)) return;
    const targetRoot = (getDocElement ? call(getDocElement, targetDoc) : null) || targetDoc;
    if (!targetRoot) return;
    try {
      call(moObserve, watchObserver, targetRoot, {
        childList: true,
        subtree: true,
        attributes: true,
        characterData: true,
      });
      call(setAdd, observedWatchDocs, targetDoc);
    } catch (_) {}
  }

  function attachWatchFrameListeners(targetDoc) {
    if (!docGetElementsByTagName) return;
    for (const tag of ['iframe', 'frame']) {
      let coll = null;
      try {
        coll = call(docGetElementsByTagName, targetDoc, tag);
      } catch (_) {
        continue;
      }
      const len = collLength(coll);
      for (let j = 0; j < len; j++) {
        const frameEl = coll[j];
        if (frameEl && !call(setHas, watchedIframes, frameEl)) {
          safeCall(etAddEventListener, frameEl, undefined, 'load', onWatchMutationOrFrameLoad);
          call(setAdd, watchedIframes, frameEl);
        }
      }
    }
  }

  function syncWatchFrameObservers() {
    if (!watchObserver) return;
    const docs = [doc, ...collectSameOriginFrameDocs(doc, 3)];
    for (const targetDoc of docs) {
      if (!targetDoc) continue;
      observeWatchDoc(targetDoc);
      attachWatchFrameListeners(targetDoc);
    }
  }

  function teardownWatchListeners() {
    if (watchObserver) {
      safeCall(moDisconnect, watchObserver, undefined);
      watchObserver = null;
    }
    call(setForEach, watchedIframes, function(frameEl) {
      safeCall(etRemoveEventListener, frameEl, undefined, 'load', onWatchMutationOrFrameLoad);
    });
    call(setClear, watchedIframes);
    call(setClear, observedWatchDocs);
    if (watchNavListenersInstalled) {
      toggleWatchNavListeners(false);
    }
  }

  function evaluateActiveWatches() {
    if (activeWatchCount() === 0) return;
    const triggered = [];
    call(mapForEach, activeWatches, function(spec, watchIdKey) {
      const matched = evaluateWatchSpec(spec);
      if (matched) {
        triggered[triggered.length] = { id: watchIdKey, matched: matched };
      }
    });
    if (triggered.length === 0) return;
    for (let i = 0; i < triggered.length; i++) {
      call(mapDelete, activeWatches, triggered[i].id);
    }
    if (activeWatchCount() === 0) {
      teardownWatchListeners();
    }
    for (let i = 0; i < triggered.length; i++) {
      try {
        if (typeof notifyWatch === 'function') {
          notifyWatch(triggered[i].id, jsonStringify(triggered[i].matched));
        }
      } catch (_) {}
    }
  }

  function ensureWatchListeners() {
    ensureTeardownHook();
    if (!watchObserver) {
      try {
        watchObserver = new _MutationObserver(onWatchMutationOrFrameLoad);
      } catch (_) {}
    }
    syncWatchFrameObservers();
    if (!watchNavListenersInstalled) {
      toggleWatchNavListeners(true);
    }
  }

  function isValidWatchSpec(params) {
    if (!params || typeof params !== 'object') return false;
    const kind = params.kind;
    if (kind === 'selector' || kind === 'text' || kind === 'url' || kind === 'attribute') {
      return true;
    }
    if (kind === 'any') {
      return arrayIsArray(params.conditions) && params.conditions.length > 0;
    }
    return false;
  }

  function opWatchArm(params) {
    if (!params || params.watch_id === undefined || params.watch_id === null) {
      return { ok: false, error: 'Missing watch_id' };
    }
    if (!isValidWatchSpec(params)) {
      return { ok: false, error: 'Invalid watch kind or conditions' };
    }
    const immediateMatch = evaluateWatchSpec(params);
    if (immediateMatch) {
      return { ok: true, immediate: true, matched: immediateMatch };
    }
    const watchKey = String(params.watch_id);
    call(mapSet, activeWatches, watchKey, params);
    ensureWatchListeners();
    return { ok: true, immediate: false };
  }

  function opWatchCancel(params) {
    if (!params || params.watch_id === undefined || params.watch_id === null) {
      return { ok: false, error: 'Missing watch_id' };
    }
    const watchKey = String(params.watch_id);
    call(mapDelete, activeWatches, watchKey);
    if (activeWatchCount() === 0) {
      teardownWatchListeners();
    }
    return { ok: true };
  }

  function teardownAll() {
    teardownDirtyObservers();
    teardownClickWatch();
    if (mapClear) {
      try {
        call(mapClear, activeWatches);
      } catch (_) {}
    }
    teardownWatchListeners();
    if (mapClear) {
      try {
        call(mapClear, idToRef);
      } catch (_) {}
    }
    assignsSinceSweep = 0;
    if (teardownHookInstalled) {
      teardownHookInstalled = false;
      try {
        call(etRemoveEventListener, win, 'pagehide', onPageHide, PAGEHIDE_LISTENER_OPTS);
      } catch (_) {}
    }
  }

  function opTeardown() {
    teardownAll();
    return { ok: true };
  }

  // --- Dispatcher ---
  const OP_HANDLERS = Object.assign(Object.create(null), {
    extract: opExtract,
    aim: opAim,
    click_effects: opClickEffects,
    focus_clear: opFocusClear,
    verify_value: opVerifyValue,
    select: opSelect,
    mark_file_input: opMarkFileInput,
    unmark_file_input: opUnmarkFileInput,
    locate: opLocate,
    tx: opTx,
    tx_type: opTxType,
    tx_click: opTxClick,
    watch_arm: opWatchArm,
    watch_cancel: opWatchCancel,
    teardown: opTeardown,
    detach: opTeardown,
  });

  return function handle(op, paramsJson) {
    try {
      const params =
        typeof paramsJson === 'string' && paramsJson.length > 0 ? jsonParse(paramsJson) : {};
      const handler = typeof op === 'string' ? OP_HANDLERS[op] : null;
      const result = handler ? handler(params || {}) : { ok: false, error: 'Unknown agent op: ' + op };
      return jsonStringify(result);
    } catch (err) {
      const msg = err && typeof err.message === 'string' ? err.message : 'Renderer agent op failed';
      return jsonStringify({ ok: false, error: msg });
    }
  };
})
