//! A page in WebKit, the engine macOS has of its own, in place of Chromium.
//!
//! This is for what Chromium cannot play here: video under DRM. Netflix and
//! the like want Widevine with a browser Google has signed, which takes a
//! licence from Google. WebKit plays them with FairPlay, which every Mac has.
//! So such a page is a `WKWebView`, in the same clip view a Chromium page's
//! view sits in (`native::NativeView`), laid out and rounded and hidden by
//! the same code. It is WebKit through and through, and says so: nothing of
//! Chromium is dressed up as Safari, which the services' terms and Apple's
//! licensing of FairPlay do not allow.
//!
//! It is a plainer page than a Chromium one. It has its own sign-ins, in
//! WebKit's store for this application, and no extensions.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{c_void, CStr},
    rc::{Rc, Weak},
};

use objc2::{
    msg_send,
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
    sel,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::shared::Shared;

#[link(name = "WebKit", kind = "framework")]
extern "C" {}

/// What WebKit puts after its own name in the user agent, so that it reads
/// as Safari's does. WebKit leaves it out for an application's own views, and
/// sites that look for it then take the page for something lesser.
const AS_SAFARI: &CStr = c"Version/18.6 Safari/605.1.15";

thread_local! {
    /// The page each of our views and delegates belongs to, by address: the
    /// way back from a message AppKit or WebKit sends them.
    static PAGES: RefCell<HashMap<usize, Weak<Shared>>> = RefCell::default();
}

fn page_of(object: &AnyObject) -> Option<Rc<Shared>> {
    let key = object as *const AnyObject as usize;
    PAGES.with_borrow(|pages| pages.get(&key).and_then(Weak::upgrade))
}

use super::objc_util::ns_string_autoreleased as ns_string;

/// What an `NSString` says. Empty for none.
///
/// # Safety
/// `string` is null or a live `NSString`.
unsafe fn text_of(string: *mut AnyObject) -> String {
    let Some(string) = string.as_ref() else {
        return String::new();
    };
    let bytes: *const std::ffi::c_char = msg_send![string, UTF8String];
    if bytes.is_null() {
        return String::new();
    }
    CStr::from_ptr(bytes).to_string_lossy().into_owned()
}

/// The keystroke a key event is, as gpui names them, if it is one an
/// application could have bound: with Command or Control held.
///
/// # Safety
/// `event` is a live key `NSEvent`.
pub(crate) unsafe fn keystroke_of(event: &AnyObject) -> Option<gpui::Keystroke> {
    const SHIFT: usize = 1 << 17;
    const CONTROL: usize = 1 << 18;
    const OPTION: usize = 1 << 19;
    const COMMAND: usize = 1 << 20;
    let flags: usize = msg_send![event, modifierFlags];
    if flags & (COMMAND | CONTROL) == 0 {
        return None;
    }
    // The key as it is with nothing held: Shift would make it a capital, or
    // the sign above a digit, and Option something else again.
    let plain: *mut AnyObject = msg_send![event, charactersByApplyingModifiers: 0_usize];
    let plain = text_of(plain);
    let mut chars = plain.chars();
    let (Some(first), None) = (chars.next(), chars.next()) else {
        return None;
    };
    let key = match first {
        '\r' | '\u{3}' => "enter".to_string(),
        '\t' => "tab".to_string(),
        ' ' => "space".to_string(),
        '\u{1b}' => "escape".to_string(),
        '\u{7f}' | '\u{8}' => "backspace".to_string(),
        '\u{f700}' => "up".to_string(),
        '\u{f701}' => "down".to_string(),
        '\u{f702}' => "left".to_string(),
        '\u{f703}' => "right".to_string(),
        '\u{f728}' => "delete".to_string(),
        '\u{f729}' => "home".to_string(),
        '\u{f72b}' => "end".to_string(),
        '\u{f72c}' => "pageup".to_string(),
        '\u{f72d}' => "pagedown".to_string(),
        other if other.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&other) => return None,
        other => other.to_lowercase().collect(),
    };
    Some(gpui::Keystroke {
        modifiers: gpui::Modifiers {
            control: flags & CONTROL != 0,
            alt: flags & OPTION != 0,
            shift: flags & SHIFT != 0,
            platform: flags & COMMAND != 0,
            function: false,
        },
        key,
        key_char: None,
    })
}

