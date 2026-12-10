//! What the window server says about each app's windows, for Quit Apps on Close. The list,
//! owners, sizes and "on screen" are public and need no permission (only titles would, and
//! they are not read). Whether an off-screen window is on another desktop, minimised, hidden
//! with its app or merely closed and kept comes from window server functions that are not in
//! the public headers; they are looked up by name, need no permission either, and a missing
//! one only makes the watcher more careful (`Held::unsure`).
//!
//! Measured on macOS 27.2 with test apps:
//! * another desktop: not on screen, still "ordered in";
//! * closed (`close`): on no desktop;
//! * ordered out (`orderOut`, Qt's `hide`): not ordered in, still assigned to the desktop in
//!   view, neither tag below;
//! * minimised: not ordered in, tag bit 60;
//! * hidden with its app (⌘H): not ordered in, tag bit 39.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};

use blankr_core::apps::{Held, ServerWindow, inside};
use blankr_ui::mac::ns;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFArray;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSProcessInfo, NSString};

use super::read::{Running, path_of};

const MINIMIZED: u64 = 1 << 60;
const HIDDEN_WITH_APP: u64 = 1 << 39;
/// The tags above have been checked from this macOS version on. On older ones they are not
/// trusted, and Accessibility (or caution) settles those windows.
const TAGS_FROM: isize = 26;

type Connection = unsafe extern "C" fn() -> i32;
type OrderedIn = unsafe extern "C" fn(i32, u32, *mut u8) -> i32;
type Spaces = unsafe extern "C" fn(i32, i32, *const c_void) -> *const c_void;
type Query = unsafe extern "C" fn(i32, *const c_void, u32) -> *const c_void;
type Results = unsafe extern "C" fn(*const c_void) -> *const c_void;
type Advance = unsafe extern "C" fn(*const c_void) -> bool;
type WindowId = unsafe extern "C" fn(*const c_void) -> u32;
type Tags = unsafe extern "C" fn(*const c_void) -> u64;
type Responsible = unsafe extern "C" fn(i32) -> i32;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

/// A function found by name, or `None` on a macOS without it.
///
/// # Safety
/// `T` must be the function pointer type that matches the symbol.
unsafe fn symbol<T: Copy>(name: &CStr) -> Option<T> {
    // SAFETY: looks up one symbol by name.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    // SAFETY: a function pointer and a data pointer have the same size here, and the caller
    // promises the type.
    (!found.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&found) })
}

struct Server {
    connection: i32,
    ordered_in: Option<OrderedIn>,
    spaces: Option<Spaces>,
    tags: Option<(Query, Results, Advance, WindowId, Tags)>,
}

impl Server {
    fn open() -> Server {
        let new_enough = NSProcessInfo::processInfo().operatingSystemVersion().majorVersion >= TAGS_FROM;
        // SAFETY: each type is the signature of the function of that name.
        unsafe {
            let connection = symbol::<Connection>(c"CGSMainConnectionID").map(|f| f());
            let tags = (|| {
                Some((
                    symbol::<Query>(c"SLSWindowQueryWindows")?,
                    symbol::<Results>(c"SLSWindowQueryResultCopyWindows")?,
                    symbol::<Advance>(c"SLSWindowIteratorAdvance")?,
                    symbol::<WindowId>(c"SLSWindowIteratorGetWindowID")?,
                    symbol::<Tags>(c"SLSWindowIteratorGetTags")?,
                ))
            })();
            Server {
                connection: connection.unwrap_or(0),
                ordered_in: connection.and(symbol(c"SLSWindowIsOrderedIn")),
                spaces: connection.and(symbol(c"CGSCopySpacesForWindows")),
                tags: tags.filter(|_| connection.is_some() && new_enough),
            }
        }
    }

    fn ordered_in(&self, window: u32) -> Option<bool> {
        let mut ordered = 0u8;
        // SAFETY: a connection, a window number and room for one byte.
        let error = unsafe { self.ordered_in?(self.connection, window, &mut ordered) };
        (error == 0).then_some(ordered != 0)
    }

    fn on_a_desktop(&self, window: u32) -> Option<bool> {
        let list = NSArray::from_retained_slice(&[NSNumber::new_i64(i64::from(window))]);
        // SAFETY: "all desktops" is mask 7; the list is a CFArray of one number. The result
        // is a new CFArray (or null), which `Retained` releases.
        unsafe {
            let found = self.spaces?(self.connection, 7, Retained::as_ptr(&list).cast());
            let found = Retained::from_raw(found as *mut NSArray<AnyObject>)?;
            Some(found.count() > 0)
        }
    }

    /// The tags of `windows`, in one question.
    fn tags(&self, windows: &[u32]) -> HashMap<u32, u64> {
        let mut out = HashMap::new();
        let Some((query, results, advance, id, tags)) = self.tags else { return out };
        if windows.is_empty() {
            return out;
        }
        let numbers: Vec<_> = windows.iter().map(|&w| NSNumber::new_i64(i64::from(w))).collect();
        let list = NSArray::from_retained_slice(&numbers);
        // SAFETY: the list is a CFArray of numbers; both "Copy" results are released here.
        unsafe {
            let asked = query(self.connection, Retained::as_ptr(&list).cast(), 0);
            if asked.is_null() {
                return out;
            }
            let iterator = results(asked);
            if !iterator.is_null() {
                while advance(iterator) {
                    let value = tags(iterator);
                    // All zero is "not told".
                    if value != 0 {
                        out.insert(id(iterator), value);
                    }
                }
                CFRelease(iterator);
            }
            CFRelease(asked);
        }
        out
    }
}

