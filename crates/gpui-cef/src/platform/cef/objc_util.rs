//! Shared Objective-C and CoreGraphics FFI helpers for native views, overlays,
//! and WebKit pages.

use std::ffi::{c_void, CString};

use objc2::{
    msg_send,
    runtime::{AnyClass, AnyObject, Bool},
    Encoding, RefEncode,
};
use objc2_foundation::NSRect;

const NS_UTF8_STRING_ENCODING: usize = 4;

#[repr(C)]
pub(crate) struct CGPath {
    _private: [u8; 0],
}

// SAFETY: matches how Objective-C encodes a `CGPathRef`.
unsafe impl RefEncode for CGPath {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGPath", &[]));
}

#[repr(C)]
pub(crate) struct CGColor {
    _private: [u8; 0],
}

// SAFETY: matches how Objective-C encodes a `CGColorRef`.
unsafe impl RefEncode for CGColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub(crate) fn CGColorCreateSRGB(red: f64, green: f64, blue: f64, alpha: f64) -> *mut CGColor;
    pub(crate) fn CGColorRelease(color: *mut CGColor);
    pub(crate) fn CGPathCreateMutable() -> *mut CGPath;
    pub(crate) fn CGPathAddRect(path: *mut CGPath, transform: *const c_void, rect: NSRect);
    pub(crate) fn CGPathAddRoundedRect(
        path: *mut CGPath,
        transform: *const c_void,
        rect: NSRect,
        corner_width: f64,
        corner_height: f64,
    );
    pub(crate) fn CGPathAddEllipseInRect(path: *mut CGPath, transform: *const c_void, rect: NSRect);
    pub(crate) fn CGPathMoveToPoint(path: *mut CGPath, transform: *const c_void, x: f64, y: f64);
    pub(crate) fn CGPathAddLineToPoint(path: *mut CGPath, transform: *const c_void, x: f64, y: f64);
    pub(crate) fn CGPathCloseSubpath(path: *mut CGPath);
    pub(crate) fn CGPathRelease(path: *mut CGPath);
}

/// RAII wrapper that sends `release` to a retained Objective-C object on drop.
pub(crate) struct OwnedObj(pub(crate) *mut AnyObject);

impl Drop for OwnedObj {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: caller transferred an owning (+1) ObjC reference.
            unsafe {
                let _: () = msg_send![self.0, release];
            }
        }
    }
}

pub(crate) unsafe fn ns_string_owned(s: &str) -> OwnedObj {
    let Some(cls) = AnyClass::get(c"NSString") else {
        return OwnedObj(std::ptr::null_mut());
    };
    let alloc: *mut AnyObject = msg_send![cls, alloc];
    OwnedObj(msg_send![
        alloc,
        initWithBytes: s.as_ptr().cast::<c_void>(),
        length: s.len(),
        encoding: NS_UTF8_STRING_ENCODING
    ])
}

/// An `NSString` of `text`, autoreleased.
pub(crate) fn ns_string_autoreleased(text: &str) -> Option<*mut AnyObject> {
    let text = CString::new(text).ok()?;
    // SAFETY: a plain class message with a C string that outlives the call.
    let string: *mut AnyObject =
        unsafe { msg_send![AnyClass::get(c"NSString")?, stringWithUTF8String: text.as_ptr()] };
    (!string.is_null()).then_some(string)
}

pub(crate) unsafe fn with_disabled_actions(f: impl FnOnce()) {
    let Some(tx_cls) = AnyClass::get(c"CATransaction") else {
        f();
        return;
    };
    let _: () = msg_send![tx_cls, begin];
    let _: () = msg_send![tx_cls, setDisableActions: Bool::YES];
    f();
    let _: () = msg_send![tx_cls, commit];
}
