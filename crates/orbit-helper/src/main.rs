//! The binary CEF spawns for its child processes (renderer, GPU, utility, ...).
//!
//! macOS requires those to be a separate executable, shipped inside the `.app`
//! as `Frameworks/<name> Helper.app`. `bundle-cef-app` reads
//! `package.metadata.cef.bundle.helper_name` and puts this binary there.
//!
//! Only macOS uses CEF, so on every other platform this is an empty program that
//! exists to keep the target list identical across platforms.
//!
//! In a renderer it also runs Orbit's page scripts, in every frame of every web
//! page before anything of the page's own: what Alloy-style pages lack, such
//! as `Notification`, can only be filled in from the inside, and only if the
//! page has not looked yet. They run in the page's own world, so the page can
//! read and overwrite them: what they report is input from the page.

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod renderer {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};

    use cef::{rc::Rc as _, *};

    /// Core page scripts run in every web frame before any page script runs.
    /// Wrapped in a single lexical IIFE so the private bridge factory and reply
    /// dispatcher are returned directly to V8 without attaching anything to
    /// `window`.
    const CORE_PAGE_SCRIPT: &str = concat!(
        "(() => {\n",
        include_str!("page_scripts/first_paint.js"),
        "\n",
        include_str!("page_scripts/notifications.js"),
        "\n",
        include_str!("page_scripts/drafts.js"),
        "\n",
        include_str!("page_scripts/audio.js"),
        "\n",
        include_str!("page_scripts/display_capture.js"),
        "\nreturn { bridge: __orbitMakeBridge, dispatch: __orbitDispatch };\n",
        "})()",
    );

    /// Chrome Web Store install helper, evaluated only on Web Store origins.
    const WEB_STORE_SCRIPT: &str = include_str!("page_scripts/web_store.js");

    /// Private tamper-proof agent fast-path factory evaluated in each web frame
    /// before any page script runs. Never attaches globals to `window`.
    const AGENT_RENDERER_FACTORY: &str = include_str!("page_scripts/agent_renderer.js");

    const MSG_AGENT_REQ: &str = "orbit.agent.req";
    const MSG_AGENT_RES: &str = "orbit.agent.res";
    const MSG_AGENT_DIRTY: &str = "orbit.agent.dirty";
    const MSG_AGENT_NAV_HINT: &str = "orbit.agent.nav_hint";
    const MSG_AGENT_WATCH_HIT: &str = "orbit.agent.watch_hit";
    const MSG_PAGE_REPLY: &str = "orbit.page.reply";

    thread_local! {
        static FRAMES: RefCell<HashMap<String, (V8Context, V8Value)>> = RefCell::new(HashMap::new());
        static PAGE_BRIDGES: RefCell<HashMap<String, (V8Context, V8Value)>> =
            RefCell::new(HashMap::new());
        static EAGER_BROWSERS: RefCell<HashSet<i32>> = RefCell::new(HashSet::new());
    }

    /// Whether a frame showing `url` is a web page. Extension pages and
    /// Chromium's own have their own APIs and nothing to gain.
    pub(super) fn is_web_page(url: &str) -> bool {
        url.starts_with("http://") || url.starts_with("https://") || url == "about:blank"
    }

    /// The page's origin in the form `page_channel::origin_of` writes it, like
    /// `https://meet.google.com/`. `None` for anything but a web address.
    pub(super) fn origin_of(url: &str) -> Option<String> {
        let (scheme, rest) = url.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let authority = rest.split(['/', '?', '#', '\\']).next()?;
        let host = authority.rsplit('@').next()?.to_ascii_lowercase();
        (!host.is_empty()).then(|| format!("{scheme}://{host}/"))
    }

    /// Whether `url` belongs to the Chrome Web Store, where `web_store.js`
    /// should be injected.
    pub(super) fn is_web_store_url(url: &str) -> bool {
        let Some(rest) = url.strip_prefix("https://") else {
            return false;
        };
        let rest_no_frag = rest.split('#').next().unwrap_or(rest);
        let authority = rest_no_frag
            .split(['/', '?', '\\'])
            .next()
            .unwrap_or(rest_no_frag);
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let host = host_port.split(':').next().unwrap_or(host_port);
        if host.eq_ignore_ascii_case("chromewebstore.google.com") {
            return true;
        }
        if host.eq_ignore_ascii_case("chrome.google.com") {
            let after_host = &rest_no_frag[authority.len()..];
            return after_host == "/webstore"
                || after_host.starts_with("/webstore/")
                || after_host.starts_with("/webstore?");
        }
        false
    }

    wrap_v8_handler! {
        struct DirtyNotifyHandler {
            frame: Frame,
        }

        impl V8Handler {
            fn execute(
                &self,
                _name: Option<&CefString>,
                _object: Option<&mut V8Value>,
                arguments: Option<&[Option<V8Value>]>,
                _retval: Option<&mut Option<V8Value>>,
                _exception: Option<&mut CefString>,
            ) -> ::std::os::raw::c_int {
                if self.frame.is_valid() != 0 {
                    let is_nav = arguments
                        .and_then(|args| args.first())
                        .and_then(|arg| arg.as_ref())
                        .is_some_and(|val| {
                            val.is_string() != 0
                                && CefStringUtf16::from(&val.string_value()).to_string() == "nav"
                        });
                    let msg_name = if is_nav {
                        MSG_AGENT_NAV_HINT
                    } else {
                        MSG_AGENT_DIRTY
                    };
                    if let Some(mut msg) = process_message_create(Some(&msg_name.into())) {
                        self.frame
                            .send_process_message(ProcessId::BROWSER, Some(&mut msg));
                    }
                }
                1
            }
        }
    }

    wrap_v8_handler! {
        struct WatchNotifyHandler {
            frame: Frame,
        }

        impl V8Handler {
            fn execute(
                &self,
                _name: Option<&CefString>,
                _object: Option<&mut V8Value>,
                arguments: Option<&[Option<V8Value>]>,
                _retval: Option<&mut Option<V8Value>>,
                _exception: Option<&mut CefString>,
            ) -> ::std::os::raw::c_int {
                if self.frame.is_valid() != 0 {
                    let (Some(watch_id_str), Some(payload_json_str)) = (
                        arguments
                            .and_then(|args| args.first())
                            .and_then(|arg| arg.as_ref())
                            .filter(|val| val.is_string() != 0)
                            .map(|val| CefStringUtf16::from(&val.string_value()).to_string()),
                        arguments
                            .and_then(|args| args.get(1))
                            .and_then(|arg| arg.as_ref())
                            .filter(|val| val.is_string() != 0)
                            .map(|val| CefStringUtf16::from(&val.string_value()).to_string()),
                    ) else {
                        return 1;
                    };
                    if let Some(mut msg) = process_message_create(Some(&MSG_AGENT_WATCH_HIT.into()))
                    {
                        if let Some(args) = msg.argument_list() {
                            args.set_string(0, Some(&watch_id_str.as_str().into()));
                            args.set_string(1, Some(&payload_json_str.as_str().into()));
                        }
                        self.frame
                            .send_process_message(ProcessId::BROWSER, Some(&mut msg));
                    }
                }
                1
            }
        }
    }

    const SHM_HEADER_LEN: usize = 12;

    /// Encodes `[req_id: u64 LE][payload_len: u32 LE][payload]` into `dst`.
    /// Returns `None` if `payload.len() > u32::MAX` or `dst` is too small.
    fn write_shm_frame(req_id: u64, payload: &[u8], dst: &mut [u8]) -> Option<usize> {
        let payload_len = u32::try_from(payload.len()).ok()?;
        let total_len = SHM_HEADER_LEN.checked_add(payload.len())?;
        if dst.len() < total_len {
            return None;
        }
        dst[..8].copy_from_slice(&req_id.to_le_bytes());
        dst[8..12].copy_from_slice(&payload_len.to_le_bytes());
        dst[12..total_len].copy_from_slice(payload);
        Some(total_len)
    }

    fn send_agent_response(frame: &Frame, req_id: u64, req_id_str: &str, json: &str) {
        let bytes = json.as_bytes();
        if let Some(total_len) = u32::try_from(bytes.len())
            .ok()
            .and_then(|_| SHM_HEADER_LEN.checked_add(bytes.len()))
        {
            if let Some(builder) =
                shared_process_message_builder_create(Some(&MSG_AGENT_RES.into()), total_len)
            {
                if builder.is_valid() != 0 && builder.size() >= total_len {
                    let ptr = builder.memory() as *mut u8;
                    if !ptr.is_null() {
                        // SAFETY: builder is valid, non-null, and size >= total_len.
                        let dst = unsafe { std::slice::from_raw_parts_mut(ptr, total_len) };
                        if write_shm_frame(req_id, bytes, dst).is_some() {
                            if let Some(mut reply) = builder.build() {
                                frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
                                return;
                            }
                        }
                    }
                }
            }
        }

        if let Some(mut reply) = process_message_create(Some(&MSG_AGENT_RES.into())) {
            if let Some(args) = reply.argument_list() {
                args.set_string(0, Some(&req_id_str.into()));
                args.set_string(1, Some(&json.into()));
            }
            frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
        }
    }

    fn ensure_agent_handler(frame: &Frame, context: &V8Context) -> Option<(V8Context, V8Value)> {
        let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
        if let Some(existing) = FRAMES.with(|frames| frames.borrow().get(&frame_id).cloned()) {
            return Some(existing);
        }
        if context.is_valid() == 0 {
            return None;
        }

        let mut factory_val = None;
        let mut factory_exc = None;
        context.eval(
            Some(&AGENT_RENDERER_FACTORY.into()),
            None,
            1,
            Some(&mut factory_val),
            Some(&mut factory_exc),
        );

        let factory = factory_val?;
        if factory.is_function() == 0 || context.enter() == 0 {
            return None;
        }

        let mut handler = DirtyNotifyHandler::new(frame.clone());
        let notify_fn = v8_value_create_function(Some(&"notifyDirty".into()), Some(&mut handler));
        let mut watch_handler = WatchNotifyHandler::new(frame.clone());
        let watch_fn =
            v8_value_create_function(Some(&"notifyWatch".into()), Some(&mut watch_handler));
        let handle = factory.execute_function(None, Some(&[notify_fn, watch_fn]));
        context.exit();

        let handle_fn = handle?;
        if handle_fn.is_function() == 0 {
            return None;
        }

        let entry = (context.clone(), handle_fn);
        FRAMES.with(|frames| {
            frames.borrow_mut().insert(frame_id, entry.clone());
        });
        Some(entry)
    }

    wrap_render_process_handler! {
        pub(super) struct OrbitRenderProcessHandler;

        impl RenderProcessHandler {
            fn on_browser_created(
                &self,
                browser: Option<&mut Browser>,
                extra_info: Option<&mut DictionaryValue>,
            ) {
                if let (Some(browser), Some(extra_info)) = (browser, extra_info) {
                    if extra_info.has_key(Some(&"orbit_eager_agent".into())) != 0
                        && extra_info.bool(Some(&"orbit_eager_agent".into())) != 0
                    {
                        let id = browser.identifier();
                        EAGER_BROWSERS.with(|browsers| {
                            browsers.borrow_mut().insert(id);
                        });
                    }
                }
            }

            fn on_browser_destroyed(&self, browser: Option<&mut Browser>) {
                if let Some(browser) = browser {
                    let id = browser.identifier();
                    EAGER_BROWSERS.with(|browsers| {
                        browsers.borrow_mut().remove(&id);
                    });
                }
            }

            fn on_context_created(
                &self,
                browser: Option<&mut Browser>,
                frame: Option<&mut Frame>,
                context: Option<&mut V8Context>,
            ) {
                let (Some(frame), Some(context)) = (frame, context) else {
                    return;
                };
                let url = CefStringUtf16::from(&frame.url()).to_string();
                if !is_web_page(&url) {
                    return;
                }

                let mut value = None;
                let mut exception = None;
                context.eval(
                    Some(&CORE_PAGE_SCRIPT.into()),
                    None,
                    1,
                    Some(&mut value),
                    Some(&mut exception),
                );

                let (bridge, dispatch) = match value {
                    Some(obj) if obj.is_object() != 0 && context.enter() != 0 => {
                        let bridge = obj
                            .value_bykey(Some(&"bridge".into()))
                            .filter(|val| val.is_function() != 0);
                        let dispatch = obj
                            .value_bykey(Some(&"dispatch".into()))
                            .filter(|val| val.is_function() != 0);
                        context.exit();
                        (bridge, dispatch)
                    }
                    _ => (None, None),
                };

                if frame.is_main() != 0 {
                    if let Some(dispatch) = dispatch {
                        let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
                        PAGE_BRIDGES.with(|bridges| {
                            bridges
                                .borrow_mut()
                                .insert(frame_id, (context.clone(), dispatch));
                        });
                    }
                }

                if is_web_store_url(&url) {
                    let mut store_val = None;
                    let mut store_exc = None;
                    context.eval(
                        Some(&WEB_STORE_SCRIPT.into()),
                        None,
                        1,
                        Some(&mut store_val),
                        Some(&mut store_exc),
                    );
                    if let Some(store_fn) = store_val.filter(|val| val.is_function() != 0) {
                        if context.enter() != 0 {
                            let bridge_arg = bridge.or_else(v8_value_create_undefined);
                            let _ = store_fn.execute_function(None, Some(&[bridge_arg]));
                            context.exit();
                        }
                    }
                }

                let eager = browser.is_some_and(|b| {
                    let id = b.identifier();
                    EAGER_BROWSERS.with(|browsers| browsers.borrow().contains(&id))
                });
                if eager {
                    let _ = ensure_agent_handler(frame, context);
                }
            }

            fn on_context_released(
                &self,
                _browser: Option<&mut Browser>,
                frame: Option<&mut Frame>,
                context: Option<&mut V8Context>,
            ) {
                let mut context = context;
                let Some(frame) = frame else {
                    return;
                };
                let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
                FRAMES.with(|frames| {
                    frames.borrow_mut().remove(&frame_id);
                });
                PAGE_BRIDGES.with(|bridges| {
                    let mut bridges = bridges.borrow_mut();
                    let remove = bridges.get(&frame_id).is_some_and(|(stored, _)| {
                        stored.is_valid() == 0
                            || match context.as_mut() {
                                Some(ctx) => stored.is_same(Some(*ctx)) != 0,
                                None => true,
                            }
                    });
                    if remove {
                        bridges.remove(&frame_id);
                    }
                });
            }

            fn on_process_message_received(
                &self,
                _browser: Option<&mut Browser>,
                frame: Option<&mut Frame>,
                _source_process: ProcessId,
                message: Option<&mut ProcessMessage>,
            ) -> ::std::os::raw::c_int {
                let (Some(frame), Some(message)) = (frame, message) else {
                    return 0;
                };
                let msg_name = CefStringUtf16::from(&message.name()).to_string();
                if msg_name == MSG_PAGE_REPLY {
                    if frame.is_main() == 0 {
                        return 1;
                    }
                    let Some(args) = message.argument_list() else {
                        return 1;
                    };
                    if args.size() < 3 {
                        return 1;
                    }
                    let receiver = CefStringUtf16::from(&args.string(0)).to_string();
                    let expected_origin = CefStringUtf16::from(&args.string(1)).to_string();
                    let payload_json = CefStringUtf16::from(&args.string(2)).to_string();
                    let frame_url = CefStringUtf16::from(&frame.url()).to_string();
                    if origin_of(&frame_url).as_deref() != Some(expected_origin.as_str()) {
                        return 1;
                    }
                    let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
                    let entry =
                        PAGE_BRIDGES.with(|bridges| bridges.borrow().get(&frame_id).cloned());
                    if let Some((ctx, dispatch)) = entry {
                        if ctx.is_valid() != 0 && ctx.enter() != 0 {
                            let v8_receiver = v8_value_create_string(Some(&receiver.as_str().into()));
                            let v8_json = v8_value_create_string(Some(&payload_json.as_str().into()));
                            let _ =
                                dispatch.execute_function(None, Some(&[v8_receiver, v8_json]));
                            ctx.exit();
                        }
                    }
                    return 1;
                }
                if msg_name != MSG_AGENT_REQ {
                    return 0;
                }

                let Some(args) = message.argument_list() else {
                    return 1;
                };
                let req_id_str = CefStringUtf16::from(&args.string(0)).to_string();
                let req_id = req_id_str.parse::<u64>().unwrap_or(0);
                let op_str = CefStringUtf16::from(&args.string(1)).to_string();
                let params_json = CefStringUtf16::from(&args.string(2)).to_string();

                let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
                let entry = FRAMES
                    .with(|frames| frames.borrow().get(&frame_id).cloned())
                    .or_else(|| frame.v8_context().and_then(|ctx| ensure_agent_handler(frame, &ctx)));

                let response_json = match entry {
                    Some((ctx, handle)) if ctx.is_valid() != 0 && ctx.enter() != 0 => {
                        let v8_op = v8_value_create_string(Some(&op_str.as_str().into()));
                        let v8_params = v8_value_create_string(Some(&params_json.as_str().into()));
                        let result = handle.execute_function(None, Some(&[v8_op, v8_params]));
                        let out = match result {
                            Some(val) if val.is_string() != 0 => {
                                CefStringUtf16::from(&val.string_value()).to_string()
                            }
                            _ => r#"{"ok":false,"error":"Renderer agent handler returned invalid result."}"#.to_string(),
                        };
                        ctx.exit();
                        out
                    }
                    _ => r#"{"ok":false,"error":"Frame agent handler is not initialized."}"#.to_string(),
                };

                send_agent_response(frame, req_id, &req_id_str, &response_json);
                1
            }
        }
    }

    wrap_app! {
        pub(super) struct OrbitHelperApp;

        impl App {
            fn render_process_handler(&self) -> Option<RenderProcessHandler> {
                Some(OrbitRenderProcessHandler::new())
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn is_web_page_matches_http_https_and_about_blank() {
            for allowed in [
                "http://example.com",
                "https://example.com/path?q=1",
                "about:blank",
            ] {
                assert!(is_web_page(allowed), "expected web page: {allowed}");
            }
            for blocked in [
                "",
                "chrome://settings",
                "chrome-extension://abcdef/popup.html",
                "sedna://history",
                "orbit://history",
                "file:///tmp/a.html",
                "data:text/html,hi",
                "about:blank#frag",
                "HTTP://example.com",
            ] {
                assert!(!is_web_page(blocked), "expected non-web page: {blocked}");
            }
        }

        #[test]
        fn origin_of_normalizes_http_https_and_strips_userinfo() {
            assert_eq!(
                origin_of("https://mail.google.com/mail/u/0/#inbox").as_deref(),
                Some("https://mail.google.com/")
            );
            assert_eq!(
                origin_of("http://localhost:3000/a?b=c").as_deref(),
                Some("http://localhost:3000/")
            );
            assert_eq!(
                origin_of("HTTPS://Slack.COM").as_deref(),
                Some("https://slack.com/")
            );
            assert_eq!(
                origin_of("https://mail.google.com@evil.example/inbox").as_deref(),
                Some("https://evil.example/")
            );
            assert_eq!(
                origin_of("https://evil.example\\@mail.google.com/").as_deref(),
                Some("https://evil.example/")
            );
            for non_web in [
                "",
                "about:blank",
                "file:///etc/passwd",
                "chrome-extension://abc/page.html",
                "https://",
                "https://user@",
            ] {
                assert_eq!(origin_of(non_web), None, "expected None for {non_web}");
            }
        }

        #[test]
        fn is_web_store_url_matches_only_chrome_web_store_origins() {
            for allowed in [
                "https://chromewebstore.google.com",
                "https://chromewebstore.google.com/",
                "https://chromewebstore.google.com/detail/ublock-origin/cjpalhdlnbpafiamejdnhcphjbkeiagm",
                "https://chromewebstore.google.com?hl=en",
                "https://chrome.google.com/webstore",
                "https://chrome.google.com/webstore/",
                "https://chrome.google.com/webstore/category/extensions",
                "https://chrome.google.com/webstore?hl=en",
            ] {
                assert!(is_web_store_url(allowed), "expected web store: {allowed}");
            }
            for blocked in [
                "",
                "http://chromewebstore.google.com/",
                "https://evil-chromewebstore.google.com/",
                "https://chromewebstore.google.com.evil.example/",
                "https://chromewebstore.google.com:x@evil.com/",
                "https://chromewebstore.google.com@evil.com/",
                "https://chrome.google.com:x@evil.com/webstore",
                "https://evil.com\\@chromewebstore.google.com/",
                "https://chrome.google.com/",
                "https://chrome.google.com/webstore-fake",
                "https://example.com/webstore?chromewebstore.google.com",
                "about:blank",
            ] {
                assert!(
                    !is_web_store_url(blocked),
                    "expected non-web store: {blocked}"
                );
            }
        }

        #[test]
        fn write_shm_frame_encodes_12_byte_le_header_and_payload() {
            let req_id: u64 = 0x0102_0304_0506_0708;
            let payload = br#"{"ok":true}"#;
            let mut buf = vec![0xAAu8; SHM_HEADER_LEN + payload.len() + 4];

            let written = write_shm_frame(req_id, payload, &mut buf).unwrap();
            assert_eq!(written, SHM_HEADER_LEN + payload.len());
            assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), req_id);
            assert_eq!(
                u32::from_le_bytes(buf[8..12].try_into().unwrap()),
                payload.len() as u32
            );
            assert_eq!(&buf[12..written], payload);
        }

        #[test]
        fn write_shm_frame_handles_empty_payload_and_short_buffer() {
            let mut exact = [0u8; SHM_HEADER_LEN];
            assert_eq!(write_shm_frame(42, b"", &mut exact), Some(SHM_HEADER_LEN));
            assert_eq!(u64::from_le_bytes(exact[0..8].try_into().unwrap()), 42);
            assert_eq!(u32::from_le_bytes(exact[8..12].try_into().unwrap()), 0);

            let mut too_small = [0u8; SHM_HEADER_LEN + 2];
            assert_eq!(write_shm_frame(42, b"abc", &mut too_small), None);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn exit_code_from_cef(code: i32) -> std::process::ExitCode {
    if code == 0 {
        std::process::ExitCode::SUCCESS
    } else {
        let byte = code as u8;
        std::process::ExitCode::from(if byte == 0 { 1 } else { byte })
    }
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use cef::{api_hash, args::Args, execute_process, library_loader, sys};

    let args = Args::new();

    // cef-dll-sys is built with the sandbox enabled (USE_SANDBOX=ON) by
    // default. Skipping this call makes the GPU and network child processes die
    // immediately with exit_code=5, and then nothing loads and nothing paints.
    let _sandbox = {
        let mut sandbox = cef::sandbox::Sandbox::new();
        sandbox.initialize(args.as_main_args());
        sandbox
    };

    // The helper sits three levels below Frameworks/, hence `helper = true`.
    let _loader = {
        let loader = library_loader::LibraryLoader::new(&std::env::current_exe().unwrap(), true);
        assert!(loader.load(), "failed to load the CEF framework");
        loader
    };

    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let mut app = renderer::OrbitHelperApp::new();
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    drop(app);
    drop(_loader);
    drop(_sandbox);
    exit_code_from_cef(code)
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    use cef::{api_hash, args::Args, execute_process, sys};

    let args = Args::new();
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let mut app = renderer::OrbitHelperApp::new();
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    drop(app);
    exit_code_from_cef(code)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn main() -> std::process::ExitCode {
    eprintln!("this helper is only used by CEF on macOS, Linux, and Windows");
    std::process::ExitCode::SUCCESS
}
