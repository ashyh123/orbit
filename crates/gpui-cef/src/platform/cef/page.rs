//! What a page asks of the application beyond its pixels: dialogs, sign-ins,
//! right-click menus, downloads, links that want a tab of their own, and word
//! of it hanging or crashing.
//!
//! Alloy-style browsers have no UI for any of this. Some of it CEF drops
//! silently (an HTTP sign-in, say) and some it shows in a bare window of its
//! own (an `alert()`). Everything comes through here instead, for the
//! application to show in its own chrome. Requests the user has to answer are
//! queued as in [`super::media`]; CEF holds the page until then.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

// The wrap_* macros name CEF's traits unqualified, as in `handlers`.
use cef::{rc::Rc as _, *};

use super::shared::Shared;
use crate::{
    ClientCertificate, ContextMenuBuilder, ContextTarget, CrashKind, DialogKind, Disposition,
    DownloadAction, DownloadState, DownloadUpdate, FindResult, FindUpdate, MediaKind, MenuEntry,
    NativeCommand, PageAnswer, PageRequest, PageSecurity, RuntimeEvent, SiteCertificate,
    WebviewEvent, MAX_MENU_COMMAND,
};

/// The first id CEF leaves to applications (`MENU_ID_USER_FIRST`).
const MENU_USER_FIRST: i32 = 26500;

/// Seconds between the Windows epoch, which CEF counts from, and the Unix one.
const WINDOWS_TO_UNIX_EPOCH: i64 = 11_644_473_600;

fn text(value: &CefStringUserfree) -> String {
    CefStringUtf16::from(value).to_string()
}

/// The address that says whose a frame is: its own, or for a blank frame,
/// which has its creator's origin, the nearest frame above it with one.
/// See [`crate::WebviewEvent::ExternalUrl`].
pub(crate) fn frame_url(frame: Option<&cef::Frame>) -> String {
    let Some(mut frame) = frame.cloned() else {
        return String::new();
    };
    // Frames nest only so deep; this only guards against a loop.
    for _ in 0..64 {
        let url = text(&frame.url());
        if !crate::page::inherits_origin(&url) {
            return url;
        }
        match frame.parent() {
            Some(parent) => frame = parent,
            None => return url,
        }
    }
    String::new()
}

