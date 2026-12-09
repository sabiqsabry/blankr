//! Reading the Mac for the App Manager: which apps run, what memory they and their helper
//! processes use (libproc, part of the system), and how many windows each has.

use std::collections::HashMap;
use std::ffi::c_void;

#[cfg(test)]
use blankr_core::apps::format_size;
use blankr_core::apps::{Proc, Root, group, inside, is_essential, owners};
use blankr_ui::mac::ns;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::CFArray;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSProcessInfo, NSString};

/// A window smaller than this either way is a helper, not something to look at.
const SMALLEST: f64 = 32.0;
/// The layer of menu bar items.
const STATUS_LAYER: i64 = 25;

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
}

fn number(dict: &NSDictionary<NSString, AnyObject>, key: &NSString) -> Option<f64> {
    dict.objectForKey(key)?.downcast_ref::<NSNumber>().map(NSNumber::doubleValue)
}

/// Windows by owner, from the window server. Reading the owner, layer and size needs no
/// permission (only window titles do, and these are not read).
pub fn windows() -> HashMap<i32, Windows> {
    let mut out: HashMap<i32, Windows> = HashMap::new();
    // The whole list, not only what is on screen.
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionAll, 0) else { return out };
    // SAFETY: a CFArray of CFDictionary is toll-free bridged with NSArray of NSDictionary.
    let list: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe { &*(&*list as *const CFArray).cast() };
    let (owner, layer, alpha, bounds) =
        (ns("kCGWindowOwnerPID"), ns("kCGWindowLayer"), ns("kCGWindowAlpha"), ns("kCGWindowBounds"));
    let (width, height) = (ns("Width"), ns("Height"));
    for window in list.iter() {
        let (Some(pid), Some(layer)) = (number(&window, &owner), number(&window, &layer)) else { continue };
        let entry = out.entry(pid as i32).or_default();
        if layer as i64 == STATUS_LAYER {
            entry.status_item = true;
        }
        if layer as i64 != 0 || number(&window, &alpha).is_some_and(|a| a <= 0.0) {
            continue;
        }
        let size = window.objectForKey(&bounds).and_then(|b| {
            let b = b.downcast_ref::<NSDictionary>()?;
            let b: &NSDictionary<NSString, AnyObject> = unsafe { &*(b as *const NSDictionary).cast() };
            Some((number(b, &width)?, number(b, &height)?))
        });
        if size.is_none_or(|(w, h)| w >= SMALLEST && h >= SMALLEST) {
            entry.normal += 1;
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
        let _ = windows();
    }
}
