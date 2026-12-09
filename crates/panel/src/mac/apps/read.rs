//! Reading the Mac for the App Manager: which apps run, what memory they and their helper
//! processes use (libproc, part of the system), and how many windows each has.

use std::collections::HashMap;
use std::ffi::c_void;

#[cfg(test)]
use blankr_core::apps::format_size;
use blankr_core::apps::{Proc, Root, STATUS_LAYER, group, inside, is_essential, is_window, owners};
use blankr_ui::mac::ns;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::CFArray;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSProcessInfo, NSString};

/// An app the user can see in the Dock.
pub struct Running {
    pub pid: i32,
    pub id: String,
    pub name: String,
    /// The `.app` folder.
    pub bundle: String,
    pub app: Retained<NSRunningApplication>,
}

/// Ordinary apps (those with a Dock icon), apart from this program and the ones that keep
/// the system running.
pub fn running() -> Vec<Running> {
    let own = std::process::id() as i32;
    let mut out = Vec::new();
    for app in NSWorkspace::sharedWorkspace().runningApplications() {
        if app.activationPolicy() != NSApplicationActivationPolicy::Regular || app.isTerminated() {
            continue;
        }
        let pid = app.processIdentifier();
        let id = app.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default();
        if pid == own || pid <= 0 || is_essential(&id) {
            continue;
        }
        let bundle = app.bundleURL().and_then(|u| u.path()).map(|p| p.to_string()).unwrap_or_default();
        let name = app
            .localizedName()
            .map(|n| n.to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| if id.is_empty() { format!("Process {pid}") } else { id.clone() });
        out.push(Running { pid, id, name, bundle, app });
    }
    out
}

pub fn total_memory() -> u64 {
    NSProcessInfo::processInfo().physicalMemory()
}

fn path_of(pid: i32) -> String {
    let mut buffer = [0u8; 4096];
    // SAFETY: the buffer is as large as the size given.
    let n = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast::<c_void>(), buffer.len() as u32) };
    if n <= 0 { String::new() } else { String::from_utf8_lossy(&buffer[..n as usize]).into_owned() }
}

fn parent_of(pid: i32) -> u32 {
    // SAFETY: an all-zero proc_bsdinfo is a valid value, and the call fills at most its size.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let got =
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size);
        if got == size { info.pbi_ppid } else { 0 }
    }
}

/// The memory a process really holds ("physical footprint", what Activity Monitor calls
/// Memory), which counts compressed pages that resident size leaves out. 0 if unreadable.
fn footprint(pid: i32) -> u64 {
    // SAFETY: an all-zero rusage_info_v2 is valid; the system fills exactly that flavor.
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        let buffer = (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>();
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, buffer) == 0 { info.ri_phys_footprint } else { 0 }
    }
}

/// Every process: number, parent and program. Memory is read later, for the few that
/// belong to an app.
fn processes() -> Vec<Proc> {
    // SAFETY: first asks how many there are, then fills a buffer of that many numbers.
    let pids: Vec<i32> = unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if count <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0i32; count as usize + 32];
        let bytes = (pids.len() * std::mem::size_of::<i32>()) as i32;
        let got = libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), bytes);
        pids.truncate(usize::try_from(got).unwrap_or(0));
        pids
    };
    pids.into_iter()
        .filter(|&pid| pid > 0)
        .map(|pid| Proc { pid: pid as u32, ppid: parent_of(pid), path: path_of(pid), memory: 0 })
        .collect()
}

/// An app with everything it started.
pub struct Item {
    pub app: Running,
    pub memory: u64,
    pub processes: usize,
    /// Its helper processes: those running programs from inside its own folder.
    pub helpers: Vec<i32>,
}