fn string(value: Option<&CefString>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// How a queued request is answered.
enum Answer {
    Dialog(JsdialogCallback),
    ConfirmClose,
    Certificates {
        callback: SelectClientCertificateCallback,
        certificates: Vec<Option<X509Certificate>>,
    },
    Auth(AuthCallback),
    Unresponsive(UnresponsiveProcessCallback),
}

struct Pending {
    request: PageRequest,
    answer: Answer,
}

/// A sign-in on its way from CEF's IO thread to the main one. CEF's objects
/// are safe to pass between threads; the wrappers just do not say so.
struct AuthAsk {
    browser: i32,
    request: (String, String, bool),
    callback: AuthCallback,
}

// SAFETY: CEF's callbacks are reference counted atomically and may be used
// from any thread.
unsafe impl Send for AuthAsk {}

/// Sign-ins waiting for the pump, the one request that arrives off the main
/// thread.
static AUTH_ASKS: Mutex<Vec<AuthAsk>> = Mutex::new(Vec::new());

thread_local! {
    /// Each download's controls, once CEF has handed them over.
    static DOWNLOADS: RefCell<HashMap<u32, DownloadItemCallback>> = RefCell::new(HashMap::new());
    /// Where unfinished downloads were sent. Nothing is on disk at first, so
    /// the disk cannot say a name is taken.
    static DESTINATIONS: RefCell<HashMap<u32, PathBuf>> = RefCell::new(HashMap::new());
}

/// The sign-ins on their way here for `browser`.
fn auth_asks_of(browser: i32) -> Vec<AuthAsk> {
    let mut asks = AUTH_ASKS.lock().unwrap_or_else(|error| error.into_inner());
    let (mine, others) = std::mem::take(&mut *asks)
        .into_iter()
        .partition(|ask: &AuthAsk| ask.browser == browser);
    *asks = others;
    mine
}

/// Does `action` to a download.
pub(crate) fn control_download(id: u32, action: DownloadAction) {
    DOWNLOADS.with(|downloads| {
        if let Some(callback) = downloads.borrow().get(&id) {
            match action {
                DownloadAction::Pause => callback.pause(),
                DownloadAction::Resume => callback.resume(),
                DownloadAction::Cancel => callback.cancel(),
            }
        }
    });
}

/// How the next download's destination was overridden.
enum SaveNext {
    ExactUrl(String, PathBuf),
    NextAny(PathBuf),
}

/// One webview's requests and everything else the page has going on.
pub(crate) struct PageState {
    shared: Rc<Shared>,
    pending: RefCell<Vec<Pending>>,
    next_id: Cell<u64>,
    context_menu: Option<ContextMenuBuilder>,
    /// What the menu on screen was opened on.
    context_target: RefCell<Option<ContextTarget>>,
    find: Cell<FindUpdate>,
    find_reported: Cell<bool>,
    last_find_query: RefCell<String>,
    last_find_scrolled: Cell<Option<(i32, i32)>>,
    download_dir: PathBuf,
    /// Whether the page lives in an ephemeral request context.
    private: bool,
    /// Whether anything shows [`PageRequest`]s for this page. For one that
    /// has nothing to show them in, they stay with CEF: taken here, a dialog
    /// would hold the page forever. Read from CEF's IO thread too, which is
    /// fine as it never changes.
    answers_requests: bool,
    /// Where the next download goes, once it starts.
    save_as: RefCell<Option<SaveNext>>,
    /// Where the main frame is headed, which the tab's address only says
    /// once it has arrived.
    navigating: RefCell<String>,
    /// Where the main frame may go while it is held in place: see
    /// [`crate::Webview::hold_in_place`].
    held_to: RefCell<Option<String>>,
    /// The password manager's offer to save a sign-in made here.
    pub(crate) passwords: super::passwords::PasswordState,
}

impl PageState {
    pub(crate) fn new(
        shared: Rc<Shared>,
        context_menu: Option<ContextMenuBuilder>,
        download_dir: PathBuf,
        private: bool,
        answers_requests: bool,
    ) -> Rc<Self> {
        Rc::new(Self {
            shared,
            pending: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
            context_menu,
            context_target: RefCell::new(None),
            find: Cell::default(),
            find_reported: Cell::new(false),
            last_find_query: RefCell::new(String::new()),
            last_find_scrolled: Cell::new(None),
            download_dir,
            private,
            answers_requests,
            save_as: RefCell::new(None),
            navigating: RefCell::new(String::new()),
            held_to: RefCell::new(None),
            passwords: Default::default(),
        })
    }

    pub(crate) fn requests(&self) -> Vec<PageRequest> {
        self.pending
            .borrow()
            .iter()
            .map(|pending| pending.request.clone())
            .collect()
    }

    pub(crate) fn find_result(&self) -> FindResult {
        self.find.get().result
    }

    pub(crate) fn find_update(&self) -> Option<FindUpdate> {
        self.find_reported.get().then(|| self.find.get())
    }

    /// Preserve the count shown by the bar while a new result is pending.
    pub(crate) fn invalidate_find_update(&self) {
        self.find_reported.set(false);
    }

    fn report_find(&self, result: FindResult, rect: Option<&Rect>) {
        let selection_rect = rect
            .filter(|r| result.active > 0 && r.width > 0 && r.height > 0)
            .map(|r| [r.x, r.y, r.width, r.height]);
        self.find.set(FindUpdate {
            result,
            selection_rect,
        });
        self.find_reported.set(true);
    }

    pub(crate) fn clear_find_result(&self) {
        self.invalidate_find_update();
        self.find.set(FindUpdate::default());
        self.last_find_query.borrow_mut().clear();
        self.last_find_scrolled.set(None);
    }

    /// Records the start of a find operation, resets the scroll deduplication
    /// key so each explicit find or step can scroll, and returns whether
    /// `text` matches the previous find query.
    ///
    /// Note: `Webview::find` always passes `find_next = 1` (`find_match = true`
    /// in Chromium `FindTabHelper::StartFinding`) so initial queries activate
    /// match #1 and scroll it into view rather than stopping at `0/N`.
    pub(crate) fn begin_find(&self, text: &str) -> bool {
        self.last_find_scrolled.set(None);
        let mut last = self.last_find_query.borrow_mut();
        if *last == text {
            true
        } else {
            last.clear();
            last.push_str(text);
            false
        }
    }

    /// Returns `true` the first time a final callback arrives for
    /// `(identifier, active_match_ordinal)` since the last `begin_find`.
    pub(crate) fn should_scroll_find_match(
        &self,
        identifier: i32,
        active_match_ordinal: i32,
    ) -> bool {
        let key = (identifier, active_match_ordinal);
        if self.last_find_scrolled.get() == Some(key) {
            return false;
        }
        self.last_find_scrolled.set(Some(key));
        true
    }

    /// See [`crate::Webview::hold_in_place`].
    pub(crate) fn hold_to(&self, prefix: Option<String>) {
        *self.held_to.borrow_mut() = prefix;
    }

    /// Whether the main frame may go to `url` as it is held: only to the
    /// page it is held to, give or take a fragment, and not to the one showing,
    /// which is a reload, unless what shows is broken: a failed load or a
    /// crash is tried again. Going back or forward goes elsewhere, so is
    /// held back too, whoever asks: the page's menu, an extension, Chromium.
    fn may_go_to(&self, url: &str) -> bool {
        let held = self.held_to.borrow().clone();
        let showing = self.shared.url();
        let may = may_go(held.as_deref(), &showing, self.shared.is_broken(), url);
        if may && held.is_some() && showing == url {
            // Tried again; it says if it fails again.
            self.shared.set_broken(false);
        }
        may
    }

    /// Sends the next download of `url` to `path`.
    pub(crate) fn save_next_download(&self, url: &str, path: &Path) {
        *self.save_as.borrow_mut() = Some(SaveNext::ExactUrl(url.to_string(), path.to_path_buf()));
    }

    /// Sends the next download (of any URL) to `path` (file or directory).
    pub(crate) fn save_next_download_to(&self, path: &Path) {
        *self.save_as.borrow_mut() = Some(SaveNext::NextAny(path.to_path_buf()));
    }

    /// Where a download of `url` was asked to go, if it was.
    fn take_save_path(
        &self,
        url: &str,
        suggested_name: &str,
        reserved: &[PathBuf],
    ) -> Option<PathBuf> {
        let mut save_as = self.save_as.borrow_mut();
        match save_as.as_ref()? {
            SaveNext::ExactUrl(wanted, _) => {
                if wanted != url {
                    return None;
                }
                match save_as.take() {
                    Some(SaveNext::ExactUrl(_, path)) => Some(path),
                    _ => None,
                }
            }
            SaveNext::NextAny(_) => {
                let Some(SaveNext::NextAny(target)) = save_as.take() else {
                    return None;
                };
                if target.is_dir()
                    || target
                        .to_string_lossy()
                        .ends_with(std::path::MAIN_SEPARATOR)
                {
                    if let Err(err) = std::fs::create_dir_all(&target) {
                        log::warn!(
                            "could not create download directory {}: {err}",
                            target.display()
                        );
                    }
                    Some(crate::unique_download_path(
                        &target,
                        suggested_name,
                        reserved,
                    ))
                } else {
                    if let Some(parent) = target.parent() {
                        if !parent.as_os_str().is_empty() {
                            if let Err(err) = std::fs::create_dir_all(parent) {
                                log::warn!(
                                    "could not create download parent directory {}: {err}",
                                    parent.display()
                                );
                            }
                        }
                    }
                    Some(target)
                }
            }
        }
    }

    fn next_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// A browser-initiated confirmation uses the normal leave strip, but
    /// there is no CEF dialog callback to resume.
    pub(crate) fn confirm_close_after_edit(&self) {
        self.queue(
            PageRequest::Dialog {
                id: self.next_id(),
                kind: DialogKind::BeforeUnload { is_reload: false },
                origin: self.shared.url(),
                message: String::new(),
            },
            Answer::ConfirmClose,
        );
    }

    fn queue(&self, request: PageRequest, answer: Answer) {
        self.pending.borrow_mut().push(Pending { request, answer });
        self.shared.mark_dirty();
    }

    /// Drops requests matching `is_gone`, which CEF no longer wants answered.
    fn withdraw(&self, is_gone: impl Fn(&Answer) -> bool) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *self.pending.borrow_mut())
            .into_iter()
            .partition(|item| is_gone(&item.answer));
        *self.pending.borrow_mut() = kept;
        if !gone.is_empty() {
            self.shared.mark_dirty();
        }
        // Outside the borrow: the last reference to a dialog's callback going
        // makes CEF reset the dialog state, which comes straight back here.
        drop(gone);
    }

    /// Answers request `id`. Unknown ids (already answered, or withdrawn by
    /// CEF) are ignored.
    pub(crate) fn answer(&self, id: u64, answer: PageAnswer) {
        let pending = {
            let mut queue = self.pending.borrow_mut();
            let Some(index) = queue.iter().position(|item| item.request.id() == id) else {
                return;
            };
            queue.remove(index)
        };
        // Outside the borrow: CEF may call straight back into this handler.
        match pending.answer {
            Answer::ConfirmClose => {
                if matches!(answer, PageAnswer::Accept { .. }) {
                    self.shared.push_event(WebviewEvent::CloseRequested);
                }
            }
            Answer::Dialog(callback) => match answer {
                PageAnswer::Accept { text } => callback.cont(1, Some(&text.as_str().into())),
                _ => callback.cont(0, None),
            },
            Answer::Auth(callback) => match answer {
                PageAnswer::Credentials { username, password } => callback.cont(
                    Some(&username.as_str().into()),
                    Some(&password.as_str().into()),
                ),
                _ => callback.cancel(),
            },
            Answer::Certificates {
                callback,
                certificates,
            } => {
                let chosen = match answer {
                    PageAnswer::Certificate(index) => certificates.into_iter().nth(index).flatten(),
                    _ => None,
                };
                let mut chosen = chosen;
                callback.select(chosen.as_mut());
            }
            Answer::Unresponsive(callback) => match answer {
                PageAnswer::EndProcess => callback.terminate(),
                _ => callback.wait(),
            },
        }
        self.shared.mark_dirty();
    }

    /// Turns everything down, for a closing webview: an unanswered callback
    /// leaves the page waiting forever.
    pub(crate) fn cancel_all(&self) {
        // Those still on their way too: nothing picks them up after this.
        for ask in auth_asks_of(self.shared.browser_id()) {
            ask.callback.cancel();
        }
        self.cancel_matching(|_| true);
    }

    /// Turns down sign-ins and certificate requests, whose network request
    /// has been left behind. They do not end by themselves, as dialogs do.
    /// One still on its way here stays: Chromium asks for a page's login just
    /// after committing the empty page that stands in for it.
    pub(crate) fn cancel_sign_ins(&self) {
        self.cancel_matching(|answer| {
            matches!(answer, Answer::Auth(_) | Answer::Certificates { .. })
        });
    }

    fn cancel_matching(&self, matching: impl Fn(&Answer) -> bool) {
        let ids: Vec<u64> = self
            .pending
            .borrow()
            .iter()
            .filter(|item| matching(&item.answer))
            .map(|item| item.request.id())
            .collect();
        for id in ids {
            self.answer(id, PageAnswer::Cancel);
        }
    }

    /// Queues a sign-in that came in from the IO thread.
    pub(crate) fn take_auth_asks(&self, browser: i32) {
        for ask in auth_asks_of(browser) {
            let (host, realm, is_proxy) = ask.request;
            // Says that it happened and not where: the log names no site.
            log::info!("a page asks for a name and password");
            let id = self.next_id();
            let for_page = crate::is_at_host(&self.shared.url(), &host)
                || crate::is_at_host(&self.navigating.borrow(), &host);
            self.queue(
                PageRequest::Auth {
                    id,
                    host,
                    realm,
                    is_proxy,
                    for_page,
                },
                Answer::Auth(ask.callback),
            );
        }
    }
}

