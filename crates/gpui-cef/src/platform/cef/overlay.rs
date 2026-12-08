//! Native macOS CoreAnimation overlay HUD for agent `take_over` mode.
//!
//! Renders a transparent, borderless child `NSWindow` (`NSWindowAbove`) over
//! the active page bounds with pure CoreAnimation sublayers:
//! - pulsing border glow (`CAShapeLayer` + `CABasicAnimation`)
//! - top-center floating intent pill (`CALayer` + `CATextLayer`)
//! - smooth ghost cursor (`CAShapeLayer` animated on `position`)
//! - expanding click ripple (`CAShapeLayer`)
//!
//! All AppKit / CoreAnimation calls stay strictly on the main thread and never
//! register callbacks that re-enter GPUI or CEF.

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::{Cell, RefCell};

    use gpui::{Bounds, Pixels, Window};
    use objc2::{
        msg_send,
        runtime::{AnyClass, AnyObject, Bool},
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::super::objc_util::{
        ns_string_owned, with_disabled_actions, CGColor, CGColorCreateSRGB, CGColorRelease, CGPath,
        CGPathAddEllipseInRect, CGPathAddLineToPoint, CGPathAddRoundedRect, CGPathCloseSubpath,
        CGPathCreateMutable, CGPathMoveToPoint, CGPathRelease,
    };

    const NS_WINDOW_ABOVE: isize = 1;

    #[link(name = "QuartzCore", kind = "framework")]
    extern "C" {}

    /// Converts a top-left viewport coordinate `(x, y)` into bottom-left Cocoa
    /// layer coordinates for a layer of height `height`.
    pub(crate) fn viewport_point_to_cocoa(x: f32, y: f32, height: f64) -> (f64, f64) {
        let cocoa_x = (x as f64).max(0.0);
        let cocoa_y = (height - y as f64).max(0.0);
        (cocoa_x, cocoa_y)
    }

    /// Converts GPUI content-relative `Bounds<Pixels>` (top-left origin) into a
    /// macOS screen-coordinate `NSRect` (bottom-left origin) given the parent
    /// window's screen `content_rect`.
    pub(crate) fn gpui_bounds_to_screen_rect(
        bounds_x: f64,
        bounds_y: f64,
        bounds_w: f64,
        bounds_h: f64,
        content_rect: NSRect,
    ) -> NSRect {
        let width = bounds_w.max(0.0);
        let height = bounds_h.max(0.0);
        let screen_x = content_rect.origin.x + bounds_x;
        let screen_y = content_rect.origin.y + (content_rect.size.height - bounds_y - height);
        NSRect::new(NSPoint::new(screen_x, screen_y), NSSize::new(width, height))
    }

    fn rgb_components(rgb: u32) -> (f64, f64, f64) {
        let r = ((rgb >> 16) & 0xff) as f64 / 255.0;
        let g = ((rgb >> 8) & 0xff) as f64 / 255.0;
        let b = (rgb & 0xff) as f64 / 255.0;
        (r, g, b)
    }

    unsafe fn ns_number_f64(value: f64) -> *mut AnyObject {
        let Some(cls) = AnyClass::get(c"NSNumber") else {
            return std::ptr::null_mut();
        };
        msg_send![cls, numberWithDouble: value]
    }

    unsafe fn create_cg_color(rgb: u32, alpha: f64) -> *mut CGColor {
        let (r, g, b) = rgb_components(rgb);
        CGColorCreateSRGB(r, g, b, alpha)
    }

    unsafe fn create_border_path(width: f64, height: f64) -> *mut CGPath {
        let path = CGPathCreateMutable();
        if width > 4.0 && height > 4.0 {
            let inset = 1.5;
            let rect = NSRect::new(
                NSPoint::new(inset, inset),
                NSSize::new(width - inset * 2.0, height - inset * 2.0),
            );
            CGPathAddRoundedRect(path, std::ptr::null(), rect, 8.0, 8.0);
        }
        path
    }

    unsafe fn create_cursor_path() -> *mut CGPath {
        let path = CGPathCreateMutable();
        // Pointer tip at (0, 18) in layer coordinates (pointing top-left in Cocoa
        // coordinates where +y is up, so tip is at top-left of a 18x18 box).
        CGPathMoveToPoint(path, std::ptr::null(), 0.0, 18.0);
        CGPathAddLineToPoint(path, std::ptr::null(), 0.0, 2.0);
        CGPathAddLineToPoint(path, std::ptr::null(), 4.5, 6.5);
        CGPathAddLineToPoint(path, std::ptr::null(), 9.0, 0.0);
        CGPathAddLineToPoint(path, std::ptr::null(), 11.5, 1.5);
        CGPathAddLineToPoint(path, std::ptr::null(), 7.0, 8.0);
        CGPathAddLineToPoint(path, std::ptr::null(), 13.0, 8.0);
        CGPathCloseSubpath(path);
        path
    }

    unsafe fn create_ripple_path() -> *mut CGPath {
        let path = CGPathCreateMutable();
        CGPathAddEllipseInRect(
            path,
            std::ptr::null(),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(28.0, 28.0)),
        );
        path
    }

    /// Native transparent child `NSWindow` HUD drawn over an agent-controlled
    /// page using CoreAnimation layers.
    pub struct TakeOverOverlay {
        parent_window: *mut AnyObject,
        child_window: *mut AnyObject,
        root_layer: *mut AnyObject,
        border_layer: *mut AnyObject,
        pill_layer: *mut AnyObject,
        intent_text_layer: *mut AnyObject,
        cursor_layer: *mut AnyObject,
        ripple_layer: *mut AnyObject,
        bounds_size: Cell<(f64, f64)>,
        visible: Cell<bool>,
        shielded: Cell<bool>,
        last_intent: RefCell<(String, u32, bool)>,
        detached: bool,
    }

    impl TakeOverOverlay {
        /// Attaches a hidden transparent child `NSWindow` to `window`'s `NSWindow`.
        pub fn attach(window: &Window) -> Option<Self> {
            let ns_view: *mut AnyObject =
                match HasWindowHandle::window_handle(window).ok()?.as_raw() {
                    RawWindowHandle::AppKit(handle) => handle.ns_view.as_ptr().cast(),
                    _ => return None,
                };
            if ns_view.is_null() {
                return None;
            }
            unsafe {
                let parent_window: *mut AnyObject = msg_send![ns_view, window];
                if parent_window.is_null() {
                    return None;
                }
                let ns_window_cls = AnyClass::get(c"NSWindow")?;
                let ns_color_cls = AnyClass::get(c"NSColor")?;
                let ca_layer_cls = AnyClass::get(c"CALayer")?;
                let ca_shape_cls = AnyClass::get(c"CAShapeLayer")?;
                let ca_text_cls = AnyClass::get(c"CATextLayer")?;
                let ca_anim_cls = AnyClass::get(c"CABasicAnimation")?;

                let _: *mut AnyObject = msg_send![parent_window, retain];

                let alloc: *mut AnyObject = msg_send![ns_window_cls, alloc];
                let child_window: *mut AnyObject = msg_send![
                    alloc,
                    initWithContentRect: NSRect::ZERO,
                    styleMask: 0usize,
                    backing: 2usize,
                    defer: Bool::NO
                ];
                if child_window.is_null() {
                    let _: () = msg_send![parent_window, release];
                    return None;
                }

                let clear_color: *mut AnyObject = msg_send![ns_color_cls, clearColor];
                let _: () = msg_send![child_window, setOpaque: Bool::NO];
                let _: () = msg_send![child_window, setBackgroundColor: clear_color];
                let _: () = msg_send![child_window, setHasShadow: Bool::NO];
                let _: () = msg_send![child_window, setReleasedWhenClosed: Bool::NO];
                let _: () = msg_send![child_window, setIgnoresMouseEvents: Bool::YES];

                let content_view: *mut AnyObject = msg_send![child_window, contentView];
                if content_view.is_null() {
                    let _: () = msg_send![child_window, release];
                    let _: () = msg_send![parent_window, release];
                    return None;
                }
                let _: () = msg_send![content_view, setWantsLayer: Bool::YES];
                let mut root_layer: *mut AnyObject = msg_send![content_view, layer];
                if root_layer.is_null() {
                    let created: *mut AnyObject = msg_send![ca_layer_cls, layer];
                    let _: () = msg_send![content_view, setLayer: created];
                    root_layer = created;
                }
                let _: *mut AnyObject = msg_send![root_layer, retain];

                let scale: f64 = msg_send![parent_window, backingScaleFactor];
                let scale = if scale > 0.0 { scale } else { 2.0 };

                // 1. Border glow layer
                let border_layer: *mut AnyObject = msg_send![ca_shape_cls, layer];
                let _: *mut AnyObject = msg_send![border_layer, retain];
                let accent = create_cg_color(0x3B82F6, 0.85);
                let _: () = msg_send![border_layer, setFillColor: std::ptr::null_mut::<CGColor>()];
                let _: () = msg_send![border_layer, setStrokeColor: accent];
                let _: () = msg_send![border_layer, setLineWidth: 2.5f64];
                let pulse_key = ns_string_owned("opacity");
                let pulse: *mut AnyObject =
                    msg_send![ca_anim_cls, animationWithKeyPath: pulse_key.0];
                if !pulse.is_null() {
                    let from_val = ns_number_f64(0.45);
                    let to_val = ns_number_f64(0.95);
                    let _: () = msg_send![pulse, setFromValue: from_val];
                    let _: () = msg_send![pulse, setToValue: to_val];
                    let _: () = msg_send![pulse, setDuration: 1.6f64];
                    let _: () = msg_send![pulse, setAutoreverses: Bool::YES];
                    let _: () = msg_send![pulse, setRepeatCount: f32::INFINITY];
                    let anim_name = ns_string_owned("orbitBorderPulse");
                    let _: () = msg_send![border_layer, addAnimation: pulse, forKey: anim_name.0];
                }
                let _: () = msg_send![root_layer, addSublayer: border_layer];

                // 2. Floating intent pill (top-center)
                let pill_layer: *mut AnyObject = msg_send![ca_layer_cls, layer];
                let _: *mut AnyObject = msg_send![pill_layer, retain];
                let pill_bg = CGColorCreateSRGB(0.08, 0.09, 0.12, 0.86);
                let _: () = msg_send![pill_layer, setBackgroundColor: pill_bg];
                let _: () = msg_send![pill_layer, setCornerRadius: 12.0f64];
                let _: () = msg_send![pill_layer, setBorderWidth: 1.0f64];
                let _: () = msg_send![pill_layer, setBorderColor: accent];
                let _: () = msg_send![pill_layer, setHidden: Bool::YES];
                CGColorRelease(pill_bg);

                let intent_text_layer: *mut AnyObject = msg_send![ca_text_cls, layer];
                let _: *mut AnyObject = msg_send![intent_text_layer, retain];
                let white = CGColorCreateSRGB(1.0, 1.0, 1.0, 0.96);
                let _: () = msg_send![intent_text_layer, setForegroundColor: white];
                let _: () = msg_send![intent_text_layer, setFontSize: 12.0f64];
                let _: () = msg_send![intent_text_layer, setContentsScale: scale];
                let align_center = ns_string_owned("center");
                let trunc_end = ns_string_owned("end");
                if !align_center.0.is_null() {
                    let _: () = msg_send![intent_text_layer, setAlignmentMode: align_center.0];
                }
                if !trunc_end.0.is_null() {
                    let _: () = msg_send![intent_text_layer, setTruncationMode: trunc_end.0];
                }
                let _: () = msg_send![pill_layer, addSublayer: intent_text_layer];
                let _: () = msg_send![root_layer, addSublayer: pill_layer];

                // 3. Ghost cursor layer
                let cursor_layer: *mut AnyObject = msg_send![ca_shape_cls, layer];
                let _: *mut AnyObject = msg_send![cursor_layer, retain];
                let cursor_path = create_cursor_path();
                let _: () = msg_send![cursor_layer, setPath: cursor_path];
                let _: () = msg_send![cursor_layer, setBounds: NSRect::new(NSPoint::ZERO, NSSize::new(14.0, 18.0))];
                let _: () = msg_send![cursor_layer, setAnchorPoint: NSPoint::new(0.0, 1.0)];
                let _: () = msg_send![cursor_layer, setFillColor: accent];
                let _: () = msg_send![cursor_layer, setStrokeColor: white];
                let _: () = msg_send![cursor_layer, setLineWidth: 1.5f64];
                let _: () = msg_send![cursor_layer, setHidden: Bool::YES];
                CGPathRelease(cursor_path);

                // 4. Click ripple layer
                let ripple_layer: *mut AnyObject = msg_send![ca_shape_cls, layer];
                let _: *mut AnyObject = msg_send![ripple_layer, retain];
                let ripple_path = create_ripple_path();
                let _: () = msg_send![ripple_layer, setPath: ripple_path];
                let _: () = msg_send![ripple_layer, setBounds: NSRect::new(NSPoint::ZERO, NSSize::new(28.0, 28.0))];
                let _: () = msg_send![ripple_layer, setAnchorPoint: NSPoint::new(0.5, 0.5)];
                let _: () = msg_send![ripple_layer, setFillColor: std::ptr::null_mut::<CGColor>()];
                let _: () = msg_send![ripple_layer, setStrokeColor: accent];
                let _: () = msg_send![ripple_layer, setLineWidth: 2.0f64];
                let _: () = msg_send![ripple_layer, setOpacity: 0.0f32];
                CGPathRelease(ripple_path);

                let _: () = msg_send![root_layer, addSublayer: ripple_layer];
                let _: () = msg_send![root_layer, addSublayer: cursor_layer];

                CGColorRelease(accent);
                CGColorRelease(white);

                // Start hidden until `set_visible(true)` and `set_bounds(...)` are called.
                let _: () = msg_send![child_window, orderOut: std::ptr::null_mut::<AnyObject>()];

                Some(Self {
                    parent_window,
                    child_window,
                    root_layer,
                    border_layer,
                    pill_layer,
                    intent_text_layer,
                    cursor_layer,
                    ripple_layer,
                    bounds_size: Cell::new((0.0, 0.0)),
                    visible: Cell::new(false),
                    shielded: Cell::new(false),
                    last_intent: RefCell::new((String::new(), 0x3B82F6, false)),
                    detached: false,
                })
            }
        }

        /// Updates the child window's screen frame and layer geometry to match `bounds`.
        pub fn set_bounds(&self, bounds: Bounds<Pixels>, window: &Window) {
            if self.detached {
                return;
            }
            let bx = f32::from(bounds.origin.x) as f64;
            let by = f32::from(bounds.origin.y) as f64;
            let bw = f32::from(bounds.size.width) as f64;
            let bh = f32::from(bounds.size.height) as f64;
            let _ = window;
            unsafe {
                let parent_frame: NSRect = msg_send![self.parent_window, frame];
                let content_rect: NSRect =
                    msg_send![self.parent_window, contentRectForFrameRect: parent_frame];
                let screen_rect = gpui_bounds_to_screen_rect(bx, by, bw, bh, content_rect);
                let current_frame: NSRect = msg_send![self.child_window, frame];
                if current_frame != screen_rect {
                    let _: () =
                        msg_send![self.child_window, setFrame: screen_rect, display: Bool::YES];
                }
                let prev = self.bounds_size.get();
                if (prev.0 - screen_rect.size.width).abs() > 0.5
                    || (prev.1 - screen_rect.size.height).abs() > 0.5
                {
                    self.bounds_size
                        .set((screen_rect.size.width, screen_rect.size.height));
                    with_disabled_actions(|| {
                        let layer_bounds = NSRect::new(NSPoint::ZERO, screen_rect.size);
                        let _: () = msg_send![self.border_layer, setFrame: layer_bounds];
                        let path =
                            create_border_path(screen_rect.size.width, screen_rect.size.height);
                        let _: () = msg_send![self.border_layer, setPath: path];
                        CGPathRelease(path);
                        self.layout_pill(screen_rect.size.width, screen_rect.size.height);
                    });
                }
            }
        }

        unsafe fn layout_pill(&self, width: f64, height: f64) {
            let is_hidden: Bool = msg_send![self.pill_layer, isHidden];
            if is_hidden.as_bool() || width < 120.0 || height < 60.0 {
                return;
            }
            let text_len = self.last_intent.borrow().0.chars().count();
            let pill_w = ((text_len as f64 * 7.2) + 28.0).clamp(110.0, (width - 32.0).max(110.0));
            let pill_h = 26.0;
            let pill_x = ((width - pill_w) * 0.5).max(8.0);
            let pill_y = (height - pill_h - 10.0).max(8.0);
            let pill_frame = NSRect::new(NSPoint::new(pill_x, pill_y), NSSize::new(pill_w, pill_h));
            let _: () = msg_send![self.pill_layer, setFrame: pill_frame];
            let text_frame = NSRect::new(
                NSPoint::new(10.0, 4.0),
                NSSize::new((pill_w - 20.0).max(20.0), 17.0),
            );
            let _: () = msg_send![self.intent_text_layer, setFrame: text_frame];
        }

        /// Shows or hides the overlay child window.
        pub fn set_visible(&self, visible: bool) {
            if self.detached || self.visible.get() == visible {
                return;
            }
            self.visible.set(visible);
            unsafe {
                if visible {
                    let current_parent: *mut AnyObject = msg_send![self.child_window, parentWindow];
                    if current_parent != self.parent_window {
                        let _: () = msg_send![
                            self.parent_window,
                            addChildWindow: self.child_window,
                            ordered: NS_WINDOW_ABOVE
                        ];
                    }
                    let _: () =
                        msg_send![self.child_window, orderFront: std::ptr::null_mut::<AnyObject>()];
                } else {
                    let _: () = msg_send![self.parent_window, removeChildWindow: self.child_window];
                    let _: () =
                        msg_send![self.child_window, orderOut: std::ptr::null_mut::<AnyObject>()];
                }
            }
        }

        /// Controls whether the overlay intercepts mouse events (`shielded == true`)
        /// or passes them through (`shielded == false`).
        pub fn set_input_shield(&self, shielded: bool) {
            if self.detached || self.shielded.get() == shielded {
                return;
            }
            self.shielded.set(shielded);
            unsafe {
                let _: () =
                    msg_send![self.child_window, setIgnoresMouseEvents: Bool::new(!shielded)];
            }
        }

        /// Updates the floating intent pill text, accent color, and paused state.
        pub fn set_intent(&self, text: &str, accent_rgb: u32, paused: bool) {
            if self.detached {
                return;
            }
            let trimmed = text.trim();
            let display = if paused && trimmed.is_empty() {
                "Paused — Waiting for you".to_string()
            } else if paused {
                format!("Paused — {trimmed}")
            } else {
                trimmed.to_string()
            };
            {
                let mut prev = self.last_intent.borrow_mut();
                if prev.0 == display && prev.1 == accent_rgb && prev.2 == paused {
                    return;
                }
                *prev = (display.clone(), accent_rgb, paused);
            }
            unsafe {
                with_disabled_actions(|| {
                    let effective_rgb = if paused { 0xF59E0B } else { accent_rgb };
                    let accent = create_cg_color(effective_rgb, 0.9);
                    let _: () = msg_send![self.border_layer, setStrokeColor: accent];
                    let _: () = msg_send![self.pill_layer, setBorderColor: accent];
                    let _: () = msg_send![self.cursor_layer, setFillColor: accent];
                    let _: () = msg_send![self.ripple_layer, setStrokeColor: accent];
                    CGColorRelease(accent);

                    if paused {
                        let _: () = msg_send![self.cursor_layer, setHidden: Bool::YES];
                    }

                    if display.is_empty() {
                        let _: () = msg_send![self.pill_layer, setHidden: Bool::YES];
                    } else {
                        let ns_text = ns_string_owned(&display);
                        if !ns_text.0.is_null() {
                            let _: () = msg_send![self.intent_text_layer, setString: ns_text.0];
                        }
                        let _: () = msg_send![self.pill_layer, setHidden: Bool::NO];
                        let (w, h) = self.bounds_size.get();
                        self.layout_pill(w, h);
                    }
                });
            }
        }

        /// Smoothly moves the ghost cursor to viewport `(x, y)` and optionally
        /// triggers a click ripple animation.
        pub fn move_cursor(&self, x: f32, y: f32, click: bool) {
            if self.detached {
                return;
            }
            let (_, height) = self.bounds_size.get();
            if height <= 0.0 {
                return;
            }
            let (cx, cy) = viewport_point_to_cocoa(x, y, height);
            let target = NSPoint::new(cx, cy);
            unsafe {
                let was_hidden: Bool = msg_send![self.cursor_layer, isHidden];
                if was_hidden.as_bool() {
                    with_disabled_actions(|| {
                        let _: () = msg_send![self.cursor_layer, setHidden: Bool::NO];
                        let _: () = msg_send![self.cursor_layer, setPosition: target];
                    });
                } else {
                    // Implicit CoreAnimation on `position` glides smoothly.
                    let _: () = msg_send![self.cursor_layer, setPosition: target];
                }

                if click {
                    with_disabled_actions(|| {
                        let _: () = msg_send![self.ripple_layer, setPosition: target];
                        let _: () = msg_send![self.ripple_layer, setOpacity: 0.0f32];
                    });
                    let Some(anim_cls) = AnyClass::get(c"CABasicAnimation") else {
                        return;
                    };
                    let Some(group_cls) = AnyClass::get(c"CAAnimationGroup") else {
                        return;
                    };
                    let scale_key = ns_string_owned("transform.scale");
                    let opacity_key = ns_string_owned("opacity");
                    let scale_anim: *mut AnyObject =
                        msg_send![anim_cls, animationWithKeyPath: scale_key.0];
                    let opacity_anim: *mut AnyObject =
                        msg_send![anim_cls, animationWithKeyPath: opacity_key.0];
                    if !scale_anim.is_null() && !opacity_anim.is_null() {
                        let s0 = ns_number_f64(0.3);
                        let s1 = ns_number_f64(1.8);
                        let o0 = ns_number_f64(0.9);
                        let o1 = ns_number_f64(0.0);
                        let _: () = msg_send![scale_anim, setFromValue: s0];
                        let _: () = msg_send![scale_anim, setToValue: s1];
                        let _: () = msg_send![opacity_anim, setFromValue: o0];
                        let _: () = msg_send![opacity_anim, setToValue: o1];

                        if let Some(arr_cls) = AnyClass::get(c"NSArray") {
                            let ptrs = [scale_anim, opacity_anim];
                            let anims: *mut AnyObject =
                                msg_send![arr_cls, arrayWithObjects: ptrs.as_ptr(), count: 2usize];
                            let group: *mut AnyObject = msg_send![group_cls, animation];
                            if !group.is_null() && !anims.is_null() {
                                let _: () = msg_send![group, setAnimations: anims];
                                let _: () = msg_send![group, setDuration: 0.42f64];
                                let _: () = msg_send![group, setRemovedOnCompletion: Bool::YES];
                                let key = ns_string_owned("orbitClickRipple");
                                let _: () = msg_send![self.ripple_layer, addAnimation: group, forKey: key.0];
                            }
                        }
                    }
                }
            }
        }

        /// Detaches the child `NSWindow` from its parent and releases resources.
        pub fn detach(&mut self) {
            if self.detached {
                return;
            }
            self.detached = true;
            self.visible.set(false);
            unsafe {
                let _: () = msg_send![self.parent_window, removeChildWindow: self.child_window];
                let _: () =
                    msg_send![self.child_window, orderOut: std::ptr::null_mut::<AnyObject>()];
                let _: () = msg_send![self.ripple_layer, removeAllAnimations];
                let _: () = msg_send![self.border_layer, removeAllAnimations];
                let _: () = msg_send![self.cursor_layer, removeAllAnimations];
                let _: () = msg_send![self.ripple_layer, release];
                let _: () = msg_send![self.cursor_layer, release];
                let _: () = msg_send![self.intent_text_layer, release];
                let _: () = msg_send![self.pill_layer, release];
                let _: () = msg_send![self.border_layer, release];
                let _: () = msg_send![self.root_layer, release];
                let _: () = msg_send![self.child_window, release];
                let _: () = msg_send![self.parent_window, release];
            }
        }
    }

    impl Drop for TakeOverOverlay {
        fn drop(&mut self) {
            self.detach();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn viewport_point_converts_top_left_to_cocoa_bottom_left() {
            assert_eq!(viewport_point_to_cocoa(100.0, 0.0, 600.0), (100.0, 600.0));
            assert_eq!(viewport_point_to_cocoa(42.5, 150.0, 600.0), (42.5, 450.0));
            assert_eq!(viewport_point_to_cocoa(-5.0, 700.0, 600.0), (0.0, 0.0));
        }

        #[test]
        fn gpui_bounds_convert_to_screen_rect() {
            let content_rect = NSRect::new(NSPoint::new(100.0, 200.0), NSSize::new(1200.0, 800.0));
            // Full content area
            let full = gpui_bounds_to_screen_rect(0.0, 0.0, 1200.0, 800.0, content_rect);
            assert_eq!(full, content_rect);

            // Page area inset by 240px sidebar on left and 48px toolbar on top
            let page = gpui_bounds_to_screen_rect(240.0, 48.0, 960.0, 752.0, content_rect);
            assert_eq!(
                page,
                NSRect::new(NSPoint::new(340.0, 200.0), NSSize::new(960.0, 752.0))
            );

            // Inset on bottom too
            let inset = gpui_bounds_to_screen_rect(240.0, 48.0, 960.0, 700.0, content_rect);
            assert_eq!(
                inset,
                NSRect::new(NSPoint::new(340.0, 252.0), NSSize::new(960.0, 700.0))
            );
        }

        #[test]
        fn rgb_components_extract_channels() {
            let (r, g, b) = rgb_components(0xFF8000);
            assert!((r - 1.0).abs() < 1e-6);
            assert!((g - 128.0 / 255.0).abs() < 1e-6);
            assert!((b - 0.0).abs() < 1e-6);
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::TakeOverOverlay;

#[cfg(not(target_os = "macos"))]
mod stub {
    use gpui::{Bounds, Pixels, Window};

    /// No-op overlay stub on non-macOS platforms (where OSR rendering is used).
    pub struct TakeOverOverlay {
        _private: (),
    }

    impl TakeOverOverlay {
        pub fn attach(_window: &Window) -> Option<Self> {
            None
        }

        pub fn set_bounds(&self, _bounds: Bounds<Pixels>, _window: &Window) {}

        pub fn set_visible(&self, _visible: bool) {}

        pub fn set_input_shield(&self, _shielded: bool) {}

        pub fn set_intent(&self, _text: &str, _accent_rgb: u32, _paused: bool) {}

        pub fn move_cursor(&self, _x: f32, _y: f32, _click: bool) {}

        pub fn detach(&mut self) {}
    }

    impl Drop for TakeOverOverlay {
        fn drop(&mut self) {}
    }
}

#[cfg(not(target_os = "macos"))]
pub use stub::TakeOverOverlay;