pub fn snapshot() -> Vec<Item> {
    let apps = running();
    let roots: Vec<Root> =
        apps.iter().map(|a| Root { pid: a.pid as u32, key: a.pid.to_string(), bundle: a.bundle.clone() }).collect();
    let mut procs = processes();
    let owner = owners(&procs, &roots);
    for (p, owner) in procs.iter_mut().zip(owner) {
        if owner.is_some() {
            p.memory = footprint(p.pid as i32);
        }
    }
    let families = group(&procs, &roots);
    let path: HashMap<u32, &str> = procs.iter().map(|p| (p.pid, p.path.as_str())).collect();
    apps.into_iter()
        .zip(families)
        .map(|(app, family)| {
            let helpers = family
                .pids
                .iter()
                .filter(|&&pid| pid != app.pid as u32 && path.get(&pid).is_some_and(|p| inside(p, &app.bundle)))
                .map(|&pid| pid as i32)
                .collect();
            Item { memory: family.memory, processes: family.pids.len(), helpers, app }
        })
        .collect()
}

/// Ends a helper process, if it is still the same program from inside `bundle`.
pub fn kill_helper(pid: i32, bundle: &str) {
    if inside(&path_of(pid), bundle) {
        // SAFETY: plain signal to a process verified a moment ago.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// What one app shows on screen.
#[derive(Default, Clone, Copy)]
pub struct Windows {
    /// Ordinary windows, whether shown, minimised, hidden or on another desktop.
    pub normal: u32,
    /// It has an item in the menu bar.
    pub status_item: bool,
    /// Fully transparent windows of normal size, which some apps keep for good.
    pub invisible: u32,
}

fn number(dict: &NSDictionary<NSString, AnyObject>, key: &NSString) -> Option<f64> {
    dict.objectForKey(key)?.downcast_ref::<NSNumber>().map(NSNumber::doubleValue)
}

thread_local! {
    /// Which app's folder each window-owning process lives in, found once per process.
    static OWNERS: std::cell::RefCell<HashMap<i32, String>> = std::cell::RefCell::new(HashMap::new());
}

/// The app each window owner belongs to. Windows belong to the process that made them,
/// which for browsers and Electron apps is a helper inside the app's folder, not the app.
fn app_of(owner: i32, pids: &HashMap<i32, usize>, bundles: &[String]) -> Option<usize> {
    if let Some(&i) = pids.get(&owner) {
        return Some(i);
    }
    let path = OWNERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() > 4000 {
            cache.clear();
        }
        cache.entry(owner).or_insert_with(|| path_of(owner)).clone()
    });
    bundles.iter().position(|b| inside(&path, b))
}

type SpacesFn = unsafe extern "C" fn(i32, i32, *const c_void) -> *const c_void;
type ConnectionFn = unsafe extern "C" fn() -> i32;
type ActiveFn = unsafe extern "C" fn(i32) -> i64;

/// The window server's own question "which desktops is this window on?", looked up by name
/// when needed. It is not in the public headers, but every window manager on the Mac relies
/// on it. A window that is not on screen is a real one only if it lives on a desktop other
/// than the one in view (or another display's). Windows an app has closed but still holds
/// are on no desktop, or on the one in view without being shown: ordered out, which is
/// also what a hidden or minimised window looks like, and those Accessibility covers.
/// Without these functions (a future macOS) every window that is not on screen is assumed to
/// be a real one on another desktop, which only ever makes the watcher more careful.
fn on_another_desktop() -> Option<impl Fn(i64) -> bool> {
    // SAFETY: looks up three symbols by name; a missing one gives null.
    let (spaces, connection, active) = unsafe {
        (
            libc::dlsym(libc::RTLD_DEFAULT, c"CGSCopySpacesForWindows".as_ptr()),
            libc::dlsym(libc::RTLD_DEFAULT, c"CGSMainConnectionID".as_ptr()),
            libc::dlsym(libc::RTLD_DEFAULT, c"CGSGetActiveSpace".as_ptr()),
        )
    };
    if spaces.is_null() || connection.is_null() || active.is_null() {
        return None;
    }
    // SAFETY: the signatures of these functions as every user of them declares them.
    let (spaces, connection, active): (SpacesFn, ConnectionFn, ActiveFn) = unsafe {
        (
            std::mem::transmute::<*mut c_void, SpacesFn>(spaces),
            std::mem::transmute::<*mut c_void, ConnectionFn>(connection),
            std::mem::transmute::<*mut c_void, ActiveFn>(active),
        )
    };
    // SAFETY: plain calls with no arguments to keep.
    let (connection, in_view) = unsafe {
        let c = connection();
        (c, active(c))
    };
    Some(move |number: i64| {
        let list = NSArray::from_retained_slice(&[NSNumber::new_i64(number)]);
        // SAFETY: "all desktops" is mask 7; the list is a CFArray of one number. The result
        // is a new CFArray of numbers, which `Retained` releases.
        unsafe {
            let found = spaces(connection, 7, Retained::as_ptr(&list).cast());
            if found.is_null() {
                return true;
            }
            let found: Retained<NSArray<AnyObject>> = Retained::from_raw(found as *mut NSArray<AnyObject>).unwrap();
            let ids: Vec<i64> =
                found.iter().filter_map(|v| v.downcast_ref::<NSNumber>().map(NSNumber::longLongValue)).collect();
            !ids.is_empty() && !ids.contains(&in_view)
        }
    })
}