/// Our view's `performKeyEquivalent:`. The application's own shortcuts are
/// taken here, before WebKit or the page can have them, and handed to gpui
/// by the pump, as a Chromium page's are. Everything else is WebKit's.
extern "C-unwind" fn key_equivalent(this: &AnyObject, _: Sel, event: *mut AnyObject) -> Bool {
    // SAFETY: AppKit calls this with a live key event. The message to super
    // is the one being overridden, with the same argument.
    unsafe {
        if let (Some(event), Some(page)) = (event.as_ref(), page_of(this)) {
            if let Some(keystroke) = keystroke_of(event) {
                if page.is_reserved_shortcut(&keystroke) {
                    page.push_shortcut(keystroke);
                    return Bool::YES;
                }
            }
        }
        match AnyClass::get(c"WKWebView") {
            Some(webkit) => msg_send![super(this, webkit), performKeyEquivalent: event],
            None => Bool::NO,
        }
    }
}

/// Our view's `becomeFirstResponder`: a click in the page gives it the
/// keyboard, and gpui has to hear of it, or its focus stays where it was and
/// the next shortcut goes to the wrong thing.
extern "C-unwind" fn become_first_responder(this: &AnyObject, _: Sel) -> Bool {
    if let Some(page) = page_of(this) {
        page.set_page_got_focus();
    }
    // SAFETY: the message being overridden, passed on.
    unsafe {
        match AnyClass::get(c"WKWebView") {
            Some(webkit) => msg_send![super(this, webkit), becomeFirstResponder],
            None => Bool::NO,
        }
    }
}

/// `WKWebView`, with the two overrides above.
fn view_class() -> Option<&'static AnyClass> {
    static CLASS: std::sync::OnceLock<Option<&'static AnyClass>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"OrbitWebKitView", AnyClass::get(c"WKWebView")?)?;
        // SAFETY: the signatures match what AppKit calls these with.
        unsafe {
            builder.add_method(
                sel!(performKeyEquivalent:),
                key_equivalent as extern "C-unwind" fn(_, _, _) -> _,
            );
            builder.add_method(
                sel!(becomeFirstResponder),
                become_first_responder as extern "C-unwind" fn(_, _) -> _,
            );
        }
        Some(builder.register())
    })
}

/// The UI delegate's `webView:createWebViewWithConfiguration:
/// forNavigationAction:windowFeatures:`. The page wants a window: a link
/// with `target=_blank`, or `window.open`. It gets none of WebKit's, which
/// would have nowhere to show. The address goes to the application, to open
/// as a tab in whichever engine suits it.
extern "C-unwind" fn create_web_view(
    this: &AnyObject,
    _: Sel,
    _view: *mut AnyObject,
    _configuration: *mut AnyObject,
    action: *mut AnyObject,
    _features: *mut AnyObject,
) -> *mut AnyObject {
    // SAFETY: WebKit calls this with a live navigation action.
    unsafe {
        if let (Some(action), Some(page)) = (action.as_ref(), page_of(this)) {
            let request: *mut AnyObject = msg_send![action, request];
            if let Some(request) = request.as_ref() {
                let url: *mut AnyObject = msg_send![request, URL];
                if let Some(url) = url.as_ref() {
                    let url = text_of(msg_send![url, absoluteString]);
                    if !url.is_empty() {
                        page.push_event(crate::WebviewEvent::OpenUrl {
                            url,
                            disposition: crate::Disposition::ForegroundTab,
                        });
                        page.mark_dirty();
                    }
                }
            }
        }
    }
    std::ptr::null_mut()
}

