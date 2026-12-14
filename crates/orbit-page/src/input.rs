//! Element interaction: click, type, paste, hover, drag, scroll, select, and keys.

use std::{
    collections::HashSet,
    thread,
    time::{Duration, Instant},
};

use orbit_agent_core::input::{
    replies,
    scroll_settle::{self, ScrollAxis, ScrollReport, ScrollWatch},
};
use serde_json::{json, Value};

use crate::{
    eval::extract_eval_result,
    session::gone_or_failed,
    snapshot::{parse_renderer_json, renderer_aim_xy, renderer_call},
    InputMode, Page, Trouble, TypeOutcome,
};

/// The DevTools object group holding a watched scroll chain.
const SCROLL_WATCH_GROUP: &str = "orbit-scroll-watch";
/// How long one sample of a watched scroll may take.
const SCROLL_SAMPLE_TIMEOUT: Duration = Duration::from_millis(250);
/// Collects the elements under `(x, y)` (through open shadow roots and slots)
/// up to the document, then the window. Marks the chain `blind` when the
/// point is over a frame whose scrolling it cannot see.
const SCROLL_CHAIN_JS: &str = r#"(x, y) => {
    let el = document.elementFromPoint(x, y);
    for (let i = 0; el && el.shadowRoot && i < 32; i++) {
        const inner = el.shadowRoot.elementFromPoint(x, y);
        if (!inner || inner === el) break;
        el = inner;
    }
    if (el && /^(IFRAME|FRAME|EMBED|OBJECT)$/.test(el.nodeName)) {
        throw new Error('blind: the wheel is over a frame');
    }
    const chain = [];
    for (let n = el, i = 0; n && i < 512; i++) {
        if (n.nodeType === 1) chain.push(n);
        const parent = n.assignedSlot || n.parentNode;
        n = parent && parent.nodeType === 11 ? parent.host : parent;
    }
    chain.push(window);
    return chain;
}"#;
/// Reads the offsets of a chain from `SCROLL_CHAIN_JS` as
/// `[x0, y0, x1, y1, ...]`.
const SCROLL_SAMPLE_JS: &str = r#"function () {
    const out = [];
    for (let i = 0; i < this.length; i++) {
        const n = this[i];
        if (n === window) out.push(window.scrollX || 0, window.scrollY || 0);
        else out.push(n.scrollLeft || 0, n.scrollTop || 0);
    }
    return out;
}"#;

/// How long `settle_after_action` waits to see if an action triggered navigation.
const SETTLE_DETECT: Duration = Duration::from_millis(15);
/// How long to wait for the page to say whether a click navigated it.
const CLICK_EFFECTS: Duration = Duration::from_millis(250);
/// How long `settle_after_action` waits for a requested main-frame navigation
/// (form submit, script) to start loading before giving up on it.
const PENDING_NAV_GRACE: Duration = Duration::from_secs(1);

/// Reads a `{kind, type, value}` field readback, from the renderer or from a
/// DevTools call.
pub(crate) fn field_readback(answer: &Value) -> Option<replies::FieldReadback> {
    replies::FieldReadback::from_parts(
        answer["kind"].as_str()?,
        answer["type"].as_str().unwrap_or_default(),
        answer["value"].as_str().unwrap_or_default(),
    )
}

