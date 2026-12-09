//! Asking other apps, through the Accessibility interface, which windows they have. This
//! is what tells a closed window from a minimised or hidden one without guessing, and what
//! the window server's own list cannot do. It needs the Accessibility permission, and a
//! call can hang on an app that is stuck, so every call has a short timeout and the whole
//! check runs off the main thread (see `close.rs`).

use std::ffi::c_void;

use blankr_core::apps::{Ax, AxWindow};
use objc2::rc::Retained;
use objc2_foundation::NSString;

type Element = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> Element;
    fn AXUIElementSetMessagingTimeout(element: Element, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(element: Element, attribute: *const NSString, value: *mut *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> Element;
    fn CFBooleanGetValue(boolean: *const c_void) -> u8;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXValueGetValue(value: *const c_void, kind: u32, out: *mut c_void) -> u8;
}

/// `kAXValueTypeCGSize`.
const SIZE_VALUE: u32 = 2;

/// A short answer time: an app that does not reply in this long is left alone this time.
const TIMEOUT: f32 = 0.25;

/// An owned Core Foundation object, released at the end.
struct Owned(*const c_void);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a "Create" or "Copy" call, so this is its one owner.
        unsafe { CFRelease(self.0) };
    }
}

/// The attribute's value, or the error code the system gave.
fn attribute(element: Element, name: &str) -> Result<Owned, i32> {
    let name = NSString::from_str(name);
    let mut value: *const c_void = std::ptr::null();
    // SAFETY: a valid element, a string object (toll-free bridged with CFString) and room for the result.
    let error = unsafe { AXUIElementCopyAttributeValue(element, Retained::as_ptr(&name), &mut value) };
    if error == 0 && !value.is_null() { Ok(Owned(value)) } else { Err(error) }
}

fn text(element: Element, name: &str) -> Option<String> {
    let value = attribute(element, name).ok()?;
    // SAFETY: a CFString is an NSString; this adds its own reference and `value` keeps its one.
    let string = unsafe { Retained::<NSString>::retain(value.0 as *mut NSString) }?;
    Some(string.to_string())
}

fn flag(element: Element, name: &str) -> bool {
    // SAFETY: AXMinimized is a CFBoolean; the value is released by `Owned`.
    attribute(element, name).is_ok_and(|v| unsafe { CFBooleanGetValue(v.0) } != 0)
}

fn size(element: Element) -> Option<(f64, f64)> {
    let value = attribute(element, "AXSize").ok()?;
    let mut out = [0f64; 2];
    // SAFETY: AXSize is an AXValue holding a CGSize, which is two doubles.
    let ok = unsafe { AXValueGetValue(value.0, SIZE_VALUE, out.as_mut_ptr().cast()) } != 0;
    ok.then_some((out[0], out[1]))
}

/// What `pid` says about its windows, or `None` when it can't be read: no permission, an
/// app that does not answer, or one that is starting or quitting. Never a guess.
pub fn read(pid: i32) -> Option<Ax> {
    // SAFETY: plain creation; released by `Owned`.
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    if app.0.is_null() {
        return None;
    }
    // SAFETY: a valid element.
    unsafe { AXUIElementSetMessagingTimeout(app.0, TIMEOUT) };
    let windows = attribute(app.0, "AXWindows").ok()?;
    // SAFETY: the value of AXWindows is a CFArray of elements, which `windows` keeps alive.
    let count = unsafe { CFArrayGetCount(windows.0) };
    let mut found = Vec::new();
    for i in 0..count {
        // SAFETY: in range; the element lives as long as the array.
        let window = unsafe { CFArrayGetValueAtIndex(windows.0, i) };
        // SAFETY: a valid element.
        unsafe { AXUIElementSetMessagingTimeout(window, TIMEOUT) };
        found.push(AxWindow {
            subrole: text(window, "AXSubrole").unwrap_or_default(),
            minimized: flag(window, "AXMinimized"),
            size: size(window),
        });
    }
    // An app with an item in the menu bar has this; others answer "no such attribute".
    let status_item = attribute(app.0, "AXExtrasMenuBar").is_ok();
    Some(Ax { windows: found, status_item })
}