fn disposition(value: WindowOpenDisposition) -> Option<Disposition> {
    match value {
        WindowOpenDisposition::NEW_FOREGROUND_TAB | WindowOpenDisposition::SINGLETON_TAB => {
            Some(Disposition::ForegroundTab)
        }
        WindowOpenDisposition::NEW_BACKGROUND_TAB => Some(Disposition::BackgroundTab),
        WindowOpenDisposition::NEW_WINDOW => Some(Disposition::NewWindow),
        WindowOpenDisposition::NEW_POPUP => Some(Disposition::Popup),
        _ => None,
    }
}

/// How a popup asked to open, as far as the application cares.
pub(crate) fn popup_disposition(value: WindowOpenDisposition) -> Disposition {
    disposition(value).unwrap_or(Disposition::ForegroundTab)
}

fn crash_kind(status: TerminationStatus) -> CrashKind {
    match status {
        TerminationStatus::PROCESS_WAS_KILLED => CrashKind::Killed,
        TerminationStatus::PROCESS_OOM => CrashKind::OutOfMemory,
        TerminationStatus::LAUNCH_FAILED => CrashKind::LaunchFailed,
        _ => CrashKind::Crashed,
    }
}

wrap_resource_request_handler! {
    struct GpuiCefResourceRequestHandler {
        adblock: Arc<super::adblock::AdblockControl>,
    }

    impl ResourceRequestHandler {
        /// Runs on CEF's IO thread; only touches atomic `AdblockControl` and
        /// the immutable global `adblock::Engine`.
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut cef::Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let Some(request) = request else {
                return ReturnValue::CONTINUE;
            };
            let resource_type = request.resource_type();
            if resource_type == ResourceType::MAIN_FRAME {
                self.adblock.reset_page_blocked();
                return ReturnValue::CONTINUE;
            }
            if !self.adblock.is_enabled() {
                return ReturnValue::CONTINUE;
            }
            let url = text(&request.url());
            if super::adblock::should_bypass(&url) {
                return ReturnValue::CONTINUE;
            }
            let source_url = frame
                .as_ref()
                .map(|f| text(&f.url()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| text(&request.referrer_url()));
            if super::adblock::is_host_allowlisted(&source_url) {
                return ReturnValue::CONTINUE;
            }
            let method = text(&request.method());
            let method = if method.is_empty() { "GET" } else { method.as_str() };
            let rtype = super::adblock::map_resource_type(resource_type);
            if super::adblock::should_block_checked(&url, &source_url, rtype, method) {
                self.adblock.increment_blocked();
                return ReturnValue::CANCEL;
            }
            ReturnValue::CONTINUE
        }
    }
}

/// Type-erased wrapper carrying a `!Send` value across threads solely so it can
/// be dropped on CEF's UI thread.
///
/// The inner box is wrapped in `ManuallyDrop` so that if `post_task` fails at
/// shutdown (or a queued task is discarded off the UI thread), the `!Send`
/// value is leaked rather than dropped off the UI thread.
struct UiDropPayload(std::mem::ManuallyDrop<Box<dyn std::any::Any>>);

// SAFETY: `UiDropPayload` is never dereferenced off the UI thread; its inner
// value is only dropped inside `drop_on_ui` after verifying
// `cef::currently_on(ThreadId::UI) != 0`.
unsafe impl Send for UiDropPayload {}

impl UiDropPayload {
    fn new<T: 'static>(value: T) -> Self {
        Self(std::mem::ManuallyDrop::new(Box::new(value)))
    }

    fn drop_on_ui(mut self) {
        // SAFETY: caller verified `cef::currently_on(ThreadId::UI) != 0`, and
        // `self` is consumed so the inner value is dropped at most once.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

wrap_task! {
    struct DropOnUiThreadTask {
        payload: Arc<Mutex<Option<UiDropPayload>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(payload) = self
                .payload
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take()
            else {
                return;
            };
            if cef::currently_on(ThreadId::UI) != 0 {
                payload.drop_on_ui();
            }
        }
    }
}

/// Keeps a UI-thread-only value (such as `Rc<PageState>`) inside a CEF handler
/// that may receive its final release on CEF's IO thread.
///
/// If dropped on the UI thread, `T` drops immediately. If dropped off the UI
/// thread, `T` is moved into a `cef::Task` posted to `ThreadId::UI` so its
/// non-atomic refcounts are never touched off the UI thread (and leaked if
/// `post_task` fails during shutdown).
struct UiThreadOnly<T: 'static>(Option<T>);