fn delegate_class() -> Option<&'static AnyClass> {
    static CLASS: std::sync::OnceLock<Option<&'static AnyClass>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"OrbitWebKitDelegate", AnyClass::get(c"NSObject")?)?;
        // SAFETY: the signature matches `WKUIDelegate`'s.
        unsafe {
            builder.add_method(
                sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:),
                create_web_view as extern "C-unwind" fn(_, _, _, _, _, _) -> _,
            );
        }
        Some(builder.register())
    })
}

/// What a page is showing and can do, as WebKit has it now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct State {
    pub title: String,
    pub url: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

/// A `WKWebView` of ours and its delegate. One reference to each is held
/// here, and given up in [`Self::dispose`].
#[derive(Clone, Copy)]
pub(crate) struct WebKitPage {
    view: *mut AnyObject,
    delegate: *mut AnyObject,
}

impl WebKitPage {
    /// Makes the view, `size` in points, in `parent` (gpui's view), and
    /// starts it on `url`. `None` where there is no WebKit to be had.
    pub(crate) fn create(
        parent: *mut c_void,
        size: (f64, f64),
        url: &str,
        page: &Rc<Shared>,
    ) -> Option<Self> {
        let parent: *mut AnyObject = parent.cast();
        // SAFETY: WebKit's documented way to make a web view, on the main
        // thread, into gpui's live content view.
        unsafe {
            let parent = parent.as_ref()?;
            let configuration: *mut AnyObject =
                msg_send![AnyClass::get(c"WKWebViewConfiguration")?, new];
            let configuration_ref = configuration.as_ref()?;
            let as_safari: *mut AnyObject = msg_send![
                AnyClass::get(c"NSString")?,
                stringWithUTF8String: AS_SAFARI.as_ptr()
            ];
            let _: () = msg_send![configuration_ref, setApplicationNameForUserAgent: as_safari];
            // A video's own fullscreen button, which is off unless asked for
            // (macOS 12.3 and later).
            let preferences: *mut AnyObject = msg_send![configuration_ref, preferences];
            if let Some(preferences) = preferences.as_ref() {
                let can: Bool =
                    msg_send![preferences, respondsToSelector: sel!(setElementFullscreenEnabled:)];
                if can.as_bool() {
                    let _: () = msg_send![preferences, setElementFullscreenEnabled: Bool::YES];
                }
            }
            let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(size.0, size.1));
            let view: *mut AnyObject = msg_send![view_class()?, alloc];
            let view: *mut AnyObject =
                msg_send![view, initWithFrame: frame, configuration: configuration_ref];
            let _: () = msg_send![configuration, release];
            let view_ref = view.as_ref()?;
            let _: () = msg_send![view_ref, setAllowsBackForwardNavigationGestures: Bool::YES];
            let _: () = msg_send![view_ref, setAllowsMagnification: Bool::YES];
            let delegate: *mut AnyObject = msg_send![delegate_class()?, new];
            let _: () = msg_send![view_ref, setUIDelegate: delegate];
            PAGES.with_borrow_mut(|pages| {
                pages.insert(view as usize, Rc::downgrade(page));
                pages.insert(delegate as usize, Rc::downgrade(page));
            });
            let _: () = msg_send![parent, addSubview: view_ref];
            let made = Self { view, delegate };
            made.load_url(url);
            Some(made)
        }
    }

    /// The view, for [`super::native::NativeView::wrap`].
    pub(crate) fn view_ptr(&self) -> *mut c_void {
        self.view.cast()
    }

    fn view(&self) -> &AnyObject {
        // SAFETY: ours until `dispose`, which consumes the only copy that
        // is used afterwards.
        unsafe { &*self.view }
    }

    pub(crate) fn load_url(&self, url: &str) {
        let Some(text) = ns_string(url) else {
            return;
        };
        // SAFETY: plain Foundation and WebKit messages on live objects.
        unsafe {
            let (Some(url_class), Some(request_class)) =
                (AnyClass::get(c"NSURL"), AnyClass::get(c"NSURLRequest"))
            else {
                return;
            };
            let url: *mut AnyObject = msg_send![url_class, URLWithString: text];
            if url.is_null() {
                log::warn!("WebKit was given an address it cannot read");
                return;
            }
            let request: *mut AnyObject = msg_send![request_class, requestWithURL: url];
            let _: *mut AnyObject = msg_send![self.view(), loadRequest: request];
        }
    }

    pub(crate) fn reload(&self, ignoring_cache: bool) {
        // SAFETY: as above.
        unsafe {
            let _: *mut AnyObject = if ignoring_cache {
                msg_send![self.view(), reloadFromOrigin]
            } else {
                msg_send![self.view(), reload]
            };
        }
    }

    pub(crate) fn stop(&self) {
        // SAFETY: as above.
        unsafe {
            let _: () = msg_send![self.view(), stopLoading];
        }
    }

    pub(crate) fn go_back(&self) {
        // SAFETY: as above.
        unsafe {
            let _: *mut AnyObject = msg_send![self.view(), goBack];
        }
    }

    pub(crate) fn go_forward(&self) {
        // SAFETY: as above.
        unsafe {
            let _: *mut AnyObject = msg_send![self.view(), goForward];
        }
    }

    /// Runs a script in the page, with nothing made of what comes of it.
    pub(crate) fn eval(&self, script: &str) {
        let Some(script) = ns_string(script) else {
            return;
        };
        // SAFETY: as above. The completion handler is a block, and none is
        // allowed. `msg_send!` has no way to say "no block" without the
        // block's type, so this one message goes by `objc_msgSend` itself,
        // with the signature WebKit declares for it.
        unsafe {
            let send: unsafe extern "C-unwind" fn() = objc2::ffi::objc_msgSend;
            let send: unsafe extern "C-unwind" fn(
                *mut AnyObject,
                Sel,
                *mut AnyObject,
                *mut c_void,
            ) = std::mem::transmute(send);
            send(
                self.view,
                sel!(evaluateJavaScript:completionHandler:),
                script,
                std::ptr::null_mut(),
            );
        }
    }

    pub(crate) fn set_magnification(&self, factor: f64) {
        // SAFETY: as above.
        unsafe {
            let _: () = msg_send![self.view(), setPageZoom: factor];
        }
    }

    pub(crate) fn magnification(&self) -> f64 {
        // SAFETY: as above.
        unsafe { msg_send![self.view(), pageZoom] }
    }

    pub(crate) fn state(&self) -> State {
        // SAFETY: as above.
        unsafe {
            let url: *mut AnyObject = msg_send![self.view(), URL];
            let url = match url.as_ref() {
                Some(url) => text_of(msg_send![url, absoluteString]),
                None => String::new(),
            };
            let loading: Bool = msg_send![self.view(), isLoading];
            let back: Bool = msg_send![self.view(), canGoBack];
            let forward: Bool = msg_send![self.view(), canGoForward];
            State {
                title: text_of(msg_send![self.view(), title]),
                url,
                loading: loading.as_bool(),
                can_go_back: back.as_bool(),
                can_go_forward: forward.as_bool(),
            }
        }
    }

    /// Stops the page and lets the view and its delegate go. The view has
    /// been taken out of the window by then (`NativeView::dispose`).
    pub(crate) fn dispose(self) {
        PAGES.with_borrow_mut(|pages| {
            pages.remove(&(self.view as usize));
            pages.remove(&(self.delegate as usize));
        });
        // SAFETY: the last use of both; `create` owns a reference to each.
        unsafe {
            let _: () = msg_send![self.view(), stopLoading];
            let _: () = msg_send![self.view(), setUIDelegate: std::ptr::null_mut::<AnyObject>()];
            let _: () = msg_send![self.view, release];
            let _: () = msg_send![self.delegate, release];
        }
    }
}
