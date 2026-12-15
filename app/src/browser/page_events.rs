//! What pages tell the window they are in. Each kind of event is handled with
//! the feature it belongs to; this only sorts them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use gpui::{App, AsyncApp, Context, Entity, Global, Window};
use gpui_cef::{RuntimeEvent, Webview, WebviewEvent};

use super::BrowserWindow;
use crate::page_channel::Channels;

fn pdf_waiters() -> &'static Mutex<HashMap<PathBuf, futures::channel::oneshot::Sender<bool>>> {
    static WAITERS: OnceLock<Mutex<HashMap<PathBuf, futures::channel::oneshot::Sender<bool>>>> =
        OnceLock::new();
    WAITERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registers a one-shot waiter for an agent-triggered `print_to_pdf` at `path`.
pub(crate) fn register_pdf_waiter(path: PathBuf) -> futures::channel::oneshot::Receiver<bool> {
    let (tx, rx) = futures::channel::oneshot::channel();
    if let Ok(mut waiters) = pdf_waiters().lock() {
        waiters.insert(path, tx);
    }
    rx
}

/// Cancels a previously registered PDF completion waiter for `path`.
pub(crate) fn cancel_pdf_waiter(path: &Path) {
    if let Ok(mut waiters) = pdf_waiters().lock() {
        waiters.remove(path);
    }
}

fn resolve_pdf_waiter(path: &Path, ok: bool) -> bool {
    let tx = pdf_waiters()
        .lock()
        .ok()
        .and_then(|mut waiters| waiters.remove(path));
    if let Some(tx) = tx {
        let _ = tx.send(ok);
        true
    } else {
        false
    }
}

/// Every page's line to its scripts, app-wide and isolated per bridge
/// namespace: a page outlives its window, and a token issued for one feature
/// cannot authenticate another.
#[derive(Default)]
struct PageChannels {
    namespaces: HashMap<&'static str, Channels>,
}

impl PageChannels {
    fn is_open_any(&self, key: u64) -> bool {
        self.namespaces
            .values()
            .any(|channels| channels.is_open(key))
    }

    fn open(&mut self, namespace: &'static str, key: u64, origin: &str) -> String {
        self.namespaces
            .entry(namespace)
            .or_default()
            .open(key, origin)
    }

    fn verify(&self, namespace: &'static str, key: u64, token: Option<&str>, origin: &str) -> bool {
        self.namespaces
            .get(namespace)
            .is_some_and(|channels| channels.verify(key, token, origin))
    }

    fn close_all(&mut self, key: u64) {
        for channels in self.namespaces.values_mut() {
            channels.close(key);
        }
    }
}

impl Global for PageChannels {}

fn channel_key(webview: &Entity<Webview>) -> u64 {
    webview.entity_id().as_u64()
}

/// The token for `webview`'s `namespace` scripts while it shows `origin`.
pub(super) fn open_channel(
    webview: &Entity<Webview>,
    namespace: &'static str,
    origin: &str,
    cx: &mut App,
) -> String {
    let key = channel_key(webview);
    if !cx.default_global::<PageChannels>().is_open_any(key) {
        cx.observe_release(webview, move |_, cx| {
            cx.default_global::<PageChannels>().close_all(key);
        })
        .detach();
    }
    cx.default_global::<PageChannels>()
        .open(namespace, key, origin)
}

/// Whether a message quoting `token` comes from `webview`'s `namespace`
/// channel, which shows `origin`.
pub(super) fn channel_trusts(
    webview: &Entity<Webview>,
    namespace: &'static str,
    token: Option<&str>,
    origin: &str,
    cx: &App,
) -> bool {
    cx.try_global::<PageChannels>()
        .is_some_and(|channels| channels.verify(namespace, channel_key(webview), token, origin))
}

/// A message from a page in no tab. Says whether it is one only a tab can
/// deal with.
pub(super) fn wants_a_tab(webview: &Entity<Webview>, message: &str, cx: &mut App) -> bool {
    if let Some(text) = message.strip_prefix(crate::notifications::PREFIX) {
        super::notifications::wants_a_tab(webview, text, cx)
    } else if let Some(text) = message.strip_prefix(super::share::PREFIX) {
        super::share::wants_a_tab(webview, text, cx)
    } else {
        false
    }
}

impl BrowserWindow {
    /// Registers a one-shot waiter for an agent-triggered `print_to_pdf` at `path`.
    pub(crate) fn register_pdf_waiter(path: PathBuf) -> futures::channel::oneshot::Receiver<bool> {
        register_pdf_waiter(path)
    }

    /// Cancels a previously registered PDF completion waiter for `path`.
    pub(crate) fn cancel_pdf_waiter(path: &Path) {
        cancel_pdf_waiter(path)
    }

    /// Calls and extensions listen for their own messages.
    pub(super) fn on_page_message(
        &mut self,
        tab_id: u64,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = message.strip_prefix(crate::notifications::PREFIX) {
            self.on_notification_message(tab_id, text, window, cx);
        } else if let Some(text) = message.strip_prefix(super::share::PREFIX) {
            self.on_share_message(tab_id, text, window, cx);
        } else if let Some(text) = message.strip_prefix(super::extensions::STORE_PREFIX) {
            self.on_store_message(tab_id, text, window, cx);
        }
    }

    pub(super) fn watch_page(
        tab_id: u64,
        webview: &Entity<Webview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Caught here, inside gpui's call, a panic over one event costs only
        // that event, as long as it was not inside an update of its own.
        cx.subscribe_in(webview, window, move |this, _, event, window, cx| {
            gpui_cef::guard("a page event", || {
                this.on_page_event(tab_id, event, window, cx)
            });
        })
        .detach();
        Self::watch_page_requests(tab_id, webview, window, cx);
        Self::watch_audio(tab_id, webview, cx);
    }