impl<T: 'static> UiThreadOnly<T> {
    fn new(value: T) -> Self {
        Self(Some(value))
    }
}

impl<T: Clone + 'static> Clone for UiThreadOnly<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: 'static> std::ops::Deref for UiThreadOnly<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("UiThreadOnly accessed after drop")
    }
}

impl<T: 'static> Drop for UiThreadOnly<T> {
    fn drop(&mut self) {
        let Some(value) = self.0.take() else {
            return;
        };
        if cef::currently_on(ThreadId::UI) != 0 {
            drop(value);
            return;
        }
        let payload = Arc::new(Mutex::new(Some(UiDropPayload::new(value))));
        let mut task = DropOnUiThreadTask::new(payload);
        if cef::post_task(ThreadId::UI, Some(&mut task)) != 0 {
            super::pump::schedule(0.);
        }
    }
}

wrap_request_handler! {
    struct InnerRequestHandler {
        page: UiThreadOnly<Rc<PageState>>,
        // Copied from `PageState` at construction so IO-thread callbacks
        // (`auth_credentials`) never dereference `self.page`.
        answers_requests: bool,
        adblock: Arc<super::adblock::AdblockControl>,
        resource_handler: ResourceRequestHandler,
    }

    impl RequestHandler {
        /// Addresses for other apps never reach Chromium, which would only
        /// show an error page for them. On the main thread, unlike
        /// `on_protocol_execution`, and it says whether anyone clicked.
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut cef::Frame>,
            request: Option<&mut Request>,
            user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let Some(url) = request.map(|request| text(&request.url())) else {
                return 0;
            };
            // Not knowing which frame, it counts as the main one.
            if frame.as_ref().is_none_or(|frame| frame.is_main() != 0)
                && !self.page.shared.may_navigate(&url)
            {
                log::info!("navigation filter: blocked navigation");
                log::debug!("navigation filter: not going to {url}");
                return 1;
            }
            if frame.as_ref().is_some_and(|frame| frame.is_main() != 0) {
                if !self.page.may_go_to(&url) {
                    log::debug!("held in place: not going to {url}");
                    return 1;
                }
                self.page.navigating.replace(url.clone());
            }
            if crate::is_browser_url(&url) {
                return 0;
            }
            self.page.shared.push_event(WebviewEvent::ExternalUrl {
                url,
                frame_url: frame_url(frame.as_deref()),
                user_gesture: user_gesture != 0,
                main_frame: frame.is_none_or(|frame| frame.is_main() != 0),
            });
            1
        }

        /// A Cmd-click or a middle click. Left alone, CEF navigates the tab
        /// the click was in. A script can fake the modifier keys but not the
        /// click, so without one nothing opens.
        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut cef::Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let (Some(url), Some(disposition)) =
                (target_url.map(|url| url.to_string()), disposition(target_disposition))
            else {
                return 0;
            };
            let event = if user_gesture == 0 || !self.page.shared.may_navigate(&url) {
                WebviewEvent::PopupBlocked(url)
            } else if !crate::is_browser_url(&url) {
                // In the name of the frame the link is in, as in
                // `on_before_popup`.
                WebviewEvent::ExternalUrl {
                    url,
                    frame_url: frame_url(frame.as_deref()),
                    user_gesture: true,
                    main_frame: frame.is_some_and(|frame| frame.is_main() != 0),
                }
            } else {
                WebviewEvent::OpenUrl { url, disposition }
            };
            self.page.shared.push_event(event);
            1
        }

        /// Runs on CEF's IO thread, where nothing of the webview's can be
        /// touched. Never dereferences `self.page` (`UiThreadOnly<Rc<PageState>>`).
        /// The pump picks the sign-in up from here (see `PageState::take_auth_asks`).
        fn auth_credentials(
            &self,
            browser: Option<&mut Browser>,
            _origin_url: Option<&CefString>,
            is_proxy: ::std::os::raw::c_int,
            host: Option<&CefString>,
            _port: ::std::os::raw::c_int,
            realm: Option<&CefString>,
            _scheme: Option<&CefString>,
            callback: Option<&mut AuthCallback>,
        ) -> ::std::os::raw::c_int {
            if !self.answers_requests {
                return 0;
            }
            let (Some(browser), Some(callback)) = (browser, callback) else {
                return 0;
            };
            AUTH_ASKS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(AuthAsk {
                    browser: browser.identifier(),
                    request: (string(host), string(realm), is_proxy != 0),
                    callback: callback.clone(),
                });
            super::pump::schedule(0.);
            1
        }

        fn on_select_client_certificate(
            &self,
            _browser: Option<&mut Browser>,
            _is_proxy: ::std::os::raw::c_int,
            host: Option<&CefString>,
            _port: ::std::os::raw::c_int,
            certificates: Option<&[Option<X509Certificate>]>,
            callback: Option<&mut SelectClientCertificateCallback>,
        ) -> ::std::os::raw::c_int {
            if !self.answers_requests {
                return 0;
            }
            let (Some(certificates), Some(callback)) = (certificates, callback) else {
                return 0;
            };
            if certificates.is_empty() {
                return 0;
            }
            let named = |principal: Option<X509CertPrincipal>| {
                principal.map(|name| text(&name.display_name())).unwrap_or_default()
            };
            let shown = certificates
                .iter()
                .flatten()
                .map(|certificate| ClientCertificate {
                    subject: named(certificate.subject()),
                    issuer: named(certificate.issuer()),
                })
                .collect();
            let id = self.page.next_id();
            self.page.queue(
                PageRequest::ClientCertificate {
                    id,
                    host: string(host),
                    certificates: shown,
                },
                Answer::Certificates {
                    callback: callback.clone(),
                    // In the order shown: the answer is a place in that list.
                    certificates: certificates.iter().filter(|c| c.is_some()).cloned().collect(),
                },
            );
            1
        }

        fn on_render_process_unresponsive(
            &self,
            _browser: Option<&mut Browser>,
            callback: Option<&mut UnresponsiveProcessCallback>,
        ) -> ::std::os::raw::c_int {
            if !self.answers_requests {
                return 0;
            }
            let Some(callback) = callback else { return 0 };
            // Chromium asks again if it stays stuck; one question is enough.
            let asked = self
                .page
                .pending
                .borrow()
                .iter()
                .any(|item| matches!(item.answer, Answer::Unresponsive(_)));
            if !asked {
                let id = self.page.next_id();
                self.page.queue(
                    PageRequest::Unresponsive { id },
                    Answer::Unresponsive(callback.clone()),
                );
            }
            1
        }

        fn on_render_process_responsive(&self, _browser: Option<&mut Browser>) {
            self.page
                .withdraw(|answer| matches!(answer, Answer::Unresponsive(_)));
        }

        /// Runs on CEF's IO thread; never touches `self.page` (`Rc<PageState>`).
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut cef::Frame>,
            request: Option<&mut Request>,
            is_navigation: ::std::os::raw::c_int,
            is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            if !self.adblock.is_enabled() || is_download != 0 {
                return None;
            }
            if is_navigation != 0 && frame.as_ref().is_some_and(|f| f.is_main() != 0) {
                return None;
            }
            if let Some(request) = request {
                if request.resource_type() == ResourceType::MAIN_FRAME {
                    return None;
                }
            }
            Some(self.resource_handler.clone())
        }

        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            status: TerminationStatus,
            _error_code: ::std::os::raw::c_int,
            _error_string: Option<&CefString>,
        ) {
            log::warn!("a page's process ended: {status:?}");
            self.page.shared.set_broken(true);
            self.page.withdraw(|answer| {
                matches!(answer, Answer::Unresponsive(_) | Answer::Dialog(_) | Answer::ConfirmClose)
            });
            self.page
                .shared
                .push_event(WebviewEvent::Crashed(crash_kind(status)));
        }
    }
}