fn number(dict: &NSDictionary<NSString, AnyObject>, key: &NSString) -> Option<f64> {
    dict.objectForKey(key)?.downcast_ref::<NSNumber>().map(NSNumber::doubleValue)
}

thread_local! {
    /// Where each window-owning process that is not an app lives, found once per process.
    static OWNERS: std::cell::RefCell<HashMap<i32, (String, i32)>> = std::cell::RefCell::new(HashMap::new());
}

/// The app each window owner belongs to, and whether it was found only because macOS holds
/// the app responsible for it (a system service drawing its Open or Save panel). Windows
/// belong to the process that made them, which for browsers and Electron apps is a helper
/// inside the app's folder.
fn app_of(owner: i32, pids: &HashMap<i32, usize>, bundles: &[String]) -> Option<(usize, bool)> {
    if let Some(&i) = pids.get(&owner) {
        return Some((i, false));
    }
    let (path, responsible) = OWNERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() > 4000 {
            cache.clear();
        }
        cache
            .entry(owner)
            .or_insert_with(|| {
                // SAFETY: the signature of that function; it takes and returns a pid.
                let responsible = unsafe {
                    symbol::<Responsible>(c"responsibility_get_pid_responsible_for_pid").map_or(0, |f| f(owner))
                };
                (path_of(owner), responsible)
            })
            .clone()
    });
    if let Some(i) = bundles.iter().position(|b| inside(&path, b)) {
        return Some((i, false));
    }
    pids.get(&responsible).map(|&i| (i, true))
}

/// Every app's windows, sorted by why they do or do not keep it open.
pub fn read(apps: &[Running]) -> HashMap<i32, Held> {
    let mut out: HashMap<i32, Held> = HashMap::new();
    // The whole list, not only what is on screen.
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionAll, 0) else { return out };
    // SAFETY: a CFArray of CFDictionary is toll-free bridged with NSArray of NSDictionary.
    let list: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe { &*(&*list as *const CFArray).cast() };
    let (owner, layer, alpha, bounds) =
        (ns("kCGWindowOwnerPID"), ns("kCGWindowLayer"), ns("kCGWindowAlpha"), ns("kCGWindowBounds"));
    let (width, height) = (ns("Width"), ns("Height"));
    let (number_key, on_screen) = (ns("kCGWindowNumber"), ns("kCGWindowIsOnscreen"));
    let server = Server::open();
    let pids: HashMap<i32, usize> = apps.iter().enumerate().map(|(i, a)| (a.pid, i)).collect();
    let bundles: Vec<String> = apps.iter().map(|a| a.bundle.clone()).collect();
    let mut found: Vec<(i32, u32, ServerWindow)> = Vec::new();
    for window in list.iter() {
        let (Some(owner), Some(layer)) = (number(&window, &owner), number(&window, &layer)) else { continue };
        let Some(size) = window.objectForKey(&bounds).and_then(|b| {
            let b = b.downcast_ref::<NSDictionary>()?;
            // SAFETY: the bounds dictionary has string keys and number values.
            let b: &NSDictionary<NSString, AnyObject> = unsafe { &*(b as *const NSDictionary).cast() };
            Some((number(b, &width)?, number(b, &height)?))
        }) else {
            continue;
        };
        let mut w = ServerWindow {
            layer: layer as i64,
            alpha: number(&window, &alpha).unwrap_or(1.0),
            width: size.0,
            height: size.1,
            on_screen: window
                .objectForKey(&on_screen)
                .is_some_and(|v| v.downcast_ref::<NSNumber>().is_some_and(NSNumber::boolValue)),
            ..ServerWindow::default()
        };
        // Strips, helpers and invisible windows count for nothing: ask nothing about them.
        let mut probe = Held::default();
        probe.add(&ServerWindow { on_screen: true, ..w });
        if probe == Held::default() {
            continue;
        }
        let Some((app, borrowed)) = app_of(owner as i32, &pids, &bundles) else { continue };
        // Someone else's process speaks for the app only while it is on screen.
        if borrowed && !w.on_screen {
            continue;
        }
        let id = number(&window, &number_key).map_or(0, |n| n as u32);
        if !w.on_screen {
            w.ordered_in = server.ordered_in(id);
            if w.ordered_in != Some(true) {
                w.on_a_desktop = server.on_a_desktop(id);
            }
        }
        found.push((apps[app].pid, id, w));
    }
    let hidden: Vec<u32> =
        found.iter().filter(|(_, _, w)| !w.on_screen && w.ordered_in != Some(true)).map(|f| f.1).collect();
    let tags = server.tags(&hidden);
    for (pid, id, mut w) in found {
        if let Some(&t) = tags.get(&id) {
            w.minimized = Some(t & MINIMIZED != 0);
            w.hidden_with_app = Some(t & HIDDEN_WITH_APP != 0);
        }
        out.entry(pid).or_default().add(&w);
    }
    out
}
