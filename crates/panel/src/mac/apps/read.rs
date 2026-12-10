//! Reading the Mac for the App Manager: which apps run, what memory they and their helper
//! processes use (libproc, part of the system). Its windows are in `windows.rs`.

use std::collections::HashMap;
use std::ffi::c_void;

#[cfg(test)]
use blankr_core::apps::format_size;
use blankr_core::apps::{Proc, Root, group, inside, is_essential, owners};
use blankr_ui::mac::ns;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSBundle, NSNumber, NSProcessInfo, NSString};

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

/// What an app's `Info.plist` says that matters to Quit Apps on Close.
#[derive(Debug, Clone, Default)]
pub struct Declared {
    /// A menu bar or background program, even while it shows a Dock icon.
    pub background: bool,
    /// The app this one lives inside, as browsers' installed web apps say.
    pub host: Option<String>,
}

thread_local! {
    static DECLARED: std::cell::RefCell<HashMap<String, Declared>> = std::cell::RefCell::new(HashMap::new());
}

/// Read once for each app folder.
pub fn declared(bundle: &str) -> Declared {
    DECLARED.with(|cache| cache.borrow_mut().entry(bundle.to_owned()).or_insert_with(|| read_declared(bundle)).clone())
}

fn read_declared(bundle: &str) -> Declared {
    let Some(info) = NSBundle::bundleWithPath(&ns(bundle)) else { return Declared::default() };
    let value = |key: &str| info.objectForInfoDictionaryKey(&ns(key));
    // Written as a boolean, or in older apps as "1" or "YES".
    let flag = |key: &str| {
        value(key).is_some_and(|v| {
            v.downcast_ref::<NSNumber>().is_some_and(NSNumber::boolValue)
                || v.downcast_ref::<NSString>().is_some_and(|s| s.boolValue())
        })
    };
    Declared {
        background: flag("LSUIElement") || flag("LSBackgroundOnly"),
        host: value("CrBundleIdentifier").and_then(|v| v.downcast_ref::<NSString>().map(|s| s.to_string())),
    }
}

pub fn total_memory() -> u64 {
    NSProcessInfo::processInfo().physicalMemory()
}

pub fn path_of(pid: i32) -> String {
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
        let _ = super::super::windows::read(&running());
    }
}
