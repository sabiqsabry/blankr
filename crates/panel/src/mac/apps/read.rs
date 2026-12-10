//! Reading the Mac for the App Manager: which apps run, what memory they and their helper
//! processes use (libproc, part of the system), and how many windows each has.

use std::collections::HashMap;
use std::ffi::c_void;

#[cfg(test)]
use blankr_core::apps::format_size;
use blankr_core::apps::{Proc, Root, STATUS_LAYER, group, inside, is_dialog, is_essential, is_window, owners};
use blankr_ui::mac::ns;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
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

/// What the process table says about one app: found off the main thread.
pub struct Reading {
    pub memory: u64,
    pub processes: usize,
    pub helpers: Vec<i32>,
}

/// The front process of each app, for [`measure`].
pub fn roots(apps: &[Running]) -> Vec<Root> {
    apps.iter().map(|a| Root { pid: a.pid as u32, key: a.pid.to_string(), bundle: a.bundle.clone() }).collect()
}

/// The slow part of a read: every process (libproc), and the memory of those that belong
/// to an app. Touches nothing of AppKit, so it can run on any thread; one `Reading` for
/// each root, in the same order.
pub fn measure(roots: &[Root]) -> Vec<Reading> {
    let mut procs = processes();
    let owner = owners(&procs, roots);
    for (p, owner) in procs.iter_mut().zip(owner) {
        if owner.is_some() {
            p.memory = footprint(p.pid as i32);
        }
    }
    let families = group(&procs, roots);
    let path: HashMap<u32, &str> = procs.iter().map(|p| (p.pid, p.path.as_str())).collect();
    roots
        .iter()
        .zip(families)
        .map(|(root, family)| {
            let helpers = family
                .pids
                .iter()
                .filter(|&&pid| pid != root.pid && path.get(&pid).is_some_and(|p| inside(p, &root.bundle)))
                .map(|&pid| pid as i32)
                .collect();
            Reading { memory: family.memory, processes: family.pids.len(), helpers }
        })
        .collect()
}

/// Puts the apps and what was read about them together.
pub fn assemble(apps: Vec<Running>, readings: Vec<Reading>) -> Vec<Item> {
    apps.into_iter()
        .zip(readings)
        .map(|(app, r)| Item { memory: r.memory, processes: r.processes, helpers: r.helpers, app })
        .collect()
}

/// Runs [`measure`] on a low-priority queue (utility quality of service) and calls `done`
/// with the result on that thread; `done` must hand it to the main thread itself. Nothing is
/// kept between reads: no thread waits while the page is not in view.
pub fn measure_in_background(roots: Vec<Root>, done: impl FnOnce(Vec<Reading>) + Send + 'static) {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(DispatchQoS::Utility));
    queue.exec_async(move || {
        // Test builds can make the read slow, to look at the "Updating..." sign.
        #[cfg(feature = "test-hooks")]
        if let Some(ms) = std::env::var("BLANKR_TEST_SLOW_READ_MS").ok().and_then(|v| v.parse().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        done(measure(&roots));
    });
}

/// A whole read in one go, on the calling thread.
#[cfg(any(test, feature = "test-hooks"))]
pub fn snapshot() -> Vec<Item> {
    let apps = running();
    let readings = measure(&roots(&apps));
    assemble(apps, readings)
}

/// Test builds: times each part of one read, `count` times, and writes a line per pass to
/// `path` (milliseconds). Only reads, like the page does.
#[cfg(feature = "test-hooks")]
pub fn bench(path: &str, count: usize) {
    use std::fmt::Write as _;
    use std::time::Instant;
    let mut out = String::new();
    for _ in 0..count {
        let t = Instant::now();
        let apps = running();
        let t_running = t.elapsed();
        let roots: Vec<Root> =
            apps.iter().map(|a| Root { pid: a.pid as u32, key: a.pid.to_string(), bundle: a.bundle.clone() }).collect();
        let t = Instant::now();
        let mut procs = processes();
        let t_procs = t.elapsed();
        let t = Instant::now();
        let owner = owners(&procs, &roots);
        let mut owned = 0;
        for (p, owner) in procs.iter_mut().zip(owner) {
            if owner.is_some() {
                p.memory = footprint(p.pid as i32);
                owned += 1;
            }
        }
        let t_memory = t.elapsed();
        let t = Instant::now();
        let items = snapshot();
        let t_all = t.elapsed();
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        let _ = writeln!(
            out,
            "apps {} procs {} owned {} items {} | running {:.1} processes {:.1} footprints {:.1} | whole snapshot {:.1} ms",
            apps.len(),
            procs.len(),
            owned,
            items.len(),
            ms(t_running),
            ms(t_procs),
            ms(t_memory),
            ms(t_all)
        );
    }
    let _ = std::fs::write(path, out);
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
    /// `normal` plus windows that are not on screen but that the window server keeps on a
    /// desktop (minimised ones, and ones an app closed but holds on to).
    pub present: u32,
    /// Alerts and floating panels, on screen or on a desktop.
    pub dialogs: u32,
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

/// Where the window server keeps one window.
struct Desktops {
    /// On a desktop, but not the one in view (nor, so, on screen).
    elsewhere: bool,
    /// On any desktop at all, the one in view included. A minimised window is, and so is one
    /// an app closed but kept; a window it destroyed or ordered out for good is not.
    any: bool,
}

type SpacesFn = unsafe extern "C" fn(i32, i32, *const c_void) -> *const c_void;
type ConnectionFn = unsafe extern "C" fn() -> i32;
type ActiveFn = unsafe extern "C" fn(i32) -> i64;

type DisplaysFn = unsafe extern "C" fn(i32) -> *const c_void;

/// The desktop each display shows now. With two displays there are two, and a window on
/// either is in view; "the active desktop" alone is only the one of the display in front.
fn in_view_everywhere(connection: i32) -> Option<Vec<i64>> {
    // SAFETY: looks up one symbol by name; it is declared here as every user of it does.
    let function = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"CGSCopyManagedDisplaySpaces".as_ptr()) };
    if function.is_null() {
        return None;
    }
    // SAFETY: the signature of that function; the result is a new CFArray (or null).
    let displays = unsafe {
        let function = std::mem::transmute::<*mut c_void, DisplaysFn>(function);
        Retained::from_raw(function(connection) as *mut NSArray<NSDictionary<NSString, AnyObject>>)?
    };
    let (current, id) = (ns("Current Space"), ns("id64"));
    let spaces: Vec<i64> = displays
        .iter()
        .filter_map(|display| {
            let space = display.objectForKey(&current)?;
            let space = space.downcast_ref::<NSDictionary>()?;
            let space: &NSDictionary<NSString, AnyObject> = unsafe { &*(space as *const NSDictionary).cast() };
            Some(space.objectForKey(&id)?.downcast_ref::<NSNumber>()?.longLongValue())
        })
        .collect();
    (!spaces.is_empty()).then_some(spaces)
}