pub(crate) struct GpuiCefRequestHandler;

impl GpuiCefRequestHandler {
    #[allow(clippy::new_ret_no_self)]
    pub(crate) fn new(page: Rc<PageState>) -> RequestHandler {
        let answers_requests = page.answers_requests;
        let adblock = page.shared.adblock();
        let resource_handler = GpuiCefResourceRequestHandler::new(Arc::clone(&adblock));
        InnerRequestHandler::new(
            UiThreadOnly::new(page),
            answers_requests,
            adblock,
            resource_handler,
        )
    }
}

wrap_jsdialog_handler! {
    pub(crate) struct GpuiCefDialogHandler {
        page: Rc<PageState>,
    }

    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            dialog_type: JsdialogType,
            message_text: Option<&CefString>,
            default_prompt_text: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            _suppress_message: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if !self.page.answers_requests {
                return 0;
            }
            let Some(callback) = callback else { return 0 };
            let kind = match dialog_type {
                JsdialogType::CONFIRM => DialogKind::Confirm,
                JsdialogType::PROMPT => DialogKind::Prompt {
                    default_text: string(default_prompt_text),
                },
                _ => DialogKind::Alert,
            };
            let id = self.page.next_id();
            self.page.queue(
                PageRequest::Dialog {
                    id,
                    kind,
                    origin: string(origin_url),
                    message: string(message_text),
                },
                Answer::Dialog(callback.clone()),
            );
            1
        }

        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            message_text: Option<&CefString>,
            is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>,
        ) -> ::std::os::raw::c_int {
            if !self.page.answers_requests {
                return 0;
            }
            let Some(callback) = callback else { return 0 };
            let id = self.page.next_id();
            self.page.queue(
                PageRequest::Dialog {
                    id,
                    kind: DialogKind::BeforeUnload {
                        is_reload: is_reload != 0,
                    },
                    origin: self.page.shared.url(),
                    message: string(message_text),
                },
                Answer::Dialog(callback.clone()),
            );
            1
        }

        /// The page moved on, and its dialogs with it.
        fn on_reset_dialog_state(&self, _browser: Option<&mut Browser>) {
            self.page.withdraw(|answer| matches!(answer, Answer::Dialog(_)));
        }
    }
}

fn add_entries(model: &mut MenuModel, entries: &[MenuEntry], first_free: &mut i32) {
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
                model.add_separator();
            }
            MenuEntry::Item {
                command,
                label,
                enabled,
            } if *command < MAX_MENU_COMMAND => {
                let id = MENU_USER_FIRST + *command as i32;
                model.add_item(id, Some(&label.as_str().into()));
                if !enabled {
                    model.set_enabled(id, 0);
                }
            }
            MenuEntry::Item { .. } => log::warn!("a menu command is out of range"),
            MenuEntry::Native(command) => {
                let (id, label) = native_command(*command);
                model.add_item(id, Some(&label.into()));
            }
            MenuEntry::Submenu { label, items } => {
                // Above every command, and CEF wants an id even for these.
                *first_free -= 1;
                if let Some(mut submenu) =
                    model.add_sub_menu(*first_free, Some(&label.as_str().into()))
                {
                    add_entries(&mut submenu, items, first_free);
                }
            }
        }
    }
}

// CEF's `cef_menu_id_t`.
const MENU_BACK: i32 = 100;
const MENU_FORWARD: i32 = 101;
const MENU_UNDO: i32 = 110;
const MENU_REDO: i32 = 111;
const MENU_CUT: i32 = 112;
const MENU_COPY: i32 = 113;
const MENU_PASTE: i32 = 114;
const MENU_SELECT_ALL: i32 = 117;

/// The id of a command, and what to call it.
fn native_command(command: NativeCommand) -> (i32, &'static str) {
    match command {
        NativeCommand::Back => (MENU_BACK, "Back"),
        NativeCommand::Forward => (MENU_FORWARD, "Forward"),
        NativeCommand::Reload => (102, "Reload"),
        NativeCommand::Undo => (MENU_UNDO, "Undo"),
        NativeCommand::Redo => (MENU_REDO, "Redo"),
        NativeCommand::Cut => (MENU_CUT, "Cut"),
        NativeCommand::Copy => (MENU_COPY, "Copy"),
        NativeCommand::Paste => (MENU_PASTE, "Paste"),
        NativeCommand::SelectAll => (MENU_SELECT_ALL, "Select All"),
        NativeCommand::ViewSource => (132, "View Page Source"),
    }
}

/// Greys out what can't be done just now. CEF only does this for the menu it
/// builds itself, and that one is cleared to make way for the application's.
fn disable_impossible(model: &mut MenuModel, browser: &Browser, params: &ContextMenuParams) {
    let can_edit = params.edit_state_flags().as_ref().0;
    // cef_context_menu_edit_state_flags_t.
    let edits = [
        (MENU_UNDO, 1),
        (MENU_REDO, 2),
        (MENU_CUT, 4),
        (MENU_COPY, 8),
        (MENU_PASTE, 16),
        (MENU_SELECT_ALL, 64),
    ];
    for (id, flag) in edits {
        model.set_enabled(id, (can_edit & flag != 0) as _);
    }
    model.set_enabled(MENU_BACK, browser.can_go_back());
    model.set_enabled(MENU_FORWARD, browser.can_go_forward());
}

fn context_target(params: &ContextMenuParams) -> ContextTarget {
    let mut suggestions = CefStringList::new();
    params.dictionary_suggestions(Some(&mut suggestions));
    ContextTarget {
        page_url: text(&params.page_url()),
        link_url: text(&params.link_url()),
        media_url: text(&params.source_url()),
        media: match params.media_type() {
            ContextMenuMediaType::IMAGE => MediaKind::Image,
            ContextMenuMediaType::VIDEO => MediaKind::Video,
            ContextMenuMediaType::AUDIO => MediaKind::Audio,
            _ => MediaKind::None,
        },
        selection: text(&params.selection_text()),
        is_editable: params.is_editable() != 0,
        misspelled_word: text(&params.misspelled_word()),
        suggestions: super::handlers::strings(&suggestions),
        x: params.xcoord(),
        y: params.ycoord(),
    }
}

