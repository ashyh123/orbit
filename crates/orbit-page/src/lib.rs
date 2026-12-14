//! Reading a page and acting in it for an agent, over the DevTools pipe.
//!
//! Everything here blocks until Chromium answers, so it runs off the main
//! thread. DevTools sessions are pooled per target in `session::SESSIONS` and
//! kept alive with a lightweight background event-pump thread so domain setup,
//! navigation tracking, network/console capture, and dialog interception happen
//! once per tab instead of per call.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use orbit_agent_core::snapshot::Snapshot;
use serde_json::Value;

mod eval;
mod events;
mod input;
mod locate;
mod network;
mod session;
mod snapshot;
mod storage;
mod wait;

#[cfg(test)]
mod tests;

pub use orbit_agent_core::input::keyboard::{describe_key_combo, parse_key_combo};

pub use self::{
    network::{build_har_from_logs, mock_rule_matches},
    session::{cdp_call_leaves_state, is_cdp_method_allowed},
};

/// How long one DevTools command gets by default.
pub(crate) const ANSWER: Duration = Duration::from_secs(10);

/// Acquires a mutex guard, recovering the inner value if poisoned.
pub(crate) fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why something did not happen, in a way an agent can act on.
#[derive(Debug, PartialEq)]
pub enum Trouble {
    /// The element is under something else, described here.
    Covered(String),
    /// The element is no longer in the page.
    Gone,
    /// Anything else.
    Failed(String),
}

impl From<String> for Trouble {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// Result of a scoped snapshot, including page metadata and any open JS dialog.
#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub document: String,
    pub title: String,
    pub url: String,
    pub snapshot: Snapshot,
    pub dialog: Option<Value>,
    pub next_ref: usize,
}

/// Options for [`Page::screenshot_with_session`].
#[derive(Debug, Clone)]
pub struct ScreenshotOptions {
    pub format: String,
    pub quality: u8,
    pub scale_css: bool,
    pub full_page: bool,
    pub path: Option<String>,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            format: "jpeg".to_string(),
            quality: 80,
            scale_css: true,
            full_page: false,
            path: None,
        }
    }
}

/// Output of [`Page::screenshot_with_session`].
#[derive(Debug, Clone)]
pub struct ScreenshotOutput {
    pub data: Option<String>,
    pub mime: String,
    pub path: Option<String>,
    pub bytes: usize,
}

/// Metadata for an intercepted native file chooser dialog (`Page.fileChooserOpened`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFileChooser {
    pub backend_node_id: Option<i64>,
    pub mode: String,
}

/// Rule for intercepting and fulfilling matching HTTP requests via CDP `Fetch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockRule {
    pub url_pattern: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Dispatch mode for input actions (`click`, `type`, `batch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    /// Fast renderer-direct form input with browser-trusted clicks.
    #[default]
    Auto,
    /// Native browser input (`aim`/`focus_clear` + CDP/trusted events).
    Trusted,
    /// Renderer-direct execution for both typing and left clicks.
    Fast,
}

/// Outcome of typing into an optional target node: where `type` aimed, the
/// URL the page went to when submitted, and the field's value read back after
/// typing (when there was a text field to read and no Enter press).
pub type TypeOutcome = (
    Option<(f64, f64)>,
    Option<String>,
    Option<orbit_agent_core::input::replies::FieldReadback>,
);

/// Input request descriptor for [`Page::fetch_all`].
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub url: String,
    pub method: String,
    pub headers: Value,
    pub body: Option<String>,
}

/// Condition descriptor for [`Page::wait_watch`].
#[derive(Debug, Clone)]
pub struct WatchCondition {
    pub kind: String,
    pub value: String,
    pub state: Option<String>,
    pub attribute: Option<String>,
    pub expected: Option<String>,
}

/// Matched condition result returned by [`Page::wait_watch`].
#[derive(Debug, Clone)]
pub struct WatchHit {
    pub matched_index: usize,
    pub kind: String,
    pub value: String,
    pub detail: Value,
}

/// A handle to a pooled DevTools session for one page target.
pub struct Page {
    target: String,
    pub(crate) session: Arc<crate::session::TabSession>,
}

/// Element visibility/attachment state for [`Wait::SelectorState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorState {
    Attached,
    Visible,
    Hidden,
    Detached,
}

/// What `wait` waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Load,
    /// Loaded, somewhere other than the empty page a tab starts on.
    Arrival,
    Text,
    Url,
    Selector,
    SelectorState(SelectorState),
    Function,
    NetworkIdle,
}
