//! The second opinion before a quit, where Accessibility works: does the app itself list a
//! minimised window? The window server already says so on current macOS; this covers older
//! ones and agrees with it on new ones. Only the window list and each window's minimised
//! flag are asked for. A call can hang on an app that is stuck, so every call has a short
//! timeout and the whole check runs off the main thread (see `close.rs`).

use std::ffi::c_void;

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

fn attribute(element: Element, name: &str) -> Option<Owned> {
    let name = NSString::from_str(name);
    let mut value: *const c_void = std::ptr::null();
    // SAFETY: a valid element, a string object (toll-free bridged with CFString) and room for the result.
    let error = unsafe { AXUIElementCopyAttributeValue(element, Retained::as_ptr(&name), &mut value) };
    (error == 0 && !value.is_null()).then(|| Owned(value))
}

/// How many minimised windows `pid` lists, or `None` when it can't be read: no permission,
/// an app that does not answer, or one that is starting or quitting. Never a guess.
pub fn minimized_windows(pid: i32) -> Option<u32> {
    // SAFETY: plain creation; released by `Owned`.
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    if app.0.is_null() {
        return None;
    }
    // SAFETY: a valid element.
    unsafe { AXUIElementSetMessagingTimeout(app.0, TIMEOUT) };
    let windows = attribute(app.0, "AXWindows")?;
    // SAFETY: the value of AXWindows is a CFArray of elements, which `windows` keeps alive.
    let count = unsafe { CFArrayGetCount(windows.0) };
    let mut found = 0;
    for i in 0..count {
        // SAFETY: in range; the element lives as long as the array.
        let window = unsafe { CFArrayGetValueAtIndex(windows.0, i) };
        // SAFETY: a valid element.
        unsafe { AXUIElementSetMessagingTimeout(window, TIMEOUT) };
        // SAFETY: AXMinimized is a CFBoolean; the value is released by `Owned`.
        if attribute(window, "AXMinimized").is_some_and(|v| unsafe { CFBooleanGetValue(v.0) } != 0) {
            found += 1;
        }
    }
    Some(found)
}