/// What the browser knows of how `entry` was fetched.
pub(crate) fn page_security(entry: &NavigationEntry) -> PageSecurity {
    let Some(status) = entry.sslstatus() else {
        return PageSecurity::default();
    };
    let named = |principal: Option<X509CertPrincipal>| {
        principal
            .map(|name| text(&name.display_name()))
            .unwrap_or_default()
    };
    let certificate = status.x509_certificate().map(|certificate| {
        let expiry = certificate.valid_expiry().val;
        SiteCertificate {
            subject: named(certificate.subject()),
            issuer: named(certificate.issuer()),
            expires: (expiry != 0).then(|| expiry / 1_000_000 - WINDOWS_TO_UNIX_EPOCH),
        }
    });
    PageSecurity {
        encrypted: status.is_secure_connection() != 0,
        certificate_errors: is_cert_status_error(status.cert_status()) != 0,
        insecure_content: status.content_status().get_raw() != 0,
        certificate,
    }
}

wrap_context_menu_handler! {
    pub(crate) struct GpuiCefContextMenuHandler {
        page: Rc<PageState>,
    }

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut cef::Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            let (Some(browser), Some(params), Some(model), Some(build)) =
                (browser, params, model, self.page.context_menu)
            else {
                return;
            };
            let target = context_target(params);
            // The application's, called from inside CEF, where a panic
            // cannot unwind. Without its menu, the page gets Chromium's.
            let Some(entries) = crate::panics::guard("the context menu", || build(&target)) else {
                return;
            };
            *self.page.context_target.borrow_mut() = Some(target);
            model.clear();
            // Submenus count down from the top of the range CEF leaves us.
            let mut first_free = MENU_USER_FIRST + MAX_MENU_COMMAND as i32;
            add_entries(model, &entries, &mut first_free);
            disable_impossible(model, browser, params);
        }

        fn on_context_menu_command(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut cef::Frame>,
            _params: Option<&mut ContextMenuParams>,
            command_id: ::std::os::raw::c_int,
            _event_flags: EventFlags,
        ) -> ::std::os::raw::c_int {
            if command_id < MENU_USER_FIRST {
                return 0;
            }
            let target = self.page.context_target.borrow_mut().take().unwrap_or_default();
            self.page.shared.push_event(WebviewEvent::ContextCommand {
                command: (command_id - MENU_USER_FIRST) as u32,
                target,
            });
            1
        }
    }
}

wrap_download_handler! {
    pub(crate) struct GpuiCefDownloadHandler {
        page: Rc<PageState>,
    }

    impl DownloadHandler {
        /// cef-rs fills in every method of a handler, and what it fills in
        /// here says no, where CEF's own default says yes: left out, every
        /// download from a link is silently cancelled.
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        /// Straight into the downloads folder, as in every browser nowadays:
        /// asking where would need a panel for each file.
        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else { return 0 };
            let Some(item) = download_item else { return 0 };
            let id = item.id();
            let reserved =
                DESTINATIONS.with(|paths| paths.borrow().values().cloned().collect::<Vec<_>>());
            let suggested = string(suggested_name);
            let path = self
                .page
                .take_save_path(&text(&item.original_url()), &suggested, &reserved)
                .unwrap_or_else(|| {
                    crate::unique_download_path(&self.page.download_dir, &suggested, &reserved)
                });
            DESTINATIONS.with(|paths| paths.borrow_mut().insert(id, path.clone()));
            let path = path.to_string_lossy();
            log::info!("download {id} starting");
            log::debug!("download {id} goes to {path}");
            callback.cont(Some(&path.as_ref().into()), 0);
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else { return };
            let id = item.id();
            log::debug!(
                "download {id}: {} of {} to {}",
                item.received_bytes(),
                item.total_bytes(),
                text(&item.full_path())
            );
            let state = if item.is_complete() != 0 {
                DownloadState::Complete
            } else if item.is_canceled() != 0 {
                DownloadState::Cancelled
            } else if item.is_interrupted() != 0 {
                DownloadState::Failed
            } else if item.is_paused() != 0 {
                DownloadState::Paused
            } else {
                DownloadState::InProgress
            };
            if state == DownloadState::Failed {
                log::warn!("download {id} failed: {:?}", item.interrupt_reason());
            }
            if state == DownloadState::Complete {
                ensure_quarantined(Path::new(&text(&item.full_path())));
            }
            DOWNLOADS.with(|downloads| {
                let mut downloads = downloads.borrow_mut();
                match (state, callback) {
                    (DownloadState::InProgress | DownloadState::Paused, Some(callback)) => {
                        downloads.insert(id, callback.clone());
                    }
                    _ => {
                        downloads.remove(&id);
                        DESTINATIONS.with(|paths| paths.borrow_mut().remove(&id));
                    }
                }
            });
            super::pump::post(RuntimeEvent::Download(DownloadUpdate {
                id,
                url: text(&item.url()),
                path: text(&item.full_path()).into(),
                received_bytes: item.received_bytes().max(0) as u64,
                total_bytes: item.total_bytes().max(0) as u64,
                bytes_per_second: item.current_speed().max(0) as u64,
                state,
                private: self.page.private,
            }));
        }
    }
}

wrap_find_handler! {
    pub(crate) struct GpuiCefFindHandler {
        page: Rc<PageState>,
    }

    impl FindHandler {
        fn on_find_result(
            &self,
            browser: Option<&mut Browser>,
            identifier: ::std::os::raw::c_int,
            count: ::std::os::raw::c_int,
            selection_rect: Option<&Rect>,
            active_match_ordinal: ::std::os::raw::c_int,
            final_update: ::std::os::raw::c_int,
        ) {
            let result = FindResult {
                count: count.max(0) as u32,
                active: active_match_ordinal.max(0) as u32,
                finished: final_update != 0,
            };
            self.page.report_find(result, selection_rect);
            if final_update != 0 && count > 0 && active_match_ordinal > 0 {
                if let Some(rect) = selection_rect {
                    if (rect.width > 0 || rect.height > 0)
                        && self
                            .page
                            .should_scroll_find_match(identifier, active_match_ordinal)
                    {
                        let zoom = browser
                            .as_deref()
                            .and_then(|b| b.host())
                            .map(|h| 1.2_f64.powf(h.zoom_level()))
                            .filter(|z| z.is_finite() && *z > 0.0)
                            .unwrap_or(1.0);
                        let js = find_scroll_into_view_js(
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                            zoom,
                        );
                        if let Some(frame) = browser.and_then(|b| b.main_frame()) {
                            frame.execute_java_script(Some(&js.as_str().into()), None, 0);
                        }
                        self.page.shared.renderer_bridge().bump_dirty();
                    }
                }
            }
            self.page.shared.mark_dirty();
        }
    }
}

