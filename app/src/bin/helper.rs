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

#[cfg(target_os = "macos")]
mod renderer {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use cef::{rc::Rc as _, *};

    /// Everything run in a page, in order. Each file is one function
    /// expression's worth of script that keeps its names to itself.
    const PAGE_SCRIPT: &str = concat!(
        include_str!("../page_scripts/first_paint.js"),
        include_str!("../page_scripts/notifications.js"),
        include_str!("../page_scripts/audio.js"),
        include_str!("../page_scripts/display_capture.js"),
        include_str!("../page_scripts/web_store.js"),
    );

    /// Private tamper-proof agent fast-path factory evaluated in each web frame
    /// before any page script runs. Never attaches globals to `window`.
    const AGENT_RENDERER_FACTORY: &str = include_str!("../page_scripts/agent_renderer.js");

    const MSG_AGENT_REQ: &str = "orbit.agent.req";
    const MSG_AGENT_RES: &str = "orbit.agent.res";
    const MSG_AGENT_DIRTY: &str = "orbit.agent.dirty";

    thread_local! {
        static FRAMES: RefCell<HashMap<String, (V8Context, V8Value)>> = RefCell::new(HashMap::new());
    }

    /// Whether a frame showing `url` is a web page. Extension pages and
    /// Chromium's own have their own APIs and nothing to gain.
    pub(super) fn is_web_page(url: &str) -> bool {
        url.starts_with("http://") || url.starts_with("https://") || url == "about:blank"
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
                _arguments: Option<&[Option<V8Value>]>,
                _retval: Option<&mut Option<V8Value>>,
                _exception: Option<&mut CefString>,
            ) -> ::std::os::raw::c_int {
                if self.frame.is_valid() != 0 {
                    if let Some(mut msg) = process_message_create(Some(&MSG_AGENT_DIRTY.into())) {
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

    wrap_render_process_handler! {
        pub(super) struct OrbitRenderProcessHandler;

        impl RenderProcessHandler {
            fn on_context_created(
                &self,
                _browser: Option<&mut Browser>,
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
                    Some(&PAGE_SCRIPT.into()),
                    None,
                    1,
                    Some(&mut value),
                    Some(&mut exception),
                );

                let mut factory_val = None;
                let mut factory_exc = None;
                context.eval(
                    Some(&AGENT_RENDERER_FACTORY.into()),
                    None,
                    1,
                    Some(&mut factory_val),
                    Some(&mut factory_exc),
                );

                if let Some(factory) = factory_val {
                    if factory.is_function() != 0 && context.enter() != 0 {
                        let mut handler = DirtyNotifyHandler::new(frame.clone());
                        let notify_fn = v8_value_create_function(
                            Some(&"notifyDirty".into()),
                            Some(&mut handler),
                        );
                        let handle = factory.execute_function(None, Some(&[notify_fn]));
                        context.exit();

                        if let Some(handle_fn) = handle {
                            if handle_fn.is_function() != 0 {
                                let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
                                FRAMES.with(|frames| {
                                    frames
                                        .borrow_mut()
                                        .insert(frame_id, (context.clone(), handle_fn));
                                });
                            }
                        }
                    }
                }
            }

            fn on_context_released(
                &self,
                _browser: Option<&mut Browser>,
                frame: Option<&mut Frame>,
                _context: Option<&mut V8Context>,
            ) {
                let Some(frame) = frame else {
                    return;
                };
                let frame_id = CefStringUtf16::from(&frame.identifier()).to_string();
                FRAMES.with(|frames| {
                    frames.borrow_mut().remove(&frame_id);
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
                let entry = FRAMES.with(|frames| frames.borrow().get(&frame_id).cloned());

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

#[cfg(target_os = "macos")]
fn main() {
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
    execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this helper is only used by CEF on macOS");
}
