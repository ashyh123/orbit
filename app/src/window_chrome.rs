//! The window's own macOS controls, beyond what gpui exposes.

#[cfg(target_os = "macos")]
mod imp {
    use gpui::Window;
    use objc2::{msg_send, runtime::AnyObject, runtime::Bool};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    fn ns_view_ptr(window: &Window) -> Option<*mut AnyObject> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        Some(handle.ns_view.as_ptr() as *mut AnyObject)
    }

    fn ns_window_ptr(window: &Window) -> Option<*mut AnyObject> {
        let view = ns_view_ptr(window)?;
        // SAFETY: AppKit messages to gpui's own view on the main thread.
        let ns_window: *mut AnyObject = unsafe { msg_send![&*view, window] };
        (!ns_window.is_null()).then_some(ns_window)
    }

    fn on_next_turn(
        window: &Window,
        cx: &gpui::App,
        now: impl FnOnce(&AnyObject),
        later: impl FnOnce(&AnyObject) + 'static,
    ) {
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        // SAFETY: as in `ns_window_ptr`. The window is retained until the task runs on
        // this thread, and gpui does not free a window when it closes one, so one
        // closed in between only ignores what it is told.
        let Some(ns_window) = (unsafe { objc2::rc::Retained::retain(ns_window) }) else {
            return;
        };
        now(&ns_window);
        cx.foreground_executor()
            .spawn(async move { later(&ns_window) })
            .detach();
    }

    /// Shows or hides the traffic lights. They live in the sidebar's top strip,
    /// so with the sidebar hidden they go too, as in Arc, instead of pushing the
    /// page down to make room for them.
    pub fn set_traffic_lights_hidden(window: &Window, hidden: bool) {
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        // NSWindowCloseButton, NSWindowMiniaturizeButton, NSWindowZoomButton.
        const BUTTONS: [u64; 3] = [0, 1, 2];
        // SAFETY: AppKit messages to gpui's own view and window, on the main
        // thread; nothing here calls back into gpui.
        unsafe {
            let ns_window = &*ns_window;
            for kind in BUTTONS {
                let button: *mut AnyObject = msg_send![ns_window, standardWindowButton: kind];
                if let Some(button) = button.as_ref() {
                    let _: () = msg_send![button, setHidden: Bool::new(hidden)];
                }
            }
        }
    }

    /// Core Graphics' affine transform, for sliding the traffic lights.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGAffineTransform {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }

    // SAFETY: six doubles, as Core Graphics declares it.
    unsafe impl objc2::Encode for CGAffineTransform {
        const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
            "CGAffineTransform",
            &[
                objc2::Encoding::Double,
                objc2::Encoding::Double,
                objc2::Encoding::Double,
                objc2::Encoding::Double,
                objc2::Encoding::Double,
                objc2::Encoding::Double,
            ],
        );
    }

    /// Draws the traffic lights `offset` points to the right of their place
    /// (left, if negative) and `alpha` solid, from 0 to 1: they ride and fade
    /// with the sidebar they sit in. Only how their layers are drawn changes:
    /// AppKit puts the buttons themselves straight back when they are moved.
    pub fn place_traffic_lights(window: &Window, offset: f32, alpha: f32) {
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        // SAFETY: as in `set_traffic_lights_hidden`.
        unsafe {
            let ns_window = &*ns_window;
            let transaction = objc2::runtime::AnyClass::get(c"CATransaction");
            // Layer changes animate by default; these have to follow the sidebar
            // frame by frame.
            if let Some(transaction) = transaction {
                let _: () = msg_send![transaction, begin];
                let _: () = msg_send![transaction, setDisableActions: Bool::YES];
            }
            for kind in [0u64, 1, 2] {
                let button: *mut AnyObject = msg_send![ns_window, standardWindowButton: kind];
                let Some(button) = button.as_ref() else {
                    continue;
                };
                let layer: *mut AnyObject = msg_send![button, layer];
                if let Some(layer) = layer.as_ref() {
                    // On the layer too: a new alpha for the button itself has
                    // AppKit lay the titlebar out again, back at its defaults.
                    let _: () = msg_send![layer, setOpacity: alpha];
                    // Only sideways: AppKit keeps a shift of its own in there.
                    let mut slide: CGAffineTransform = msg_send![layer, affineTransform];
                    slide.tx = offset as f64;
                    let _: () = msg_send![layer, setAffineTransform: slide];
                }
            }
            if let Some(transaction) = transaction {
                let _: () = msg_send![transaction, commit];
            }
        }
    }

    /// Lets the user resize a window opened without a titlebar, which gpui
    /// leaves at a fixed size whatever `is_resizable` says.
    pub fn make_resizable(window: &Window) {
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        const NS_WINDOW_STYLE_MASK_RESIZABLE: u64 = 1 << 3;
        // SAFETY: as in `set_traffic_lights_hidden`.
        unsafe {
            let ns_window = &*ns_window;
            let mask: u64 = msg_send![ns_window, styleMask];
            let _: () = msg_send![ns_window, setStyleMask: mask | NS_WINDOW_STYLE_MASK_RESIZABLE];
        }
    }

    /// Holds a window at one size, so its edges cannot be dragged, or with `None`
    /// lets it go again, down to the smallest a browser window gets. The window
    /// stays a resizable one as far as AppKit is concerned: only its limits move.
    pub fn hold_size(window: &Window, size: Option<(f64, f64)>) {
        use objc2_foundation::NSSize;
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        // The smallest a browser window gets (`window_min_size` in main.rs), and
        // no largest to speak of.
        let (least, most) = match size {
            Some((width, height)) => (NSSize::new(width, height), NSSize::new(width, height)),
            None => (NSSize::new(720., 480.), NSSize::new(100_000., 100_000.)),
        };
        // SAFETY: as in `set_traffic_lights_hidden`.
        unsafe {
            let ns_window = &*ns_window;
            let _: () = msg_send![ns_window, setContentMinSize: least];
            let _: () = msg_send![ns_window, setContentMaxSize: most];
        }
    }

    /// Grows or shrinks a window to `width` by `height` about its middle, kept on
    /// its screen, with AppKit's own animation. It only starts it: the frames
    /// come from the run loop afterwards, so nothing here calls back into gpui.
    pub fn grow_to(window: &Window, width: f64, height: f64) {
        use objc2_foundation::{NSPoint, NSRect, NSSize};
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        // SAFETY: as in `set_traffic_lights_hidden`. The animator proxy only
        // changes the window's frame over time.
        unsafe {
            let ns_window = &*ns_window;
            let frame: NSRect = msg_send![ns_window, frame];
            let screen: *mut AnyObject = msg_send![ns_window, screen];
            let room: NSRect = match screen.as_ref() {
                Some(screen) => msg_send![screen, visibleFrame],
                None => return,
            };
            let (width, height) = (width.min(room.size.width), height.min(room.size.height));
            let within = |middle: f64, size: f64, from: f64, span: f64| {
                (middle - size / 2.).clamp(from, (from + span - size).max(from))
            };
            let x = within(
                frame.origin.x + frame.size.width / 2.,
                width,
                room.origin.x,
                room.size.width,
            );
            let y = within(
                frame.origin.y + frame.size.height / 2.,
                height,
                room.origin.y,
                room.size.height,
            );
            let grown = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
            let animator: *mut AnyObject = msg_send![ns_window, animator];
            if let Some(animator) = animator.as_ref() {
                let _: () = msg_send![animator, setFrame: grown, display: Bool::YES];
            }
        }
    }

    /// Hides a window without taking it off screen, or shows it again with a
    /// short fade, as macOS's own popovers come in. With a shadow either way:
    /// a transparent window has none of its own.
    pub fn set_shown(window: &Window, shown: bool) {
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        // SAFETY: as in `set_traffic_lights_hidden`. The animator proxy only
        // changes the window's alpha over time.
        unsafe {
            let ns_window = &*ns_window;
            let _: () = msg_send![ns_window, setHasShadow: Bool::new(true)];
            let alpha = if shown { 1.0f64 } else { 0.0f64 };
            let animator: *mut AnyObject = match shown {
                true => msg_send![ns_window, animator],
                false => std::ptr::null_mut(),
            };
            match animator.as_ref() {
                Some(animator) => {
                    let _: () = msg_send![animator, setAlphaValue: alpha];
                }
                None => {
                    let _: () = msg_send![ns_window, setAlphaValue: alpha];
                }
            }
            let _: () = msg_send![ns_window, invalidateShadow];
        }
    }

    /// Moves and resizes a popup window to GPUI display-relative `bounds`,
    /// optionally revealing it (`alpha = 1.0`, shadow invalidated) in the same
    /// run-loop turn.
    ///
    /// Runs on the next foreground turn via `on_next_turn` so AppKit's synchronous
    /// `windowDidMove:` / `setFrameSize:` notifications never re-enter GPUI while
    /// `App` is borrowed.
    pub fn set_popup_frame(
        window: &Window,
        bounds: gpui::Bounds<gpui::Pixels>,
        reveal: bool,
        cx: &gpui::App,
    ) {
        use objc2_foundation::{NSPoint, NSRect, NSSize};

        let x = f64::from(f32::from(bounds.origin.x));
        let y = f64::from(f32::from(bounds.origin.y));
        let w = f64::from(f32::from(bounds.size.width));
        let h = f64::from(f32::from(bounds.size.height));

        on_next_turn(
            window,
            cx,
            |_| {},
            move |ns_window| unsafe {
                let mut screen: *mut AnyObject = msg_send![ns_window, screen];
                if screen.is_null() {
                    if let Some(ns_screen_cls) = objc2::runtime::AnyClass::get(c"NSScreen") {
                        screen = msg_send![ns_screen_cls, mainScreen];
                        if screen.is_null() {
                            let screens: *mut AnyObject = msg_send![ns_screen_cls, screens];
                            if !screens.is_null() {
                                let count: usize = msg_send![screens, count];
                                if count > 0 {
                                    screen = msg_send![screens, objectAtIndex: 0usize];
                                }
                            }
                        }
                    }
                }
                let Some(screen) = screen.as_ref() else {
                    return;
                };
                let screen_frame: NSRect = msg_send![screen, frame];
                let appkit_x = screen_frame.origin.x + x;
                let appkit_y = screen_frame.origin.y + screen_frame.size.height - y - h;
                let frame = NSRect::new(NSPoint::new(appkit_x, appkit_y), NSSize::new(w, h));
                let _: () = msg_send![ns_window, setFrame: frame, display: Bool::YES];
                if reveal {
                    let _: () = msg_send![ns_window, setHasShadow: Bool::YES];
                    let _: () = msg_send![ns_window, setAlphaValue: 1.0f64];
                    let _: () = msg_send![ns_window, invalidateShadow];
                }
            },
        );
    }

    /// Where a window is on the screen, as AppKit has it.
    #[derive(Clone, Copy)]
    pub struct ScreenFrame(objc2_foundation::NSRect);

    /// Where `window` is now, for [`lay_over`].
    pub fn screen_frame(window: &Window) -> Option<ScreenFrame> {
        let ns_window = ns_window_ptr(window)?;
        // SAFETY: as in `set_traffic_lights_hidden`.
        unsafe { Some(ScreenFrame(msg_send![&*ns_window, frame])) }
    }

    /// Puts a see-through panel exactly over the browser window it was opened
    /// for, whose frame is `over`, whatever macOS made of the bounds it was
    /// opened with: a fullscreen window's are not where a new window is
    /// ordinarily let be.
    ///
    /// It happens a turn of the run loop later, with the panel unseen until
    /// then: AppKit tells gpui of the move there and then, and gpui cannot hear
    /// it while it is still opening the window.
    pub fn lay_over(panel: &Window, over: Option<ScreenFrame>, cx: &gpui::App) {
        let Some(ScreenFrame(frame)) = over else {
            return;
        };
        on_next_turn(
            panel,
            cx,
            |ns_window| unsafe {
                let _: () = msg_send![ns_window, setAlphaValue: 0.0f64];
                // macOS gives a window a shadow in the shape of what is drawn in it,
                // with a hairline around it. Around a bar that draws a soft shadow
                // of its own, that is a line some way out from the bar.
                let _: () = msg_send![ns_window, setHasShadow: Bool::new(false)];
            },
            move |ns_window| unsafe {
                let _: () = msg_send![ns_window, setFrame: frame, display: Bool::new(true)];
                let _: () = msg_send![ns_window, setAlphaValue: 1.0f64];
            },
        );
    }

    /// The number macOS knows a window by, for [`show_behind`].
    pub fn window_number(window: &Window) -> Option<isize> {
        let ns_window = ns_window_ptr(window)?;
        // SAFETY: as in `set_traffic_lights_hidden`.
        unsafe { Some(msg_send![&*ns_window, windowNumber]) }
    }

    /// Puts a window that was opened unshown on the screen just behind the
    /// window numbered `front`, or behind every window if there is none. It does
    /// not become the one the keyboard goes to, and the app does not come
    /// forward: for a window that something other than the user opened.
    ///
    /// A turn of the run loop later, as in [`lay_over`]: AppKit tells gpui that
    /// the window is showing there and then, and gpui cannot hear it while it is
    /// in the middle of something.
    pub fn show_behind(window: &Window, front: Option<isize>, cx: &gpui::App) {
        /// `NSWindowBelow`.
        const BELOW: isize = -1;
        on_next_turn(
            window,
            cx,
            |_| {},
            move |ns_window| unsafe {
                let was_showing: Bool = msg_send![ns_window, isVisible];
                let _: () = msg_send![
                    ns_window,
                    orderWindow: BELOW,
                    relativeTo: front.unwrap_or(0)
                ];
                let number: isize = msg_send![ns_window, windowNumber];
                log::debug!(
                    target: "input",
                    "window {number} shown behind {front:?}; it was showing already: {}",
                    was_showing.as_bool()
                );
            },
        );
    }

    /// Brings a window in front of the others without it taking the keyboard
    /// and without bringing the app forward: for a question in a window that
    /// something other than the person opened, which a stray key press should
    /// not answer. A turn of the run loop later, as [`show_behind`] is.
    pub fn show_in_front_quietly(window: &Window, cx: &gpui::App) {
        /// `NSWindowAbove`.
        const ABOVE: isize = 1;
        on_next_turn(
            window,
            cx,
            |_| {},
            move |ns_window| unsafe {
                // SAFETY: as above. Ordering a window changes neither the key
                // window nor the active app.
                let _: () = msg_send![ns_window, orderWindow: ABOVE, relativeTo: 0isize];
            },
        );
    }

    /// Puts a panel window above everything, where a pop-up starts out, or
    /// brings it down among ordinary windows. A file picker opens among those:
    /// a panel left above them covers it.
    pub fn float_over_everything(window: &Window, over: bool) {
        let Some(ns_window) = ns_window_ptr(window) else {
            return;
        };
        /// `NSNormalWindowLevel` and `NSPopUpMenuWindowLevel`.
        const LEVELS: (isize, isize) = (0, 101);
        // SAFETY: as in `set_traffic_lights_hidden`.
        unsafe {
            let ns_window = &*ns_window;
            let level = if over { LEVELS.1 } else { LEVELS.0 };
            let _: () = msg_send![ns_window, setLevel: level];
            if over {
                let _: () =
                    msg_send![ns_window, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()];
            }
        }
    }

    /// Sends macOS what has been done to windows so far, now, where it would
    /// otherwise go at the end of the run loop's turn. A window just opened is
    /// not on its way to the screen until this has gone, and a start has work to
    /// do on this thread before the turn ends.
    pub fn tell_the_screen_now() {
        // SAFETY: a class method with no arguments, called on the main thread,
        // where AppKit's own commit would run.
        unsafe {
            let _: () = msg_send![objc2::class!(CATransaction), flush];
        }
    }

    const GROUND_COVER_IDENTIFIER: &str = "orbit.window.ground.cover";

    /// Covers a window with a plain color, or takes the cover away again.
    ///
    /// A window is on the screen before anything has been drawn in it, and bare,
    /// a blurred one is light glass. The cover is a view of its own on top of
    /// everything else in the window, which shows without a frame having been
    /// drawn. `color` is 0xRRGGBB.
    pub fn set_ground(window: &Window, color: Option<u32>) {
        use objc2_foundation::{NSRect, NSString};

        /// `NSViewWidthSizable | NSViewHeightSizable`.
        const FILLS_ITS_PARENT: usize = 2 | 16;

        #[repr(C)]
        struct CGColor {
            _private: [u8; 0],
        }

        // SAFETY: matches how Objective-C encodes a `CGColorRef` (`^{CGColor=}`).
        unsafe impl objc2::RefEncode for CGColor {
            const ENCODING_REF: objc2::Encoding =
                objc2::Encoding::Pointer(&objc2::Encoding::Struct("CGColor", &[]));
        }

        let Some(view) = ns_view_ptr(window) else {
            return;
        };
        let cover_id = NSString::from_str(GROUND_COVER_IDENTIFIER);
        // SAFETY: as in `set_traffic_lights_hidden`. Existing cover subviews are
        // discovered live via `[view subviews]` rather than cached raw pointers.
        unsafe {
            let view = &*view;
            let subviews: *mut AnyObject = msg_send![view, subviews];
            let mut existing = Vec::new();
            if !subviews.is_null() {
                let count: usize = msg_send![subviews, count];
                for i in 0..count {
                    let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                    if subview.is_null() {
                        continue;
                    }
                    let ident: *mut AnyObject = msg_send![&*subview, identifier];
                    if !ident.is_null() {
                        let is_match: Bool = msg_send![&*ident, isEqualToString: &*cover_id];
                        if is_match.as_bool() {
                            existing.push(subview);
                        }
                    }
                }
            }
            for subview in existing {
                let _: () = msg_send![&*subview, removeFromSuperview];
            }
            let Some(color) = color else {
                return;
            };
            let part = |shift: u32| f64::from((color >> shift) & 0xff) / 255.;
            let ns_color: *mut AnyObject = msg_send![
                objc2::class!(NSColor),
                colorWithSRGBRed: part(16),
                green: part(8),
                blue: part(0),
                alpha: 1.0f64
            ];
            let cg_color: *const CGColor = msg_send![ns_color, CGColor];
            let bounds: NSRect = msg_send![view, bounds];
            let cover: *mut AnyObject = msg_send![objc2::class!(NSView), alloc];
            let cover: *mut AnyObject = msg_send![cover, initWithFrame: bounds];
            if cover.is_null() {
                return;
            }
            let _: () = msg_send![&*cover, setIdentifier: &*cover_id];
            let _: () = msg_send![&*cover, setWantsLayer: Bool::new(true)];
            let layer: *mut AnyObject = msg_send![&*cover, layer];
            if !layer.is_null() {
                let _: () = msg_send![&*layer, setBackgroundColor: cg_color];
            }
            let _: () = msg_send![&*cover, setAutoresizingMask: FILLS_ITS_PARENT];
            let _: () = msg_send![view, addSubview: cover];
            // The view it is in holds it now.
            let _: () = msg_send![cover, release];
        }
    }

    /// Retained handle to a parent `NSWindow` for asynchronous floating-island
    /// synchronization across run-loop turns.
    #[allow(dead_code)]
    pub struct ParentWindowRef(objc2::rc::Retained<AnyObject>);

    impl Clone for ParentWindowRef {
        fn clone(&self) -> Self {
            Self(self.0.clone())
        }
    }

    /// Captures a retained reference to `window`'s underlying `NSWindow`.
    #[allow(dead_code)]
    pub fn capture_parent_window(window: &Window) -> Option<ParentWindowRef> {
        let ns_window = ns_window_ptr(window)?;
        // SAFETY: `ns_window_ptr` returns a valid `NSWindow` pointer for `window` on the main thread.
        let retained = unsafe { objc2::rc::Retained::retain(ns_window) }?;
        Some(ParentWindowRef(retained))
    }

    #[allow(dead_code)]
    const ISLAND_BACKDROP_IDENTIFIER: &str = "orbit.liquid_glass_backdrop";

    /// Configures `island` as a transparent, non-movable floating Liquid Glass
    /// window (macOS 26+ `NSGlassEffectView` with `NSVisualEffectView` fallback on
    /// macOS 13-15). Safe to call repeatedly; reuses any existing backdrop subview.
    #[allow(dead_code)]
    pub fn configure_liquid_glass_island(island: &Window, corner_radius: f64, dark: bool) {
        use objc2_foundation::{NSRect, NSString};

        /// `NSViewWidthSizable | NSViewHeightSizable`.
        const FILLS_ITS_PARENT: usize = 2 | 16;
        /// `NSWindowBelow`.
        const BELOW: isize = -1;

        let Some(ns_window) = ns_window_ptr(island) else {
            return;
        };

        // SAFETY: AppKit messages to gpui's own window/view on the main thread.
        unsafe {
            let ns_window = &*ns_window;
            let clear_color: *mut AnyObject = msg_send![objc2::class!(NSColor), clearColor];
            let _: () = msg_send![ns_window, setOpaque: Bool::NO];
            let _: () = msg_send![ns_window, setBackgroundColor: clear_color];
            let _: () = msg_send![ns_window, setHasShadow: Bool::YES];
            let _: () = msg_send![ns_window, setMovable: Bool::NO];
            let _: () = msg_send![ns_window, setIgnoresMouseEvents: Bool::NO];

            let content_view: *mut AnyObject = msg_send![ns_window, contentView];
            let Some(content_view) = content_view.as_ref() else {
                return;
            };

            let continuous_curve = NSString::from_str("continuous");
            let _: () = msg_send![content_view, setWantsLayer: Bool::YES];
            let content_layer: *mut AnyObject = msg_send![content_view, layer];
            if let Some(layer) = content_layer.as_ref() {
                let _: () = msg_send![layer, setCornerRadius: corner_radius];
                let _: () = msg_send![layer, setMasksToBounds: Bool::YES];
                let _: () = msg_send![layer, setCornerCurve: &*continuous_curve];
            }

            let backdrop_id = NSString::from_str(ISLAND_BACKDROP_IDENTIFIER);
            let glass_cls = objc2::runtime::AnyClass::get(c"NSGlassEffectView");
            let target_cls = glass_cls.unwrap_or_else(|| objc2::class!(NSVisualEffectView));

            // Reuse an existing tagged backdrop subview if present.
            let subviews: *mut AnyObject = msg_send![content_view, subviews];
            let mut existing: *mut AnyObject = std::ptr::null_mut();
            if !subviews.is_null() {
                let count: usize = msg_send![subviews, count];
                for i in 0..count {
                    let subview: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                    if subview.is_null() {
                        continue;
                    }
                    let ident: *mut AnyObject = msg_send![&*subview, identifier];
                    if !ident.is_null() {
                        let is_match: Bool = msg_send![&*ident, isEqualToString: &*backdrop_id];
                        if is_match.as_bool() {
                            let is_kind: Bool = msg_send![&*subview, isKindOfClass: target_cls];
                            if is_kind.as_bool() {
                                existing = subview;
                            } else {
                                let _: () = msg_send![&*subview, removeFromSuperview];
                            }
                            break;
                        }
                    }
                }
            }

            let bounds: NSRect = msg_send![content_view, bounds];
            let (backdrop, newly_created) = if !existing.is_null() {
                let _: () = msg_send![&*existing, setFrame: bounds];
                (existing, false)
            } else {
                let alloced: *mut AnyObject = msg_send![target_cls, alloc];
                let view: *mut AnyObject = msg_send![alloced, initWithFrame: bounds];
                if view.is_null() {
                    return;
                }
                let _: () = msg_send![&*view, setIdentifier: &*backdrop_id];
                (view, true)
            };

            let _: () = msg_send![&*backdrop, setAutoresizingMask: FILLS_ITS_PARENT];

            if glass_cls.is_some() {
                let has_corner_radius: Bool =
                    msg_send![&*backdrop, respondsToSelector: objc2::sel!(setCornerRadius:)];
                if has_corner_radius.as_bool() {
                    let _: () = msg_send![&*backdrop, setCornerRadius: corner_radius];
                }
                let appearance_name = if dark {
                    NSString::from_str("NSAppearanceNameVibrantDark")
                } else {
                    NSString::from_str("NSAppearanceNameVibrantLight")
                };
                if let Some(ns_appearance_cls) = objc2::runtime::AnyClass::get(c"NSAppearance") {
                    let appearance: *mut AnyObject =
                        msg_send![ns_appearance_cls, appearanceNamed: &*appearance_name];
                    if !appearance.is_null() {
                        let _: () = msg_send![&*backdrop, setAppearance: appearance];
                    }
                }
            } else {
                // NSVisualEffectBlendingModeBehindWindow = 0, NSVisualEffectStateActive = 1
                // NSVisualEffectMaterialHUDWindow = 13, NSVisualEffectMaterialPopover = 6
                let _: () = msg_send![&*backdrop, setBlendingMode: 0isize];
                let _: () = msg_send![&*backdrop, setState: 1isize];
                let material: isize = if dark { 13 } else { 6 };
                let _: () = msg_send![&*backdrop, setMaterial: material];
                let _: () = msg_send![&*backdrop, setWantsLayer: Bool::YES];
                let layer: *mut AnyObject = msg_send![&*backdrop, layer];
                if let Some(layer) = layer.as_ref() {
                    let _: () = msg_send![layer, setCornerRadius: corner_radius];
                    let _: () = msg_send![layer, setMasksToBounds: Bool::YES];
                    let _: () = msg_send![layer, setCornerCurve: &*continuous_curve];
                }
            }

            if newly_created {
                let subviews: *mut AnyObject = msg_send![content_view, subviews];
                let count: usize = if subviews.is_null() {
                    0
                } else {
                    msg_send![subviews, count]
                };
                if count > 0 {
                    let first: *mut AnyObject = msg_send![subviews, objectAtIndex: 0usize];
                    let _: () = msg_send![
                        content_view,
                        addSubview: backdrop,
                        positioned: BELOW,
                        relativeTo: first
                    ];
                } else {
                    let _: () = msg_send![content_view, addSubview: backdrop];
                }
                let _: () = msg_send![backdrop, release];
            }
        }
    }

    /// Synchronizes `island`'s screen frame and child-window attachment with
    /// `parent` on the next foreground run-loop turn.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub fn sync_floating_island(
        island: &Window,
        parent: &ParentWindowRef,
        page_area: gpui::Bounds<gpui::Pixels>,
        pill_width: f64,
        pill_height: f64,
        top_offset: f64,
        visible: bool,
        cx: &gpui::App,
    ) {
        use objc2_foundation::{NSPoint, NSRect, NSSize};

        let page_rect = (
            f64::from(f32::from(page_area.origin.x)),
            f64::from(f32::from(page_area.origin.y)),
            f64::from(f32::from(page_area.size.width)),
            f64::from(f32::from(page_area.size.height)),
        );
        let parent = parent.clone();

        on_next_turn(
            island,
            cx,
            |_| {},
            move |ns_island| unsafe {
                let parent_win = &*parent.0;
                let parent_frame: NSRect = msg_send![parent_win, frame];
                let content_rect: NSRect =
                    msg_send![parent_win, contentRectForFrameRect: parent_frame];
                let (x, y, w, h) = super::island_screen_rect(
                    (
                        content_rect.origin.x,
                        content_rect.origin.y,
                        content_rect.size.width,
                        content_rect.size.height,
                    ),
                    page_rect,
                    pill_width,
                    pill_height,
                    top_offset,
                );
                let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
                let _: () = msg_send![ns_island, setFrame: frame, display: Bool::YES];
                let _: () = msg_send![ns_island, invalidateShadow];

                let parent_ptr = parent_win as *const AnyObject as *mut AnyObject;
                let current_parent: *mut AnyObject = msg_send![ns_island, parentWindow];
                if visible {
                    if current_parent != parent_ptr {
                        /// `NSWindowAbove`.
                        const ABOVE: isize = 1;
                        let _: () =
                            msg_send![parent_win, addChildWindow: ns_island, ordered: ABOVE];
                    }
                    let _: () = msg_send![ns_island, orderFront: std::ptr::null_mut::<AnyObject>()];
                } else {
                    if current_parent == parent_ptr {
                        let _: () = msg_send![parent_win, removeChildWindow: ns_island];
                    }
                    let _: () = msg_send![ns_island, orderOut: std::ptr::null_mut::<AnyObject>()];
                }
            },
        );
    }

    /// Immediately detaches `island` from `parent` and orders it out.
    #[allow(dead_code)]
    pub fn detach_floating_island(island: &Window, parent: &ParentWindowRef) {
        let Some(ns_island) = ns_window_ptr(island) else {
            return;
        };
        // SAFETY: AppKit messages on the main thread; `parent.0` is a retained `NSWindow`.
        unsafe {
            let ns_island = &*ns_island;
            let parent_win = &*parent.0;
            let parent_ptr = parent_win as *const AnyObject as *mut AnyObject;
            let current_parent: *mut AnyObject = msg_send![ns_island, parentWindow];
            if current_parent == parent_ptr {
                let _: () = msg_send![parent_win, removeChildWindow: ns_island];
            }
            let _: () = msg_send![ns_island, orderOut: std::ptr::null_mut::<AnyObject>()];
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use gpui::Window;

    #[derive(Clone, Copy)]
    pub struct ScreenFrame;

    pub fn set_traffic_lights_hidden(_window: &Window, _hidden: bool) {}
    pub fn place_traffic_lights(_window: &Window, _offset: f32, _alpha: f32) {}
    pub fn make_resizable(_window: &Window) {}
    pub fn hold_size(_window: &Window, _size: Option<(f64, f64)>) {}
    pub fn grow_to(_window: &Window, _width: f64, _height: f64) {}
    pub fn set_shown(_window: &Window, _shown: bool) {}
    pub fn set_popup_frame(
        _window: &Window,
        _bounds: gpui::Bounds<gpui::Pixels>,
        _reveal: bool,
        _cx: &gpui::App,
    ) {
    }
    pub fn screen_frame(_window: &Window) -> Option<ScreenFrame> {
        None
    }
    pub fn lay_over(_panel: &Window, _over: Option<ScreenFrame>, _cx: &gpui::App) {}
    pub fn window_number(window: &Window) -> Option<isize> {
        Some(
            window
                .window_handle()
                .window_id()
                .as_u64()
                .saturating_add(1) as isize,
        )
    }
    pub fn show_behind(_window: &Window, _front: Option<isize>, _cx: &gpui::App) {}
    pub fn show_in_front_quietly(_window: &Window, _cx: &gpui::App) {}
    pub fn float_over_everything(_window: &Window, _over: bool) {}
    pub fn tell_the_screen_now() {}
    pub fn set_ground(_window: &Window, _color: Option<u32>) {}

    /// No floating island off macOS: the agent's status stays in the window.
    #[derive(Clone)]
    pub struct ParentWindowRef;

    pub fn capture_parent_window(_window: &Window) -> Option<ParentWindowRef> {
        None
    }
    pub fn configure_liquid_glass_island(_island: &Window, _corner_radius: f64, _dark: bool) {}
    #[allow(clippy::too_many_arguments)]
    pub fn sync_floating_island(
        _island: &Window,
        _parent: &ParentWindowRef,
        _page_area: gpui::Bounds<gpui::Pixels>,
        _pill_width: f64,
        _pill_height: f64,
        _top_offset: f64,
        _visible: bool,
        _cx: &gpui::App,
    ) {
    }
    pub fn detach_floating_island(_island: &Window, _parent: &ParentWindowRef) {}
}

pub use imp::*;

/// Computes the AppKit bottom-left screen rect `(x, y, width, height)` for a
/// floating pill centered horizontally inside `page_area` (with an 8pt side
/// margin) and placed `top_offset` below `page_area.y`.
#[allow(dead_code)]
pub(crate) fn island_screen_rect(
    content_rect: (f64, f64, f64, f64),
    page_area: (f64, f64, f64, f64),
    pill_width: f64,
    pill_height: f64,
    top_offset: f64,
) -> (f64, f64, f64, f64) {
    const SIDE_MARGIN: f64 = 8.0;
    let (content_x, content_y, _content_w, content_h) = content_rect;
    let (page_x, page_y, page_w, _page_h) = page_area;

    let max_width = (page_w - SIDE_MARGIN * 2.0).max(0.0);
    let width = pill_width.max(0.0).min(max_width);
    let height = pill_height.max(0.0);

    let centered_x = page_x + (page_w - width) / 2.0;
    let min_x = page_x + SIDE_MARGIN;
    let max_x = (page_x + page_w - SIDE_MARGIN - width).max(min_x);
    let local_x = centered_x.clamp(min_x, max_x);

    let screen_x = content_x + local_x;
    let screen_y = content_y + content_h - (page_y + top_offset + height);
    (screen_x, screen_y, width, height)
}

#[cfg(test)]
mod tests {
    use super::island_screen_rect;

    #[test]
    fn island_screen_rect_centers_horizontally_in_page_area() {
        let content = (100.0, 200.0, 1200.0, 800.0);
        let page = (200.0, 0.0, 1000.0, 800.0);
        let (x, y, w, h) = island_screen_rect(content, page, 400.0, 44.0, 12.0);
        // page center: 200 + (1000 - 400) / 2 = 500; screen x = 100 + 500 = 600
        assert_eq!(x, 600.0);
        // AppKit y: 200 + 800 - (0 + 12 + 44) = 944
        assert_eq!(y, 944.0);
        assert_eq!(w, 400.0);
        assert_eq!(h, 44.0);
    }

    #[test]
    fn island_screen_rect_inverts_cocoa_y_with_nonzero_page_origin() {
        let content = (0.0, 50.0, 1000.0, 700.0);
        let page = (0.0, 38.0, 1000.0, 662.0);
        let (x, y, w, h) = island_screen_rect(content, page, 300.0, 40.0, 10.0);
        assert_eq!(x, 350.0);
        // AppKit y: 50 + 700 - (38 + 10 + 40) = 662
        assert_eq!(y, 662.0);
        assert_eq!(w, 300.0);
        assert_eq!(h, 40.0);
    }

    #[test]
    fn island_screen_rect_clamps_width_on_narrow_viewport() {
        let content = (100.0, 100.0, 500.0, 600.0);
        let page = (150.0, 0.0, 350.0, 600.0);
        let (x, y, w, h) = island_screen_rect(content, page, 500.0, 44.0, 8.0);
        // Max width is 350 - 16 = 334, placed at page_x + 8 = 158 -> screen_x = 258
        assert_eq!(x, 258.0);
        assert_eq!(y, 648.0);
        assert_eq!(w, 334.0);
        assert_eq!(h, 44.0);
    }

    #[test]
    fn island_screen_rect_handles_ultra_narrow_viewport_without_panicking() {
        let content = (0.0, 0.0, 200.0, 400.0);
        let page = (20.0, 10.0, 10.0, 390.0);
        let (x, y, w, h) = island_screen_rect(content, page, 200.0, 40.0, 10.0);
        assert_eq!(x, 28.0);
        assert_eq!(y, 340.0);
        assert_eq!(w, 0.0);
        assert_eq!(h, 40.0);
    }
}