pub(crate) fn modifiers_bitmask(modifiers: &[String]) -> i64 {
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

use orbit_agent_core::input::pointer::{button_bitmask, interpolate_drag_points};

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
pub(crate) fn mac_editing_commands(code: &str, held: i64) -> Vec<&'static str> {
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

/// Whether a DOM node, as `DOM.describeNode` or `DOM.getFlattenedDocument`
/// lists it, is a field whose value is a secret: a password, a card's details,
/// or a one-time code.
pub(crate) fn is_secret_field(node: &Value) -> bool {
    let is_input = node["nodeName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("input"));
    let is_textarea = node["nodeName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("textarea"));
    if !is_input && !is_textarea {
        return false;
    }
    // Attributes come as a flat list: name, value, name, value.
    let attributes: Vec<&str> = node["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let attribute = |name: &str| {
        attributes
            .chunks(2)
            .find(|pair| pair[0].eq_ignore_ascii_case(name))
            .and_then(|pair| pair.get(1))
            .map(|value| value.to_ascii_lowercase())
    };
    if is_input && attribute("type").as_deref() == Some("password") {
        return true;
    }
    attribute("autocomplete").is_some_and(|fill| {
        fill.split_whitespace().any(|token| {
            token.starts_with("cc-")
                || matches!(token, "one-time-code" | "current-password" | "new-password")
        })
    })
}

/// A key as DevTools wants it described.
pub(crate) struct Key {
    pub(crate) key: String,
    pub(crate) code: String,
    pub(crate) virtual_key: u32,
    /// What it writes, if anything.
    pub(crate) text: Option<String>,
}

impl Key {
    pub(crate) fn named(name: &str) -> Option<Self> {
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

impl Page {
    /// Targeted lookup of secret fields (passwords, cards, one-time codes)
    /// across the target document and same-process subframes (or an OOPIF
    /// `child_session` when `Some`) without serializing the entire DOM via
    /// `DOM.getFlattenedDocument`.
    pub(crate) fn secret_fields_targeted_on(
        &self,
        child_session: Option<&str>,
    ) -> Result<HashSet<i64>, String> {
        self.call_on(child_session, "DOM.enable", json!({}))?;
        let _ = self.call_on(child_session, "DOM.getDocument", json!({ "depth": 0 }));
        let search = self.call_on(
            child_session,
            "DOM.performSearch",
            json!({
                "query": "input[type=\"password\"], input[autocomplete], textarea[autocomplete]",
                "includeUserAgentShadowDOM": true,
            }),
        )?;
        let search_id = search["searchId"]
            .as_str()
            .ok_or_else(|| "DOM.performSearch returned no searchId".to_string())?;
        let count = search["resultCount"].as_u64().unwrap_or(0);
        let mut hidden = HashSet::new();
        let fetch_res = if count > 0 {
            self.call_on(
                child_session,
                "DOM.getSearchResults",
                json!({
                    "searchId": search_id,
                    "fromIndex": 0,
                    "toIndex": count,
                }),
            )
        } else {
            Ok(json!({ "nodeIds": [] }))
        };
        if let Ok(results) = fetch_res {
            if let Some(node_ids) = results["nodeIds"].as_array() {
                for id in node_ids.iter().filter_map(Value::as_i64) {
                    if id == 0 {
                        continue;
                    }
                    if let Ok(described) =
                        self.call_on(child_session, "DOM.describeNode", json!({ "nodeId": id }))
                    {
                        let node = &described["node"];
                        if is_secret_field(node) {
                            if let Some(backend_id) = node["backendNodeId"].as_i64() {
                                hidden.insert(backend_id);
                            }
                        }
                    }
                }
            }
        }
        let _ = self.call_on(
            child_session,
            "DOM.discardSearchResults",
            json!({ "searchId": search_id }),
        );
        Ok(hidden)
    }

    /// Reads the center of `node` from `DOM.getContentQuads` without scrolling.
    fn quads_middle_in(
        &self,
        child_session: Option<&str>,
        node: i64,
    ) -> Result<(f64, f64), Trouble> {
        let quads = self
            .call_on(
                child_session,
                "DOM.getContentQuads",
                json!({ "backendNodeId": node }),
            )
            .map_err(gone_or_failed)?;
        let quad = quads["quads"]
            .as_array()
            .and_then(|quads| quads.first())
            .and_then(Value::as_array)
            .filter(|quad| quad.len() == 8);
        let Some(quad) = quad else {
            return Err(Trouble::Failed(
                "The element takes up no room on the page, so there is nowhere to click it.".into(),
            ));
        };
        let at = |index: usize| quad[index].as_f64().unwrap_or(0.);
        let x = (at(0) + at(2) + at(4) + at(6)) / 4.;
        let y = (at(1) + at(3) + at(5) + at(7)) / 4.;
        Ok((x, y))
    }

    /// The middle of an element in `child_session` (or the main frame when
    /// `None`), after bringing it into view.
    pub fn middle_of_in(
        &self,
        child_session: Option<&str>,
        node: i64,
    ) -> Result<(f64, f64), Trouble> {
        self.call_on(
            child_session,
            "DOM.scrollIntoViewIfNeeded",
            json!({ "backendNodeId": node }),
        )
        .map_err(gone_or_failed)?;
        self.quads_middle_in(child_session, node)
    }

    /// Races one animation frame against an 18ms timer. The CDP deadline
    /// bounds the wait when a background OSR tab throttles both callbacks.
    fn wait_one_frame(&self, child_session: Option<&str>) {
        let _ = self.call_on_timeout(
            child_session,
            "Runtime.evaluate",
            json!({
                "expression": "new Promise((resolve) => { const t = setTimeout(resolve, 18); requestAnimationFrame(() => { clearTimeout(t); resolve(); }); })",
                "awaitPromise": true,
                "returnByValue": true,
            }),
            Duration::from_millis(250),
        );
    }

    /// What is on top at a point, if it is not `node`, something inside it,
    /// or something it is inside.
    fn cover_at_in(
        &self,
        child_session: Option<&str>,
        node: i64,
        (x, y): (f64, f64),
    ) -> Result<Option<String>, Trouble> {
        let hit = self.call_on(
            child_session,
            "DOM.getNodeForLocation",
            json!({ "x": x.round() as i64, "y": y.round() as i64, "includeUserAgentShadowDOM": true }),
        );
        // Nothing there to hit, as outside the view: let the click say.
        let Some(hit) = hit.ok().and_then(|hit| hit["backendNodeId"].as_i64()) else {
            return Ok(None);
        };
        if hit == node {
            return Ok(None);
        }
        let target = self.object_of_in(child_session, node)?;
        let Ok(other) = self.object_of_in(child_session, hit) else {
            return Ok(None);
        };
        let answer = self.run_on_in(
            child_session,
            &target,
            "function(hit) {
                const inside = (outer, inner) => {
                    for (let node = inner; node; node = node.parentNode || node.host) {
                        if (node === outer) return true;
                    }
                    return false;
                };
                if (inside(this, hit) || inside(hit, this)) return '';
                const element = hit.nodeType === 1 ? hit : hit.parentElement;
                if (!element) return '';
                const text = (element.innerText || element.getAttribute('aria-label') || '')
                    .trim().replace(/\\s+/g, ' ').slice(0, 80);
                const name = element.tagName.toLowerCase()
                    + (element.id ? '#' + element.id : '');
                return text ? name + ' \"' + text + '\"' : name;
            }",
            &[json!({ "objectId": other })],
        )?;
        Ok(answer
            .as_str()
            .filter(|cover| !cover.is_empty())
            .map(str::to_string))
    }

    /// The JavaScript object for an element, to run one of our functions on.
    fn object_of_in(&self, child_session: Option<&str>, node: i64) -> Result<String, Trouble> {
        let resolved = self
            .call_on(
                child_session,
                "DOM.resolveNode",
                json!({ "backendNodeId": node }),
            )
            .map_err(gone_or_failed)?;
        resolved["object"]["objectId"]
            .as_str()
            .map(str::to_string)
            .ok_or(Trouble::Gone)
    }

    /// Runs one of the functions in this file with an element as `this`.
    fn run_on_in(
        &self,
        child_session: Option<&str>,
        object: &str,
        function: &str,
        arguments: &[Value],
    ) -> Result<Value, Trouble> {
        let answer = self.call_on(
            child_session,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object,
                "functionDeclaration": function,
                "arguments": arguments,
                "returnByValue": true,
            }),
        )?;
        extract_eval_result(answer)
    }

    /// Dispatches a CDP input command that may synchronously trigger a JS
    /// modal dialog (`alert` / `confirm` / `prompt`). Chromium blocks the CDP
    /// reply until the dialog is dismissed, while immediately emitting
    /// `Page.javascriptDialogOpening` on the event pump. This helper returns
    /// `Ok(())` as soon as `TabState::pending_dialog` becomes `Some`, so the
    /// caller can surface `receipt.dialog` without timing out.
    fn call_input_dialog_aware(
        &self,
        child_session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        self.session
            .call_pipeline_dialog_aware(child_session, &[(method, params)], Duration::from_secs(10))
            .map(|_| ())
    }

    fn mouse_in(
        &self,
        child_session: Option<&str>,
        kind: &str,
        (x, y): (f64, f64),
        more: Value,
    ) -> Result<(), String> {
        let mut event = json!({ "type": kind, "x": x, "y": y });
        if let (Some(event), Some(more)) = (event.as_object_mut(), more.as_object()) {
            event.extend(more.clone());
        }
        if kind == "mouseReleased" {
            self.call_input_dialog_aware(child_session, "Input.dispatchMouseEvent", event)
        } else {
            self.call_on(child_session, "Input.dispatchMouseEvent", event)
                .map(|_| ())
        }
    }

    /// Returns whether the tab is still on `before_loader` / `before_nav_seq`
    /// with no dialog, close, or pending/active navigation.
    fn is_tab_quiet(&self, before_loader: &str, before_nav_seq: u64) -> bool {
        let st = self.lock_state();
        !st.dead
            && st.pending_dialog.is_none()
            && !st.loading
            && st.pending_nav.is_none()
            && st.nav_seq == before_nav_seq
            && st.loader_id.as_deref().is_none_or(|id| id == before_loader)
    }

    /// After a plain left click in the main frame, which `aim` armed the
    /// page's click watch for: whether the click started no navigation. The
    /// Navigation API's `navigate` event fires while the click is dispatched,
    /// so the page knows by the time the click is acknowledged, and
    /// [`Self::settle_after_action`]'s wait to see is not needed. `false`
    /// whenever anything is unclear, which leaves it to that wait.
    fn click_changed_nothing(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        before_loader: &str,
        before_nav_seq: u64,
    ) -> bool {
        // A page held by a dialog cannot answer; the settle returns at
        // once for it anyway.
        if !self.is_tab_quiet(before_loader, before_nav_seq) {
            return false;
        }
        let Ok(payload) = bridge.request_frame(frame_id, "click_effects", "{}", CLICK_EFFECTS)
        else {
            return false;
        };
        let Ok(resp) = parse_renderer_json(&payload.bytes) else {
            return false;
        };
        resp["watched"].as_bool() == Some(true) && resp["navigated"].as_bool() == Some(false)
    }

    /// Event-driven settle after an action: waits up to 15ms on `TabState`
    /// `Condvar` to detect whether navigation started. If not, returns `None`
    /// immediately; if navigation started, waits until `!loading` (up to
    /// `follow_timeout`) and returns the new URL.
    pub fn settle_after_action(
        &self,
        before_loader: &str,
        before_nav_seq: u64,
        follow_timeout: Duration,
    ) -> Option<String> {
        let (lock, cvar) = &*self.session.state;
        let detect_deadline = Instant::now() + SETTLE_DETECT;
        let mut st = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if st.pending_dialog.is_some() {
            return None;
        }
        while !st.dead
            && st.pending_dialog.is_none()
            && !st.loading
            && st.nav_seq == before_nav_seq
            && st.loader_id.as_deref().is_none_or(|id| id == before_loader)
        {
            let Some(rem) = detect_deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (guard, result) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st = guard;
            if result.timed_out() {
                break;
            }
        }
        if st.pending_dialog.is_some() {
            return None;
        }

        let navigated = st.loading
            || st.nav_seq > before_nav_seq
            || st
                .loader_id
                .as_deref()
                .is_some_and(|id| id != before_loader);
        if !navigated {
            return None;
        }

        let now = Instant::now();
        let follow_deadline = now + follow_timeout;
        // A requested navigation that never starts loading (cancelled, or
        // turned into a download) only holds the action this long.
        let pending_deadline = now + PENDING_NAV_GRACE;
        loop {
            if st.dead || st.pending_dialog.is_some() {
                break;
            }
            let deadline = if st.loading {
                follow_deadline
            } else if st.pending_nav.is_some() {
                pending_deadline.min(follow_deadline)
            } else {
                break;
            };
            let Some(rem) = deadline
                .checked_duration_since(Instant::now())
                .filter(|rem| !rem.is_zero())
            else {
                break;
            };
            let (guard, _) = cvar
                .wait_timeout(st, rem)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st = guard;
        }
        // Still loading a requested navigation: say where it is going.
        if st.loading {
            if let Some(url) = st.pending_nav.clone().filter(|u| !u.is_empty()) {
                return Some(url);
            }
        }
        let committed = st.main_url.clone();
        drop(st);
        // `location.href` can fail while a document is being swapped; the
        // last committed main-frame URL is the same answer.
        self.address().ok().filter(|u| !u.is_empty()).or(committed)
    }

    /// TOCTOU-free single-call click: scrolls into view, waits one short
    /// animation frame (and briefly stabilizes only if moving), checks
    /// occlusion unless `force`, dispatches click, and settles via events.
    /// Routes CDP commands to `child_session` when the target element lives
    /// inside an OOPIF iframe.
    pub fn click_node_in(
        &self,
        child_session: Option<&str>,
        node: i64,
        button: &str,
        double: bool,
        force: bool,
    ) -> Result<(f64, f64, Option<String>), Trouble> {
        let before_loader = self.document()?;
        let before_nav_seq = self.nav_seq();

        let at1 = self.middle_of_in(child_session, node)?;
        self.wait_one_frame(child_session);
        let at2 = self.quads_middle_in(child_session, node)?;
        let mut at = at2;
        if (at1.0 - at2.0).hypot(at1.1 - at2.1) > 1.0 {
            let deadline = Instant::now() + Duration::from_millis(60);
            let mut prev = at2;
            while Instant::now() < deadline {
                self.wait_one_frame(child_session);
                let cur = self.quads_middle_in(child_session, node)?;
                let dist = (prev.0 - cur.0).hypot(prev.1 - cur.1);
                at = cur;
                if dist <= 1.0 {
                    break;
                }
                prev = cur;
            }
        }
        if !force {
            if let Some(cover) = self.cover_at_in(child_session, node, at)? {
                return Err(Trouble::Covered(cover));
            }
        }
        self.click_at_in(child_session, at, button, double)?;
        let went =
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10));
        Ok((at.0, at.1, went))
    }

    /// TOCTOU-free single-call type: scrolls/focuses/clears if `node` is given,
    /// inserts text, verifies input value (with single native-setter fallback),
    /// and settles only when `submit` is true. Routes CDP commands to
    /// `child_session` when the target element lives inside an OOPIF iframe.
    pub fn type_into_in(
        &self,
        child_session: Option<&str>,
        node: Option<i64>,
        text: &str,
        clear: bool,
        submit: bool,
    ) -> Result<TypeOutcome, Trouble> {
        let before_loader = self.document()?;
        let before_nav_seq = self.nav_seq();
        let mut at = None;

        if let Some(n) = node {
            at = Some(self.middle_of_in(child_session, n)?);
            self.call_on(child_session, "DOM.focus", json!({ "backendNodeId": n }))
                .map_err(|_| {
                    Trouble::Failed(
                        "That element can't be typed in: it doesn't take the keyboard.".into(),
                    )
                })?;
            if clear {
                let object = self.object_of_in(child_session, n)?;
                self.run_on_in(
                    child_session,
                    &object,
                    "function() {
                        if (typeof this.select === 'function') this.select();
                        else document.execCommand('selectAll', false, null);
                    }",
                    &[],
                )?;
                self.press_in(child_session, "Backspace", &[])?;
            }
        }

        self.call_on(child_session, "Input.insertText", json!({ "text": text }))?;

        let mut readback = None;
        if let (Some(n), false) = (node, submit) {
            if let Ok(object) = self.object_of_in(child_session, n) {
                // Falls back to the native setter once, then reads the value
                // back so the reply can say when the field didn't take it.
                let answer = self.run_on_in(
                    child_session,
                    &object,
                    "function(expected, wasClear) {
                        const isInput = this instanceof HTMLInputElement;
                        if (!(isInput || this instanceof HTMLTextAreaElement)) {
                            if (this.isContentEditable) {
                                return { kind: 'editable', type: '', value: this.innerText || '' };
                            }
                            return {};
                        }
                        const readback = () => ({
                            kind: isInput ? 'input' : 'textarea',
                            type: isInput ? String(this.type || '').toLowerCase() : '',
                            value: this.value || '',
                        });
                        const current = this.value || '';
                        const mismatch = wasClear
                            ? (current !== expected)
                            : (expected.length > 0 && current.length === 0);
                        if (!mismatch) return readback();
                        const proto = isInput
                            ? HTMLInputElement.prototype
                            : HTMLTextAreaElement.prototype;
                        const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                        if (desc && desc.set) desc.set.call(this, expected);
                        else this.value = expected;
                        this.dispatchEvent(new Event('input', { bubbles: true }));
                        this.dispatchEvent(new Event('change', { bubbles: true }));
                        return readback();
                    }",
                    &[json!({ "value": text }), json!({ "value": clear })],
                );
                readback = answer.ok().as_ref().and_then(field_readback);
            }
        }

        let went = if submit {
            self.press_in(child_session, "Enter", &[])?;
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        } else {
            None
        };

        Ok((at, went, readback))
    }

    /// Pastes `text` (and optional `html`) into the currently focused element
    /// without touching the macOS system clipboard (`NSPasteboard`).
    ///
    /// Dispatches a synthetic `ClipboardEvent('paste', { clipboardData })` so
    /// rich editors and unfocused background OSR windows handle paste reliably,
    /// falling back to `execCommand('insertHTML')` / `Input.insertText` when
    /// not intercepted.
    pub fn paste(&self, text: &str, html: Option<&str>) -> Result<(), Trouble> {
        let text_js = Value::from(text).to_string();
        let html_js = match html {
            Some(h) => Value::from(h).to_string(),
            None => "null".to_string(),
        };
        let expr = format!(
            "(() => {{
                const text = {text_js};
                const html = {html_js};
                const target = document.activeElement || document.body || document.documentElement;
                if (!target) return false;
                try {{
                    const dt = new DataTransfer();
                    dt.setData('text/plain', text);
                    if (html !== null) dt.setData('text/html', html);
                    const ev = new ClipboardEvent('paste', {{
                        bubbles: true,
                        cancelable: true,
                        clipboardData: dt,
                    }});
                    target.dispatchEvent(ev);
                    if (ev.defaultPrevented) return true;
                }} catch (_) {{}}
                if (html !== null && target.isContentEditable) {{
                    try {{
                        if (document.execCommand('insertHTML', false, html)) return true;
                    }} catch (_) {{}}
                }}
                return false;
            }})()"
        );

        let handled = self
            .ask(&expr)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !handled {
            self.call("Input.insertText", json!({ "text": text }))?;
        }
        Ok(())
    }

    /// Clicks at a point of the page's view.
    pub fn click_at(&self, at: (f64, f64), button: &str, double: bool) -> Result<(), Trouble> {
        self.click_at_in(None, at, button, double)
    }

    fn click_at_in(
        &self,
        child_session: Option<&str>,
        at: (f64, f64),
        button: &str,
        double: bool,
    ) -> Result<(), Trouble> {
        let mut events = Vec::with_capacity(if double { 5 } else { 3 });
        events.push(json!({ "type": "mouseMoved", "x": at.0, "y": at.1 }));
        for count in 1..=if double { 2 } else { 1 } {
            events.push(json!({
                "type": "mousePressed",
                "x": at.0,
                "y": at.1,
                "button": button,
                "clickCount": count,
            }));
            events.push(json!({
                "type": "mouseReleased",
                "x": at.0,
                "y": at.1,
                "button": button,
                "clickCount": count,
            }));
        }
        let commands: Vec<(&str, Value)> = events
            .into_iter()
            .map(|ev| ("Input.dispatchMouseEvent", ev))
            .collect();
        self.session.call_pipeline_dialog_aware(
            child_session,
            &commands,
            Duration::from_secs(10),
        )?;
        Ok(())
    }

    /// Moves the pointer to a point of the page's view.
    pub fn hover_at(&self, at: (f64, f64)) -> Result<(), Trouble> {
        Ok(self.mouse_in(None, "mouseMoved", at, json!({}))?)
    }

    /// Brings `node` (in `child_session` if inside an OOPIF iframe) into view
    /// and moves the pointer to its center.
    pub fn hover_node_in(
        &self,
        child_session: Option<&str>,
        node: i64,
    ) -> Result<(f64, f64), Trouble> {
        let at = self.middle_of_in(child_session, node)?;
        self.mouse_in(child_session, "mouseMoved", at, json!({}))?;
        Ok(at)
    }

    /// Brings an element in `child_session` (or main frame) into view.
    pub fn scroll_to_in(&self, child_session: Option<&str>, node: i64) -> Result<(), Trouble> {
        self.middle_of_in(child_session, node).map(|_| ())
    }

    /// Scrolls the page by `(dx, dy)` pixels, as a wheel over its middle
    /// would, and waits for the scroll to land (see [`Self::scroll_at`]).
    pub fn scroll_by(&self, dx: f64, dy: f64) -> Result<Option<ScrollReport>, Trouble> {
        let metrics = self.call("Page.getLayoutMetrics", json!({}))?;
        let view = &metrics["cssVisualViewport"];
        let middle = (
            view["clientWidth"].as_f64().unwrap_or(800.) / 2.,
            view["clientHeight"].as_f64().unwrap_or(600.) / 2.,
        );
        self.scroll_at(middle, dx, dy)
    }

    /// Dispatches a `mouseWheel` event at viewport coordinates `at`, then
    /// waits (at most about a second) until the scrollers under `at` have
    /// moved and held still, or have plainly not moved. Chromium answers the
    /// wheel before the compositor applies it, so without this a snapshot
    /// taken next would show the page as it was. `None` when the scrollers
    /// could not be watched (e.g. the wheel is over a cross-origin frame).
    pub fn scroll_at(
        &self,
        at: (f64, f64),
        dx: f64,
        dy: f64,
    ) -> Result<Option<ScrollReport>, Trouble> {
        let watched = self.scroll_chain_at(at);
        let dispatched = self.mouse_in(
            None,
            "mouseWheel",
            at,
            json!({ "deltaX": dx, "deltaY": dy }),
        );
        let report = match (&dispatched, watched) {
            (Ok(()), Some((chain, baseline))) => {
                self.await_scroll(&chain, baseline, ScrollAxis::from_delta(dx, dy))
            }
            _ => None,
        };
        let _ = self.call_timeout(
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": SCROLL_WATCH_GROUP }),
            SCROLL_SAMPLE_TIMEOUT,
        );
        dispatched?;
        Ok(report)
    }

    /// The scrollers a wheel at `at` could move, innermost first and the
    /// window last, held as a remote array, with their offsets now.
    fn scroll_chain_at(&self, (x, y): (f64, f64)) -> Option<(String, Vec<f64>)> {
        let answer = self
            .call_timeout(
                "Runtime.evaluate",
                json!({
                    "expression": format!("({SCROLL_CHAIN_JS})({x}, {y})"),
                    "objectGroup": SCROLL_WATCH_GROUP,
                    "returnByValue": false,
                }),
                SCROLL_SAMPLE_TIMEOUT,
            )
            .ok()?;
        if answer.get("exceptionDetails").is_some() {
            return None;
        }
        let chain = answer["result"]["objectId"].as_str()?.to_string();
        let baseline = self.scroll_sample(&chain)?;
        Some((chain, baseline))
    }

    /// The current offsets of a chain from [`Self::scroll_chain_at`].
    fn scroll_sample(&self, chain: &str) -> Option<Vec<f64>> {
        let answer = self
            .call_timeout(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": chain,
                    "functionDeclaration": SCROLL_SAMPLE_JS,
                    "returnByValue": true,
                }),
                SCROLL_SAMPLE_TIMEOUT,
            )
            .ok()?;
        extract_eval_result(answer)
            .ok()?
            .as_array()?
            .iter()
            .map(Value::as_f64)
            .collect()
    }

    /// Polls `chain` until [`ScrollWatch`] says the scroll is over.
    fn await_scroll(
        &self,
        chain: &str,
        baseline: Vec<f64>,
        axis: Option<ScrollAxis>,
    ) -> Option<ScrollReport> {
        let started = Instant::now();
        let mut watch = ScrollWatch::with_axis(baseline, axis);
        loop {
            thread::sleep(scroll_settle::POLL);
            let sample = self.scroll_sample(chain)?;
            if let Some(report) = watch.observe(sample, started.elapsed()) {
                return Some(report);
            }
        }
    }

    /// Dispatches a low-level mouse action (`click`, `move`, `down`, `up`, or
    /// `wheel`) at viewport CSS coordinates `at`.
    pub fn mouse_action(
        &self,
        action: &str,
        at: (f64, f64),
        button: &str,
        double: bool,
        delta: (f64, f64),
        modifiers: &[String],
    ) -> Result<(), Trouble> {
        let mods = modifiers_bitmask(modifiers);
        let buttons = button_bitmask(button);
        match action {
            "click" => {
                self.mouse_in(None, "mouseMoved", at, json!({ "modifiers": mods }))?;
                for count in 1..=if double { 2 } else { 1 } {
                    self.mouse_in(
                        None,
                        "mousePressed",
                        at,
                        json!({
                            "button": button,
                            "buttons": buttons,
                            "clickCount": count,
                            "modifiers": mods,
                        }),
                    )?;
                    self.mouse_in(
                        None,
                        "mouseReleased",
                        at,
                        json!({
                            "button": button,
                            "buttons": 0,
                            "clickCount": count,
                            "modifiers": mods,
                        }),
                    )?;
                }
                Ok(())
            }
            "move" => Ok(self.mouse_in(None, "mouseMoved", at, json!({ "modifiers": mods }))?),
            "down" => Ok(self.mouse_in(
                None,
                "mousePressed",
                at,
                json!({
                    "button": button,
                    "buttons": buttons,
                    "clickCount": 1,
                    "modifiers": mods,
                }),
            )?),
            "up" => Ok(self.mouse_in(
                None,
                "mouseReleased",
                at,
                json!({
                    "button": button,
                    "buttons": 0,
                    "clickCount": 1,
                    "modifiers": mods,
                }),
            )?),
            "wheel" => Ok(self.mouse_in(
                None,
                "mouseWheel",
                at,
                json!({
                    "deltaX": delta.0,
                    "deltaY": delta.1,
                    "modifiers": mods,
                }),
            )?),
            other => Err(Trouble::Failed(format!("Unknown mouse action: {other:?}"))),
        }
    }

    /// Drags with the left mouse button from `start` to `end` in `steps`
    /// linearly interpolated moves (clamped to `1..=50`).
    pub fn drag_and_drop(
        &self,
        start: (f64, f64),
        end: (f64, f64),
        steps: usize,
    ) -> Result<(), Trouble> {
        self.mouse_in(None, "mouseMoved", start, json!({}))?;
        self.mouse_in(
            None,
            "mousePressed",
            start,
            json!({ "button": "left", "buttons": 1, "clickCount": 1 }),
        )?;
        for point in interpolate_drag_points(start, end, steps) {
            self.mouse_in(
                None,
                "mouseMoved",
                point,
                json!({ "button": "left", "buttons": 1 }),
            )?;
        }
        self.mouse_in(
            None,
            "mouseReleased",
            end,
            json!({ "button": "left", "buttons": 0, "clickCount": 1 }),
        )?;
        Ok(())
    }

    /// Presses (`"press"`), holds (`"down"`), or releases (`"up"`) a key, with
    /// modifiers held.
    pub fn press_action(
        &self,
        key: &str,
        modifiers: &[String],
        action: &str,
    ) -> Result<(), Trouble> {
        self.press_action_in(None, key, modifiers, action)
    }

    fn press_in(
        &self,
        child_session: Option<&str>,
        key: &str,
        modifiers: &[String],
    ) -> Result<(), Trouble> {
        self.press_action_in(child_session, key, modifiers, "press")
    }

    fn press_action_in(
        &self,
        child_session: Option<&str>,
        key: &str,
        modifiers: &[String],
        action: &str,
    ) -> Result<(), Trouble> {
        let Some(key) = Key::named(key) else {
            return Err(Trouble::Failed(format!(
                "There is no key called {key:?}. Use a name such as Enter, Escape, Tab, \
                 Backspace, ArrowDown, PageDown or Space, or a single character."
            )));
        };
        let held = modifiers_bitmask(modifiers);
        let mut event = json!({
            "key": key.key,
            "code": key.code,
            "windowsVirtualKeyCode": key.virtual_key,
            "nativeVirtualKeyCode": key.virtual_key,
            "modifiers": held,
        });
        match action {
            "press" | "down" => {
                // With Control, Option or Command held, a key is a shortcut and
                // writes nothing.
                let writes = key.text.filter(|_| held & 0b111 == 0);
                let down = match writes {
                    Some(text) => {
                        event["text"] = json!(text);
                        "keyDown"
                    }
                    None => "rawKeyDown",
                };
                event["type"] = json!(down);
                // Off-screen macOS Chromium has no NSResponder key bindings, so
                // shortcuts such as Meta+A or Option+ArrowLeft only edit when the
                // editing commands ride along on the key down.
                let commands = mac_editing_commands(&key.code, held);
                if !commands.is_empty() {
                    event["commands"] = json!(commands);
                }
                if action == "press" {
                    let mut up_event = event.clone();
                    up_event["type"] = json!("keyUp");
                    if let Some(obj) = up_event.as_object_mut() {
                        obj.remove("text");
                        obj.remove("commands");
                    }
                    let commands = [
                        ("Input.dispatchKeyEvent", event),
                        ("Input.dispatchKeyEvent", up_event),
                    ];
                    self.session.call_pipeline_dialog_aware(
                        child_session,
                        &commands,
                        Duration::from_secs(10),
                    )?;
                } else {
                    self.call_on(child_session, "Input.dispatchKeyEvent", event)?;
                }
                Ok(())
            }
            "up" => {
                event["type"] = json!("keyUp");
                self.call_on(child_session, "Input.dispatchKeyEvent", event)?;
                Ok(())
            }
            other => Err(Trouble::Failed(format!("Unknown press action: {other:?}"))),
        }
    }

    /// Chooses the options of a select element whose value or label is one
    /// of `wanted`, and says which were chosen. Routes CDP commands to
    /// `child_session` when the target element lives inside an OOPIF iframe.
    pub fn select_in(
        &self,
        child_session: Option<&str>,
        node: i64,
        wanted: &[String],
    ) -> Result<Vec<String>, Trouble> {
        let object = self.object_of_in(child_session, node)?;
        let chosen = self.run_on_in(
            child_session,
            &object,
            "function(wanted) {
                if (!(this instanceof HTMLSelectElement)) return null;
                const chosen = [];
                for (const option of this.options) {
                    const pick = wanted.includes(option.value) || wanted.includes(option.label.trim());
                    if (this.multiple) option.selected = pick;
                    else if (pick && chosen.length === 0) this.value = option.value;
                    if (pick) chosen.push(option.label.trim() || option.value);
                }
                if (chosen.length === 0) return [];
                this.dispatchEvent(new Event('input', { bubbles: true }));
                this.dispatchEvent(new Event('change', { bubbles: true }));
                return this.multiple ? chosen : chosen.slice(0, 1);
            }",
            &[json!({ "value": wanted })],
        )?;
        match chosen.as_array() {
            None => Err(Trouble::Failed(
                "That isn't a select element. Click it, and then click the choice it shows.".into(),
            )),
            Some(chosen) if chosen.is_empty() => Err(Trouble::Failed(
                "None of its options has such a value or label. Take a snapshot to see them."
                    .into(),
            )),
            Some(chosen) => Ok(chosen
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()),
        }
    }

    /// Checks geometry and occlusion in the renderer before dispatching input.
    /// A new document can expose DOM nodes before its first frame.
    #[allow(clippy::too_many_arguments)]
    pub fn click_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
        button: &str,
        double: bool,
        force: bool,
        mode: InputMode,
    ) -> Result<(f64, f64, Option<String>), Trouble> {
        let before_loader = match self.cached_loader_id() {
            Some(id) => id,
            None => self.document()?,
        };
        let before_nav_seq = self.nav_seq();

        // A plain left click has the page note whether it starts a
        // navigation (see `click_changed_nothing`).
        let watch = button == "left";
        if mode == InputMode::Fast && watch && !double {
            let (payload, resp) = renderer_call(
                bridge,
                frame_id,
                "tx_click",
                &json!({ "node_id": node_id, "force": force, "watch": watch }),
                Duration::from_secs(3),
            )?;
            let x = resp["x"]
                .as_f64()
                .ok_or_else(|| Trouble::Failed("renderer tx_click missing x".into()))?
                + frame_offset.0;
            let y = resp["y"]
                .as_f64()
                .ok_or_else(|| Trouble::Failed("renderer tx_click missing y".into()))?
                + frame_offset.1;
            let went = if watch
                && payload.is_main
                && resp["watched"].as_bool() == Some(true)
                && resp["navigated"].as_bool() == Some(false)
            {
                None
            } else {
                self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
            };
            return Ok((x, y, went));
        }

        let aim = || renderer_aim_xy(bridge, frame_id, node_id, frame_offset, force, watch);
        let mut target = aim()?;
        if target.1["needs_frame"].as_bool() == Some(true) {
            self.wait_one_frame(None);
            // The frame can move or replace the target. Recheck before sending
            // any input, and never replay an acknowledged click.
            target = aim()?;
            if self.cached_loader_id().as_deref() != Some(before_loader.as_str()) {
                return Err(Trouble::Gone);
            }
        }
        let (payload, resp, at) = target;
        let (x, y) = at;
        let aim_watched = resp["watched"].as_bool() == Some(true);
        let before_nav_hint = bridge.nav_hint_epoch();

        self.click_at(at, button, double)?;
        let went = if watch && payload.is_main && aim_watched {
            if bridge.nav_hint_epoch() == before_nav_hint
                && self.is_tab_quiet(&before_loader, before_nav_seq)
            {
                None
            } else {
                self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
            }
        } else if watch
            && payload.is_main
            && self.click_changed_nothing(bridge, frame_id, &before_loader, before_nav_seq)
        {
            None
        } else {
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        };
        Ok((x, y, went))
    }

    /// Renderer-backed fast type: in `Auto`/`Fast` mode without `submit`,
    /// attempts single-hop `tx_type` in the renderer and falls back seamlessly
    /// to `focus_clear` -> `Input.insertText` -> `verify_value` when
    /// `fallback_cdp` is requested (or in `Trusted` / `submit` mode).
    #[allow(clippy::too_many_arguments)]
    pub fn type_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
        text: &str,
        clear: bool,
        submit: bool,
        mode: InputMode,
    ) -> Result<TypeOutcome, Trouble> {
        let before_loader = match self.cached_loader_id() {
            Some(id) => id,
            None => self.document()?,
        };
        let before_nav_seq = self.nav_seq();

        if mode != InputMode::Trusted && !submit {
            let (_, resp) = renderer_call(
                bridge,
                frame_id,
                "tx_type",
                &json!({ "node_id": node_id, "text": text, "clear": clear }),
                Duration::from_secs(3),
            )?;
            if resp["fallback_cdp"].as_bool() != Some(true) {
                let at = match (resp["x"].as_f64(), resp["y"].as_f64()) {
                    (Some(x), Some(y)) => Some((x + frame_offset.0, y + frame_offset.1)),
                    _ => None,
                };
                let readback = field_readback(&resp);
                return Ok((at, None, readback));
            }
        }

        let (payload, resp) = renderer_call(
            bridge,
            frame_id,
            "focus_clear",
            &json!({ "node_id": node_id, "clear": clear, "text": text }),
            Duration::from_secs(3),
        )?;
        // The renderer set the value itself (a time or date input, or a field
        // that did not take focus): typing now would go to another element.
        let set_in_page = resp["set"].as_bool() == Some(true);
        if !set_in_page && resp["focused"].as_bool() == Some(false) {
            return Err(Trouble::Failed(
                "That element did not take focus, so nothing was typed (it may be hidden or disabled; \
                 open what holds it, or click it first)."
                    .into(),
            ));
        }
        let at = match (resp["x"].as_f64(), resp["y"].as_f64()) {
            (Some(x), Some(y)) => Some((x + frame_offset.0, y + frame_offset.1)),
            _ => None,
        };

        let child_session = if frame_id != "main" && !frame_id.is_empty() && !payload.is_main {
            self.resolve_oopif_session(frame_id, &payload.url)
        } else {
            None
        };

        if !set_in_page {
            self.call_on(
                child_session.as_deref(),
                "Input.insertText",
                json!({ "text": text }),
            )?;
        }

        let mut readback = None;
        if !submit {
            let verify_params = json!({
                "node_id": node_id,
                "expected": text,
                "was_clear": clear,
            });
            // The renderer falls back to the native setter once, then answers
            // with the value read back.
            readback = renderer_call(
                bridge,
                frame_id,
                "verify_value",
                &verify_params,
                Duration::from_secs(2),
            )
            .ok()
            .as_ref()
            .and_then(|(_, r)| field_readback(r));
        }

        let went = if submit {
            if resp["focused"].as_bool() == Some(false) {
                return Err(Trouble::Failed(
                    "The text is in, but the field did not take focus, so Enter was not pressed to submit; \
                     click the form's submit button."
                        .into(),
                ));
            }
            self.press_in(child_session.as_deref(), "Enter", &[])?;
            self.settle_after_action(&before_loader, before_nav_seq, Duration::from_secs(10))
        } else {
            None
        };

        Ok((at, went, readback))
    }

    /// Executes an atomic multi-step renderer transaction (`op: "tx"`), targeting
    /// `frame_id` when `Some` (non-empty, non-`"main"`) or the main frame when
    /// `None`. Preserves the responding `payload.frame_id` on the returned JSON
    /// object so fused snapshots retain the exact frame id.
    pub fn run_renderer_tx_with_frame(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: Option<&str>,
        tx_params: &Value,
    ) -> Result<Value, Trouble> {
        let target_frame = match frame_id {
            None | Some("") | Some("main") => "",
            Some(fid) => fid,
        };
        let (payload, mut resp) = renderer_call(
            bridge,
            target_frame,
            "tx",
            tx_params,
            Duration::from_secs(3),
        )?;
        if !payload.frame_id.is_empty() {
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("frame_id".to_string(), json!(payload.frame_id));
            }
        }
        Ok(resp)
    }

    /// Renderer-backed fast `<select>` option selection.
    pub fn select_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        wanted: &[String],
    ) -> Result<Vec<String>, Trouble> {
        let (_, resp) = renderer_call(
            bridge,
            frame_id,
            "select",
            &json!({ "node_id": node_id, "wanted": wanted }),
            Duration::from_secs(3),
        )?;
        let chosen = resp["chosen"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(chosen)
    }

    /// Renderer-backed fast hover: scrolls into view via renderer `"aim"`
    /// (`force: true`) and dispatches `mouseMoved` at `at + frame_offset`.
    pub fn hover_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
        frame_offset: (f64, f64),
    ) -> Result<(f64, f64), Trouble> {
        let (_, _, at) = renderer_aim_xy(bridge, frame_id, node_id, frame_offset, true, false)?;
        self.hover_at(at)?;
        Ok(at)
    }

    /// Renderer-backed fast scroll-into-view via renderer `"aim"`.
    pub fn scroll_renderer_node(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
    ) -> Result<(), Trouble> {
        self.renderer_node_center(bridge, frame_id, node_id)
            .map(|_| ())
    }

    /// Queries the center `(x, y)` of a renderer-tracked node via renderer
    /// `"aim"` with `force: true` (scrolling it into view first).
    pub fn renderer_node_center(
        &self,
        bridge: &gpui_cef::RendererBridge,
        frame_id: &str,
        node_id: u32,
    ) -> Result<(f64, f64), Trouble> {
        renderer_aim_xy(bridge, frame_id, node_id, (0.0, 0.0), true, false).map(|(_, _, at)| at)
    }
}