wrap_pdf_print_callback! {
    pub(crate) struct GpuiCefPdfCallback {
        shared: Rc<Shared>,
    }

    impl PdfPrintCallback {
        fn on_pdf_print_finished(
            &self,
            path: Option<&CefString>,
            ok: ::std::os::raw::c_int,
        ) {
            self.shared.push_event(WebviewEvent::PdfSaved {
                path: string(path).into(),
                ok: ok != 0,
            });
        }
    }
}

/// Gives a finished download the quarantine flag if it has none, so macOS
/// checks it with Gatekeeper the first time it is opened. Chromium's own
/// download code is expected to set it, with more detail, and that one is
/// left alone: this only covers a file that arrived without any.
fn ensure_quarantined(path: &Path) {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let (Ok(file), Ok(name)) = (
        CString::new(path.as_os_str().as_bytes()),
        CString::new("com.apple.quarantine"),
    ) else {
        return;
    };
    // SAFETY: both strings are NUL-terminated and outlive the calls. A null
    // buffer with size 0 only asks whether the attribute exists.
    let present =
        unsafe { libc::getxattr(file.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) >= 0 };
    if present {
        return;
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let value = crate::quarantine_value(seconds, &app_name());
    // SAFETY: as above, and `value` is read for its length only.
    let result = unsafe {
        libc::setxattr(
            file.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if result == 0 {
        log::info!("quarantined a download that arrived without the flag");
        log::debug!("quarantined {}", path.display());
    } else {
        log::warn!(
            "could not quarantine a download: {}",
            std::io::Error::last_os_error()
        );
        log::debug!("the download not quarantined is {}", path.display());
    }
}

/// The app's name, from the bundle it runs in: `Orbit Browser` for
/// `/Applications/Orbit Browser.app/Contents/MacOS/...`.
fn app_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.ancestors()
                .filter_map(|dir| {
                    dir.file_name()?
                        .to_str()?
                        .strip_suffix(".app")
                        .map(String::from)
                })
                .last()
        })
        .unwrap_or_else(|| "Browser".to_string())
}

/// [`PageState::may_go_to`], as a rule: a page held to `held` may go to
/// `url` from `showing` only if `url` is that page, give or take a fragment,
/// and is not `showing` again unless what shows is `broken`.
fn may_go(held: Option<&str>, showing: &str, broken: bool, url: &str) -> bool {
    let Some(held) = held else {
        return true;
    };
    // That page, its fragment aside: not another file or query.
    let page = url.split('#').next().unwrap_or_default();
    page == held && (url != showing || broken)
}

/// Computes the CSS-pixel scroll delta `(dx, dy)` needed to center a
/// viewport-DIP match rectangle `(x, y, width, height)` inside a CSS
/// viewport of `(viewport_width, viewport_height)` at `zoom`.
/// Returns `None` when the match is already fully inside the viewport.
#[cfg_attr(not(test), allow(dead_code))]
fn find_match_scroll_delta(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    zoom: f64,
    viewport_width: f64,
    viewport_height: f64,
) -> Option<(f64, f64)> {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    if !viewport_width.is_finite()
        || !viewport_height.is_finite()
        || viewport_width <= 0.0
        || viewport_height <= 0.0
    {
        return None;
    }
    let left = f64::from(x) / zoom;
    let top = f64::from(y) / zoom;
    let w = f64::from(width).max(0.0) / zoom;
    let h = f64::from(height).max(0.0) / zoom;
    let right = left + w;
    let bottom = top + h;
    let in_x = left >= 0.0 && right <= viewport_width;
    let in_y = top >= 0.0 && bottom <= viewport_height;
    if in_x && in_y {
        return None;
    }
    let dx = if in_x {
        0.0
    } else {
        (left + w / 2.0) - viewport_width / 2.0
    };
    let dy = if in_y {
        0.0
    } else {
        (top + h / 2.0) - viewport_height / 2.0
    };
    if dx == 0.0 && dy == 0.0 {
        None
    } else {
        Some((dx, dy))
    }
}