/// Windows by app, from the window server's full list. Reading the owner, layer, size and
/// transparency needs no permission (only window titles do, and these are not read).
/// `is_window` leaves out the helper windows that make the raw count useless.
pub fn windows(apps: &[Running]) -> HashMap<i32, Windows> {
    let mut out: HashMap<i32, Windows> = HashMap::new();
    // The whole list, not only what is on screen.
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionAll, 0) else { return out };
    // SAFETY: a CFArray of CFDictionary is toll-free bridged with NSArray of NSDictionary.
    let list: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe { &*(&*list as *const CFArray).cast() };
    let (owner, layer, alpha, bounds) =
        (ns("kCGWindowOwnerPID"), ns("kCGWindowLayer"), ns("kCGWindowAlpha"), ns("kCGWindowBounds"));
    let (width, height) = (ns("Width"), ns("Height"));
    let (number_key, on_screen) = (ns("kCGWindowNumber"), ns("kCGWindowIsOnscreen"));
    let lives = on_another_desktop();
    let pids: HashMap<i32, usize> = apps.iter().enumerate().map(|(i, a)| (a.pid, i)).collect();
    let bundles: Vec<String> = apps.iter().map(|a| a.bundle.clone()).collect();
    for window in list.iter() {
        let (Some(owner), Some(layer)) = (number(&window, &owner), number(&window, &layer)) else { continue };
        let Some(app) = app_of(owner as i32, &pids, &bundles) else { continue };
        let entry = out.entry(apps[app].pid).or_default();
        if layer as i64 == STATUS_LAYER {
            entry.status_item = true;
        }
        let alpha = number(&window, &alpha).unwrap_or(1.0);
        let size = window.objectForKey(&bounds).and_then(|b| {
            let b = b.downcast_ref::<NSDictionary>()?;
            let b: &NSDictionary<NSString, AnyObject> = unsafe { &*(b as *const NSDictionary).cast() };
            Some((number(b, &width)?, number(b, &height)?))
        });
        if alpha <= 0.0 && size.is_some_and(|(w, h)| is_window(layer as i64, 1.0, w, h)) {
            entry.invisible += 1;
        }
        if size.is_some_and(|(w, h)| is_window(layer as i64, alpha, w, h)) {
            let shown = window
                .objectForKey(&on_screen)
                .is_some_and(|v| v.downcast_ref::<NSNumber>().is_some_and(NSNumber::boolValue));
            let real = shown
                || match (&lives, number(&window, &number_key)) {
                    (Some(lives), Some(number)) => lives(number as i64),
                    _ => true,
                };
            if real {
                entry.normal += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only reads: nothing is opened, closed or changed.
    #[test]
    fn reads_the_machine() {
        assert!(total_memory() > 0);
        let me = std::process::id() as i32;
        assert!(footprint(me) > 0);
        assert!(path_of(me).starts_with('/'));
        assert!(parent_of(me) > 0);
        let items = snapshot();
        for item in &items {
            eprintln!("{} {} {} procs", item.app.name, format_size(item.memory), item.processes);
        }
        let _ = windows(&running());
    }
}