    fn on_page_event(
        &mut self,
        tab_id: u64,
        event: &WebviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A tab moved to another window leaves this subscription behind.
        if !self.all_tabs().any(|tab| tab.id == tab_id) {
            return;
        }
        match event {
            WebviewEvent::Message(message) if message == "orbit-edited" => {
                // A page can invalidate its own leave check, never approve one.
                if let Some(tab) = self.tab_mut(tab_id) {
                    tab.edit_epoch = tab.edit_epoch.wrapping_add(1);
                    if let Some(page) = &tab.webview {
                        page.read(cx).note_document_edit();
                    }
                }
            }
            WebviewEvent::Message(message) => {
                self.on_idle_answer(tab_id, message, cx);
                self.on_leave_answer(tab_id, message, cx);
                self.on_orbit_page_message(tab_id, message, window, cx);
                self.on_page_message(tab_id, message, window, cx)
            }
            WebviewEvent::OpenUrl { url, disposition } => {
                self.open_from_page(tab_id, url, *disposition, window, cx)
            }
            WebviewEvent::PopupOpened {
                popup,
                url,
                disposition,
            } => self.adopt_popup(tab_id, *popup, url, *disposition, window, cx),
            WebviewEvent::PopupBlocked(_) => self.show_toast("Popup blocked", cx),
            WebviewEvent::ExternalUrl {
                url,
                frame_url,
                user_gesture,
                main_frame,
            } => self.on_external_url(tab_id, url, frame_url, *user_gesture, *main_frame, cx),
            WebviewEvent::Crashed(kind) => self.on_page_crashed(tab_id, *kind, cx),
            WebviewEvent::Fullscreen(fullscreen) => {
                self.on_page_fullscreen(tab_id, *fullscreen, window, cx)
            }
            WebviewEvent::ContextCommand { command, target } => {
                let page = self.page_of(tab_id);
                self.on_context_command(tab_id, page, *command, target, window, cx)
            }
            // Agreeing to let its window go closes nothing by itself.
            WebviewEvent::CloseRequested if self.page_agreed_to_leave(tab_id, cx) => {}
            WebviewEvent::CloseRequested => {
                let kind = self.pending_close_kind(tab_id);
                self.page_may_close(tab_id);
                if kind == super::page_requests::CloseKind::Remove {
                    self.remove_tab(tab_id, window, cx);
                } else {
                    self.on_page_close_requested(tab_id, window, cx);
                }
            }
            WebviewEvent::StatusText(text) => self.on_status_text(tab_id, text, cx),
            WebviewEvent::PdfSaved { path, ok } => {
                if !resolve_pdf_waiter(path, *ok) {
                    self.on_pdf_saved(*ok, cx);
                }
            }
        }
    }
}

/// What happened to the browser as a whole. From the pump, with nothing of
/// gpui's borrowed.
pub fn on_runtime_event(event: RuntimeEvent, cx: &mut AsyncApp) {
    cx.update(|cx: &mut App| match event {
        RuntimeEvent::Relaunched(arguments) => super::links::open_arguments(&arguments, cx),
        RuntimeEvent::Download(update) => crate::downloads::update(update, cx),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_waiter_resolves_registered_path_and_returns_false_for_unknown() {
        let path = PathBuf::from(format!("/tmp/orbit-pdf-test-{}.pdf", std::process::id()));
        let mut rx = register_pdf_waiter(path.clone());
        assert!(resolve_pdf_waiter(&path, true));
        assert_eq!(rx.try_recv().unwrap(), Some(true));
        // Second resolution for the same path has no waiter left.
        assert!(!resolve_pdf_waiter(&path, true));
    }

    #[test]
    fn pdf_waiter_cancel_drops_sender() {
        let path = PathBuf::from(format!(
            "/tmp/orbit-pdf-cancel-test-{}.pdf",
            std::process::id()
        ));
        let mut rx = register_pdf_waiter(path.clone());
        cancel_pdf_waiter(&path);
        assert!(rx.try_recv().is_err());
        assert!(!resolve_pdf_waiter(&path, false));
    }

    #[test]
    fn page_channels_reject_cross_namespace_tokens() {
        let mut channels = PageChannels::default();
        let origin = "https://meet.google.com/";

        let notify_tok = channels.open("orbit-notify", 1, origin);
        let share_tok = channels.open("orbit-share", 1, origin);
        let store_tok = channels.open("orbit-store", 1, origin);

        assert_ne!(notify_tok, share_tok);
        assert_ne!(notify_tok, store_tok);
        assert_ne!(share_tok, store_tok);

        assert!(channels.verify("orbit-notify", 1, Some(&notify_tok), origin));
        assert!(channels.verify("orbit-share", 1, Some(&share_tok), origin));
        assert!(channels.verify("orbit-store", 1, Some(&store_tok), origin));

        assert!(!channels.verify("orbit-share", 1, Some(&notify_tok), origin));
        assert!(!channels.verify("orbit-store", 1, Some(&notify_tok), origin));
        assert!(!channels.verify("orbit-notify", 1, Some(&share_tok), origin));
        assert!(!channels.verify("orbit-share", 1, Some(&store_tok), origin));

        let other_tab = channels.open("orbit-share", 2, origin);
        channels.close_all(1);
        assert!(!channels.verify("orbit-notify", 1, Some(&notify_tok), origin));
        assert!(!channels.verify("orbit-share", 1, Some(&share_tok), origin));
        assert!(!channels.verify("orbit-store", 1, Some(&store_tok), origin));
        assert!(channels.verify("orbit-share", 2, Some(&other_tab), origin));
    }
}