/// Builds the JavaScript snippet that scrolls an off-screen find match
/// `(x, y, width, height)` (in viewport DIPs) into the center of the
/// viewport, falling back to scrollable SPA containers if `window.scrollBy`
/// does not move `window.scrollX`/`window.scrollY`.
fn find_scroll_into_view_js(x: i32, y: i32, width: i32, height: i32, zoom: f64) -> String {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    format!(
        "(function(){{\
        var z={zoom},vw=window.innerWidth,vh=window.innerHeight;\
        if(!(vw>0&&vh>0))return;\
        var l=({x})/z,t=({y})/z,w=Math.max(0,{width})/z,h=Math.max(0,{height})/z;\
        var inX=l>=0&&l+w<=vw,inY=t>=0&&t+h<=vh;\
        if(inX&&inY)return;\
        var dx=inX?0:(l+w/2)-vw/2,dy=inY?0:(t+h/2)-vh/2;\
        if(dx===0&&dy===0)return;\
        var px=window.scrollX,py=window.scrollY;\
        window.scrollBy({{left:dx,top:dy,behavior:'instant'}});\
        if(window.scrollX!==px||window.scrollY!==py)return;\
        var seen=new Set(),els=document.elementsFromPoint(vw/2,vh/2);\
        for(var i=0;i<els.length;i++){{\
        var el=els[i];\
        if(!el||el===document.documentElement||el===document.body||seen.has(el))continue;\
        seen.add(el);\
        var cs=getComputedStyle(el);\
        var cy=dy!==0&&el.scrollHeight>el.clientHeight&&(cs.overflowY==='auto'||cs.overflowY==='scroll'||cs.overflowY==='overlay');\
        var cx=dx!==0&&el.scrollWidth>el.clientWidth&&(cs.overflowX==='auto'||cs.overflowX==='scroll'||cs.overflowX==='overlay');\
        if(!cx&&!cy)continue;\
        var sx=el.scrollLeft,sy=el.scrollTop;\
        if(cx)el.scrollLeft+=dx;\
        if(cy)el.scrollTop+=dy;\
        if(el.scrollLeft!==sx||el.scrollTop!==sy)break;\
        }}\
        }})()"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const WELCOME: &str = "chrome-extension://core/orbit_bridge/welcome.html";

    #[test]
    fn a_page_not_held_goes_anywhere() {
        assert!(may_go(None, WELCOME, false, WELCOME));
        assert!(may_go(None, WELCOME, false, "https://example.com/"));
    }

    #[test]
    fn a_held_page_loads_from_the_empty_page_before_it() {
        assert!(may_go(Some(WELCOME), "data:text/html,", false, WELCOME));
        assert!(may_go(
            Some(WELCOME),
            "data:text/html,",
            false,
            &format!("{WELCOME}#import")
        ));
    }

    #[test]
    fn a_held_page_goes_nowhere_else() {
        let held = Some(WELCOME);
        // Back to the empty page, another site, another file, another query.
        assert!(!may_go(held, WELCOME, false, "data:text/html,"));
        assert!(!may_go(held, WELCOME, false, "https://example.com/"));
        assert!(!may_go(held, WELCOME, false, &format!("{WELCOME}.missing")));
        assert!(!may_go(held, WELCOME, false, &format!("{WELCOME}?x=1")));
    }

    #[test]
    fn a_held_page_reloads_only_when_broken() {
        let held = Some(WELCOME);
        assert!(!may_go(held, WELCOME, false, WELCOME));
        // Crashed, or its load failed: tried again.
        assert!(may_go(held, WELCOME, true, WELCOME));
    }

    #[test]
    fn a_click_with_modifiers_says_where_it_wants_to_go() {
        assert_eq!(
            disposition(WindowOpenDisposition::NEW_BACKGROUND_TAB),
            Some(Disposition::BackgroundTab)
        );
        assert_eq!(
            disposition(WindowOpenDisposition::NEW_FOREGROUND_TAB),
            Some(Disposition::ForegroundTab)
        );
        // A plain navigation stays where it is.
        assert_eq!(disposition(WindowOpenDisposition::CURRENT_TAB), None);
    }

    #[test]
    fn every_way_of_dying_is_reported_as_something() {
        assert_eq!(
            crash_kind(TerminationStatus::PROCESS_OOM),
            CrashKind::OutOfMemory
        );
        assert_eq!(
            crash_kind(TerminationStatus::PROCESS_WAS_KILLED),
            CrashKind::Killed
        );
        assert_eq!(
            crash_kind(TerminationStatus::ABNORMAL_TERMINATION),
            CrashKind::Crashed
        );
    }

    fn test_page_state(download_dir: PathBuf) -> Rc<PageState> {
        PageState::new(
            Shared::new("https://example.com".into()),
            None,
            download_dir,
            false,
            false,
        )
    }

    #[test]
    fn find_observations_do_not_reuse_a_previous_selection() {
        let page = test_page_state(PathBuf::new());
        let result = FindResult {
            count: 3,
            active: 2,
            finished: true,
        };
        let rect = Rect {
            x: 17,
            y: 3200,
            width: 100,
            height: 16,
        };
        assert!(page.find_update().is_none());
        page.report_find(result, Some(&rect));
        assert_eq!(
            page.find_update().unwrap().selection_rect,
            Some([17, 3200, 100, 16])
        );

        page.invalidate_find_update();
        assert!(page.find_update().is_none());
        assert_eq!(page.find_result(), result);
        page.report_find(result, Some(&Rect::default()));
        assert_eq!(page.find_update().unwrap().selection_rect, None);
        page.report_find(result, None);
        assert_eq!(page.find_update().unwrap().selection_rect, None);
        page.report_find(FindResult::default(), Some(&rect));
        assert_eq!(page.find_update().unwrap().selection_rect, None);
        page.clear_find_result();
        assert!(page.find_update().is_none());
        assert_eq!(page.find_result(), FindResult::default());
    }

    #[test]
    fn save_next_download_matches_exact_url_only_once() {
        let page = test_page_state(std::env::temp_dir());
        let dest = PathBuf::from("/tmp/exact-download.bin");
        page.save_next_download("https://example.com/a.bin", &dest);

        assert_eq!(
            page.take_save_path("https://example.com/other.bin", "other.bin", &[]),
            None
        );
        assert_eq!(
            page.take_save_path("https://example.com/a.bin", "a.bin", &[]),
            Some(dest)
        );
        assert_eq!(
            page.take_save_path("https://example.com/a.bin", "a.bin", &[]),
            None
        );
    }

    #[test]
    fn save_next_download_to_file_path_creates_parent_and_takes_once() {
        let root =
            std::env::temp_dir().join(format!("gpui-cef-save-next-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let page = test_page_state(root.clone());
        let target = root.join("nested/report.csv");

        page.save_next_download_to(&target);
        assert_eq!(
            page.take_save_path("https://any.example/download", "ignored.csv", &[]),
            Some(target.clone())
        );
        assert!(target.parent().unwrap().is_dir());
        assert_eq!(
            page.take_save_path("https://any.example/download", "ignored.csv", &[]),
            None
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_next_download_to_directory_path_uses_unique_suggested_name() {
        let root =
            std::env::temp_dir().join(format!("gpui-cef-save-next-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let page = test_page_state(root.clone());

        // Existing directory path
        let existing_dir = root.join("existing");
        std::fs::create_dir_all(&existing_dir).unwrap();
        let reserved = vec![existing_dir.join("data.zip")];
        page.save_next_download_to(&existing_dir);
        assert_eq!(
            page.take_save_path("https://any.example/1", "data.zip", &reserved),
            Some(existing_dir.join("data (1).zip"))
        );

        // Non-existent directory path indicated by trailing separator
        let trailing_dir = PathBuf::from(format!(
            "{}{}",
            root.join("created_dir").display(),
            std::path::MAIN_SEPARATOR
        ));
        page.save_next_download_to(&trailing_dir);
        assert_eq!(
            page.take_save_path("https://any.example/2", "notes.txt", &[]),
            Some(trailing_dir.join("notes.txt"))
        );
        assert!(trailing_dir.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn begin_find_tracks_first_next_and_reset() {
        let page = test_page_state(std::env::temp_dir());
        assert!(!page.begin_find("needle"));
        assert!(page.begin_find("needle"));
        assert!(!page.begin_find("other"));
        assert!(page.begin_find("other"));

        page.clear_find_result();
        assert!(!page.begin_find("other"));
    }

    #[test]
    fn should_scroll_find_match_dedups_until_reset() {
        let page = test_page_state(std::env::temp_dir());
        assert!(page.should_scroll_find_match(7, 1));
        assert!(!page.should_scroll_find_match(7, 1));
        assert!(page.should_scroll_find_match(7, 2));

        assert!(!page.begin_find("same"));
        assert!(page.should_scroll_find_match(7, 2));

        page.clear_find_result();
        assert!(page.should_scroll_find_match(7, 2));
    }

    #[test]
    fn find_match_scroll_delta_in_viewport_is_noop() {
        assert_eq!(
            find_match_scroll_delta(120, 300, 80, 20, 1.0, 1280.0, 802.0),
            None
        );
        assert_eq!(
            find_match_scroll_delta(0, 0, 1280, 802, 1.0, 1280.0, 802.0),
            None
        );
    }

    #[test]
    fn find_match_scroll_delta_centers_offscreen_match() {
        assert_eq!(
            find_match_scroll_delta(100, 3197, 80, 20, 1.0, 1280.0, 802.0),
            Some((0.0, 2806.0))
        );
    }

    #[test]
    fn find_match_scroll_delta_scales_by_zoom() {
        assert_eq!(
            find_match_scroll_delta(100, 3197, 80, 20, 2.0, 1280.0, 802.0),
            Some((0.0, 1202.5))
        );
        let js = find_scroll_into_view_js(100, 3197, 80, 20, 2.0);
        assert!(js.contains("var z=2,"));
        assert!(js.contains("window.scrollBy"));
        assert!(js.contains("elementsFromPoint"));
    }
}