/// The window server's own question "which desktops is this window on?", looked up by name
/// when needed. It is not in the public headers, but every window manager on the Mac relies
/// on it. A window that is not on screen is a real one only if it lives on a desktop other
/// than the one in view (or another display's). Windows an app has closed but still holds
/// are on no desktop, or on the one in view without being shown: ordered out, which is
/// also what a hidden or minimised window looks like, and those Accessibility covers.
/// Without these functions (a future macOS) every window that is not on screen is assumed to
/// be a real one on another desktop, which only ever makes the watcher more careful.
fn desktops_of() -> Option<impl Fn(i64) -> Desktops> {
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
    let in_view = in_view_everywhere(connection).unwrap_or_else(|| vec![in_view]);
    Some(move |number: i64| -> Desktops {
        let list = NSArray::from_retained_slice(&[NSNumber::new_i64(number)]);
        // SAFETY: "all desktops" is mask 7; the list is a CFArray of one number. The result
        // is a new CFArray of numbers, which `Retained` releases.
        unsafe {
            let found = spaces(connection, 7, Retained::as_ptr(&list).cast());
            if found.is_null() {
                return Desktops { elsewhere: true, any: true };
            }
            let found: Retained<NSArray<AnyObject>> = Retained::from_raw(found as *mut NSArray<AnyObject>).unwrap();
            let ids: Vec<i64> =
                found.iter().filter_map(|v| v.downcast_ref::<NSNumber>().map(NSNumber::longLongValue)).collect();
            Desktops { elsewhere: !ids.is_empty() && !ids.iter().any(|id| in_view.contains(id)), any: !ids.is_empty() }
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
    let desktops = desktops_of();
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
        let counted = size.is_some_and(|(w, h)| is_window(layer as i64, alpha, w, h));
        let dialog = size.is_some_and(|(w, h)| is_dialog(layer as i64, alpha, w, h));
        if counted || dialog {
            let shown = window
                .objectForKey(&on_screen)
                .is_some_and(|v| v.downcast_ref::<NSNumber>().is_some_and(NSNumber::boolValue));
            let placed = match (&desktops, number(&window, &number_key)) {
                (Some(desktops), Some(number)) => desktops(number as i64),
                _ => Desktops { elsewhere: true, any: true },
            };
            if counted {
                if shown || placed.elsewhere {
                    entry.normal += 1;
                }
                if shown || placed.any {
                    entry.present += 1;
                }
            } else if shown || placed.any {
                entry.dialogs += 1;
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
